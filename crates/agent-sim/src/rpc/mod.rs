//! `agent-sim serve-rpc`: agent-device's remote daemon protocol over HTTP, so a script or an agent written for
//! agent-device drives agent-sim's phones (docs/AGENT_DEVICE.md says what is served and what is not).
//!
//! `GET /health` needs no token, everything else does. `POST /rpc` takes one JSON-RPC 2.0 call, `POST /upload` an app
//! to install, `GET /artifacts/<id>` hands out what a command made (a screenshot). A caller never names a file of this
//! machine: an upload and an artifact are known by the random id they got.

mod commands;
mod files;
mod phones;
mod screen;
mod select;
mod turn;

use crate::ax::Element;
use anyhow::{Context, Result};
use axum::body::{Body, HttpBody};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use commands::{Call, Server};
use serde_json::{Map, Value, json};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub struct Options {
    pub listen: SocketAddr,
    pub token: String,
    /// Whether the token was made up here, and so has to be shown.
    pub show_token: bool,
    /// The phone a caller gets that names none.
    pub device: String,
}

/// The protocol's version. A client talks only to its own: agent-device says 3 since 0.21.40 (November 2026).
const PROTOCOL: u32 = 3;
/// The largest call: text to type and a notification's payload are the longest things in one.
const CALL_MAX: usize = 1 << 20;
/// The largest app, as agent-device's own daemon has it.
const UPLOAD_MAX: u64 = 2 << 30;

/// Why a command failed, as agent-device reads it: a code it knows, a sentence, and what to do about it.
#[derive(Debug)]
pub struct Fail {
    pub code: &'static str,
    pub message: String,
    pub hint: Option<String>,
    pub details: Map<String, Value>,
}

impl Fail {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            details: Map::new(),
        }
    }

    pub fn args(message: impl Into<String>) -> Self {
        Self::new("INVALID_ARGS", message)
    }

    /// Something agent-device has and agent-sim does not.
    pub fn missing(message: impl Into<String>) -> Self {
        Self::new("UNSUPPORTED_OPERATION", message)
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.details.insert(key.into(), value.into());
        self
    }

    /// The elements that all fit, for the caller to tell apart.
    pub fn candidates(self, found: &[&Element]) -> Self {
        let lines: Vec<String> = found.iter().take(5).map(|e| screen::line(e)).collect();
        self.with("matches", found.len()).with("candidates", lines)
    }

    /// What to do about it. Without one the client sends its user to a log that knows nothing of the phone.
    fn advice(&self) -> Option<&str> {
        let look = "Run snapshot -i to see what the phone shows now.";
        let usual = (self.code == "COMMAND_FAILED").then_some(look);
        self.hint.as_deref().or(usual)
    }

    fn status(&self) -> StatusCode {
        match self.code {
            "INVALID_ARGS" => StatusCode::BAD_REQUEST,
            "UNAUTHORIZED" => StatusCode::UNAUTHORIZED,
            "SESSION_NOT_FOUND" => StatusCode::NOT_FOUND,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Self {
        Self::new("COMMAND_FAILED", format!("{e:#}"))
    }
}

struct App {
    token: String,
    server: Server,
}

impl App {
    /// The caller's token has to be ours. It is checked before anything of the body is read.
    fn admit(&self, headers: &HeaderMap) -> Result<(), Fail> {
        let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        let bearer = text("authorization")
            .and_then(|v| v.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, t)| t.trim());
        if [bearer, text("x-agent-device-token")]
            .into_iter()
            .flatten()
            .any(|given| same(given.as_bytes(), self.token.as_bytes()))
        {
            return Ok(());
        }
        Err(Fail::new("UNAUTHORIZED", "Invalid token")
            .hint("Set AGENT_DEVICE_DAEMON_AUTH_TOKEN to the token `agent-sim serve-rpc` was started with."))
    }
}

/// Whether two tokens are equal, in a time that does not say how much of a guess was right.
fn same(a: &[u8], b: &[u8]) -> bool {
    let differ = a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y));
    a.len() == b.len() && std::hint::black_box(differ) == 0
}

/// Says that the caller hung up: a command that waits looks at it and stops. Set when the request is dropped.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn routes(app: Arc<App>) -> Router {
    let all = Router::new()
        .route("/health", get(health))
        .route("/rpc", post(rpc))
        .route("/upload", post(upload))
        .route("/artifacts/{id}", get(artifact));
    // agent-device's own proxy has its routes under this path, and its users write it into the address
    Router::new()
        .merge(all.clone())
        .nest("/agent-device", all)
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
        .with_state(app)
}

async fn health() -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "agent-sim",
        "version": env!("CARGO_PKG_VERSION"),
        "rpcProtocolVersion": PROTOCOL,
    }))
}

/// Also what a client gets that first asks about an upload (`/upload/preflight`): it then sends the file itself.
async fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "ok": false, "error": "Not found" })),
    )
        .into_response()
}

fn refuse(id: Value, status: StatusCode, code: i32, message: &str, data: Value) -> Response {
    let mut error = json!({ "code": code, "message": message });
    if !data.is_null() {
        error["data"] = data;
    }
    (
        status,
        Json(json!({ "jsonrpc": "2.0", "id": id, "error": error })),
    )
        .into_response()
}

fn failed(id: Value, status: StatusCode, f: &Fail) -> Response {
    let mut data = json!({ "code": f.code, "message": f.message });
    if let Some(h) = f.advice() {
        data["hint"] = json!(h);
    }
    if !f.details.is_empty() {
        data["details"] = json!(f.details);
    }
    refuse(id, status, -32000, &f.message, data)
}

async fn rpc(State(app): State<Arc<App>>, headers: HeaderMap, body: Body) -> Response {
    if let Err(f) = app.admit(&headers) {
        return failed(Value::Null, f.status(), &f);
    }
    let Ok(bytes) = axum::body::to_bytes(body, CALL_MAX).await else {
        let f = Fail::args(format!("The request is larger than {CALL_MAX} bytes"));
        return failed(Value::Null, StatusCode::PAYLOAD_TOO_LARGE, &f);
    };
    let (id, call) = match read_call(&bytes) {
        Ok(c) => c,
        Err(no) => return no,
    };
    let call = match call {
        Ok(c) => c,
        Err(f) => return failed(id, f.status(), &f),
    };
    let gone = Gone(Arc::default());
    let hung_up = gone.0.clone();
    let done = tokio::task::spawn_blocking(move || {
        let start = Instant::now();
        let r = app.server.run(&call, &hung_up);
        // what was typed or where it went is the caller's: only the command's name and how it ended
        let end = r.as_ref().map_or_else(|f| f.code, |_| "ok");
        eprintln!(
            "agent-sim: {} {end} ({} ms)",
            call.command.escape_debug(),
            start.elapsed().as_millis()
        );
        r
    })
    .await
    .unwrap_or_else(|_| {
        Err(Fail::new(
            "UNKNOWN",
            "agent-sim failed inside; its output has the cause",
        ))
    });
    match done {
        Ok(data) => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "ok": true, "data": data },
        }))
        .into_response(),
        Err(f) => failed(id, f.status(), &f),
    }
}

/// The call in a request's body, with its id; or the answer to a body that holds none.
#[allow(clippy::result_large_err)]
fn read_call(bytes: &[u8]) -> Result<(Value, Result<Call, Fail>), Response> {
    let bad = |id, status, code, message: &str| Err(refuse(id, status, code, message, Value::Null));
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
        return bad(Value::Null, StatusCode::BAD_REQUEST, -32700, "Parse error");
    };
    let id = v.get("id").cloned().unwrap_or_default();
    let method = v.get("method").and_then(Value::as_str);
    let (Some(method), Some("2.0")) = (method, v.get("jsonrpc").and_then(Value::as_str)) else {
        return bad(id, StatusCode::BAD_REQUEST, -32600, "Invalid Request");
    };
    let params = v.get("params").and_then(Value::as_object);
    let name = method
        .strip_prefix("agent_device.")
        .or_else(|| method.strip_prefix("agent-device."))
        .unwrap_or_default();
    match name {
        "command" => {}
        "lease.allocate" | "lease.heartbeat" | "lease.release" => {
            let f = Fail::missing(
                "agent-sim does not lease phones over this protocol: a session holds its phone until it is closed",
            )
            .hint("Leave out the lease options (`agent-device connect`, --lease-id, --run-id).");
            return Ok((id, Err(f)));
        }
        "install_from_source" => return Ok((id, Err(commands::no_source()))),
        // nothing was kept: an upload is removed once it is installed
        "release_materialized_paths" => {
            let f = Fail::missing("agent-sim keeps no installed files to release");
            return Ok((id, Err(f)));
        }
        _ => {
            let m = format!("Method not found: {method}");
            return bad(id, StatusCode::NOT_FOUND, -32601, &m);
        }
    }
    let Some(params) = params else {
        return bad(id, StatusCode::BAD_REQUEST, -32602, "Invalid params");
    };
    match Call::read(params) {
        Some(c) => Ok((id, Ok(c))),
        None => {
            let m = "Invalid params: command is required";
            bad(id, StatusCode::BAD_REQUEST, -32602, m)
        }
    }
}

/// A failure outside of JSON-RPC, as the client's file transfers read it.
fn plain(status: StatusCode, f: &Fail) -> Response {
    let mut body = json!({ "ok": false, "error": f.message, "code": f.code });
    if let Some(h) = f.advice() {
        body["hint"] = json!(h);
    }
    if let Some(r) = f.details.get("reason") {
        body["reason"] = r.clone();
    }
    (status, Json(body)).into_response()
}

async fn upload(State(app): State<Arc<App>>, headers: HeaderMap, body: Body) -> Response {
    if let Err(f) = app.admit(&headers) {
        return plain(f.status(), &f);
    }
    match receive(&app, body, UPLOAD_MAX).await {
        Ok(Some(id)) => Json(json!({ "ok": true, "uploadId": id })).into_response(),
        Ok(None) => {
            let f = Fail::args(format!("The app is larger than {UPLOAD_MAX} bytes"));
            plain(StatusCode::PAYLOAD_TOO_LARGE, &f)
        }
        Err(e) => plain(StatusCode::INTERNAL_SERVER_ERROR, &e.into()),
    }
}

/// Writes a body to a new upload and returns its id; None when it is longer than `max`.
async fn receive(app: &App, mut body: Body, max: u64) -> Result<Option<String>> {
    use std::io::Write;
    let mut new = app.server.files.new_upload()?;
    let mut size = 0;
    while let Some(frame) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let Ok(chunk) = frame.context("reading the upload")?.into_data() else {
            continue;
        };
        size += chunk.len() as u64;
        if size > max {
            return Ok(None);
        }
        // (the disk may be slow, and other calls run on this thread)
        tokio::task::block_in_place(|| new.file.write_all(&chunk)).context("keeping the upload")?;
    }
    Ok(Some(app.server.files.keep_upload(new)))
}

async fn artifact(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(f) = app.admit(&headers) {
        return plain(f.status(), &f);
    }
    match app.server.files.artifact(&id) {
        Some(bytes) => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response()
        }
        None => {
            let f = Fail::new("COMMAND_FAILED", "There is no such artifact (any more)")
                .with("reason", "RESOURCE_EXPIRED")
                .hint("Run the command that made it again.");
            plain(StatusCode::NOT_FOUND, &f)
        }
    }
}

pub async fn run(opts: Options) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(opts.listen)
        .await
        .with_context(|| format!("listening on {}", opts.listen))?;
    let at = listener.local_addr()?;
    println!("agent-sim: serving agent-device clients at http://{at}");
    println!("  export AGENT_DEVICE_DAEMON_BASE_URL=http://{at}");
    if opts.show_token {
        println!("  export AGENT_DEVICE_DAEMON_AUTH_TOKEN={}", opts.token);
    }
    if !at.ip().is_loopback() {
        eprintln!(
            "agent-sim: warning: the token crosses the network unencrypted; prefer 127.0.0.1 and `ssh -L`"
        );
    }
    // the address is ours alone while we listen on it, and so is a folder of its name
    let folder = crate::phone::home()?
        .join("rpc")
        .join(at.to_string().replace([':', '[', ']'], "-"));
    let app = Arc::new(App {
        token: opts.token,
        server: Server::new(
            Box::new(phones::Own {
                device: opts.device.clone(),
            }),
            opts.device,
            files::Files::new(folder)?,
        ),
    });
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // not a graceful shutdown: dropping the requests ends the commands that wait
    tokio::select! {
        r = async { axum::serve(listener, routes(app)).await } => r.context("serving"),
        _ = tokio::signal::ctrl_c() => Ok(()),
        _ = term.recv() => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    const TOKEN: &str = "0123456789abcdef";

    /// A server with a phone of paper, on a port of its own; dropped with the test.
    struct Up {
        at: SocketAddr,
        _runtime: tokio::runtime::Runtime,
    }

    fn up() -> Up {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let app = Arc::new(App {
            token: TOKEN.into(),
            server: commands::tests::server().0,
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let at = listener.local_addr().unwrap();
        runtime.spawn(async move { axum::serve(listener, routes(app)).await });
        Up {
            at,
            _runtime: runtime,
        }
    }

    /// Sends one request as bytes and returns the answer's status and body.
    fn ask(up: &Up, head: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut s = std::net::TcpStream::connect(up.at).unwrap();
        s.write_all(
            format!(
                "{head}\r\nhost: x\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
        // (a server that refuses a body closes the connection before all of it is sent)
        let _ = s.write_all(body);
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        let split = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let status = String::from_utf8_lossy(&out[9..12]).parse().unwrap();
        (status, out[split + 4..].to_vec())
    }

    fn json_of(body: &[u8]) -> Value {
        serde_json::from_slice(body).unwrap()
    }

    fn post_rpc(up: &Up, body: &[u8]) -> (u16, Value) {
        let head = format!("POST /rpc HTTP/1.1\r\nauthorization: Bearer {TOKEN}");
        let (status, body) = ask(up, &head, body);
        (status, json_of(&body))
    }

    #[test]
    fn health_is_open_and_names_the_protocol() {
        let up = up();
        for path in ["/health", "/agent-device/health"] {
            let (status, body) = ask(&up, &format!("GET {path} HTTP/1.1"), b"");
            assert_eq!(status, 200);
            let v = json_of(&body);
            assert_eq!(v["ok"], true);
            assert_eq!(v["service"], "agent-sim");
            assert_eq!(v["rpcProtocolVersion"], 3);
        }
        assert_eq!(ask(&up, "GET / HTTP/1.1", b"").0, 404);
        assert_eq!(ask(&up, "GET /rpc HTTP/1.1", b"").0, 404);
    }

    #[test]
    fn everything_else_needs_the_token() {
        let up = up();
        let call = br#"{"jsonrpc":"2.0","id":1,"method":"agent_device.command","params":{"command":"devices"}}"#;
        for (path, auth) in [
            ("POST /rpc", ""),
            ("POST /rpc", "\r\nauthorization: Bearer 0123456789abcdeX"),
            ("POST /rpc", "\r\nauthorization: Bearer 0123456789abcdef0"),
            ("POST /rpc", "\r\nauthorization: Bearer "),
            ("POST /rpc", "\r\nauthorization: Basic 0123456789abcdef"),
            ("POST /agent-device/rpc", "\r\nx-agent-device-token: x"),
            ("POST /upload", ""),
            ("GET /artifacts/1", ""),
        ] {
            let (status, body) = ask(&up, &format!("{path} HTTP/1.1{auth}"), call);
            assert_eq!(status, 401, "{path} {auth}");
            let v = json_of(&body);
            let code = v.pointer("/error/data/code").or(v.get("code")).unwrap();
            assert_eq!(code, "UNAUTHORIZED");
        }
        for auth in ["authorization: bearer", "x-agent-device-token:"] {
            let (status, body) = ask(&up, &format!("POST /rpc HTTP/1.1\r\n{auth} {TOKEN}"), call);
            assert_eq!(status, 200, "{auth}");
            assert_eq!(json_of(&body)["result"]["data"]["devices"][0]["name"], "p");
        }
    }

    #[test]
    fn a_body_that_is_no_call_is_told_so() {
        let up = up();
        let said = |body: &str| {
            let (status, v) = post_rpc(&up, body.as_bytes());
            (
                status,
                v["error"]["code"].as_i64().unwrap(),
                v["id"].clone(),
            )
        };
        assert_eq!(said("{"), (400, -32700, Value::Null));
        assert_eq!(said("[]"), (400, -32600, Value::Null));
        assert_eq!(said(r#"{"id":4,"method":"x"}"#), (400, -32600, json!(4)));
        assert_eq!(
            said(r#"{"jsonrpc":"2.0","id":"a","method":"other"}"#),
            (404, -32601, json!("a"))
        );
        let command = r#"{"jsonrpc":"2.0","id":1,"method":"agent_device.command""#;
        assert_eq!(said(&format!("{command}}}")), (400, -32602, json!(1)));
        assert_eq!(
            said(&format!(r#"{command},"params":{{"command":" "}}}}"#)),
            (400, -32602, json!(1))
        );
    }

    #[test]
    fn a_command_that_fails_keeps_its_code_and_hint() {
        let up = up();
        let call = |method: &str, command: &str| {
            let c = json!({
                "jsonrpc": "2.0", "id": 1, "method": method,
                "params": { "command": command, "positionals": [] },
            });
            let (status, v) = post_rpc(&up, c.to_string().as_bytes());
            assert_eq!(v["error"]["code"], -32000);
            (status, v["error"]["data"].clone())
        };
        let (status, data) = call("agent_device.command", "snapshot");
        assert_eq!((status, &data["code"]), (404, &json!("SESSION_NOT_FOUND")));
        let (status, data) = call("agent_device.command", "replay");
        assert_eq!(
            (status, &data["code"]),
            (500, &json!("UNSUPPORTED_OPERATION"))
        );
        assert!(data["message"].as_str().unwrap().contains("replay"));
        let (status, data) = call("agent_device.lease.allocate", "");
        assert_eq!(
            (status, &data["code"]),
            (500, &json!("UNSUPPORTED_OPERATION"))
        );
        assert!(data["hint"].is_string());
    }

    #[test]
    fn a_call_has_a_largest_size() {
        let up = up();
        let (status, v) = post_rpc(&up, &vec![b' '; CALL_MAX + 1]);
        assert_eq!(status, 413);
        assert_eq!(v["error"]["data"]["code"], "INVALID_ARGS");
    }

    #[test]
    fn an_upload_gets_an_id_and_an_unknown_artifact_404() {
        let up = up();
        let auth = format!("HTTP/1.1\r\nauthorization: Bearer {TOKEN}");
        let head = format!("POST /upload {auth}\r\nx-artifact-filename: ../../x.ipa");
        let (status, body) = ask(&up, &head, &[7; 100_000]);
        assert_eq!(status, 200);
        let id = json_of(&body)["uploadId"].as_str().unwrap().to_string();
        assert!(id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()));
        // the client asks this first, and sends the file at once when nobody answers
        let (status, _) = ask(&up, &format!("POST /upload/preflight {auth}"), b"{}");
        assert_eq!(status, 404);
        for id in [id.as_str(), "x", "..%2f..%2fetc%2fpasswd"] {
            let (status, body) = ask(&up, &format!("GET /artifacts/{id} {auth}"), b"");
            assert_eq!(status, 404);
            assert_eq!(json_of(&body)["reason"], "RESOURCE_EXPIRED");
        }
    }

    #[test]
    fn an_upload_has_a_largest_size() {
        let (server, _) = commands::tests::server();
        let app = App {
            token: TOKEN.into(),
            server,
        };
        let runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();
        let send = |n: usize| {
            let body = Body::from(vec![1u8; n]);
            runtime
                .block_on(async { receive(&app, body, 1000).await })
                .unwrap()
        };
        assert!(send(1000).is_some());
        assert_eq!(send(1001), None);
        // what was written of it is gone
        assert_eq!(app.server.files.uploads_on_disk(), 1);
    }

    #[test]
    fn tokens_compare_whole() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"ab", b"abc"));
        assert!(!same(b"", b"abc"));
    }
}
