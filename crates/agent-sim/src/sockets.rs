//! What the kernel knows of the host's sockets (NETLINK_SOCK_DIAG, as `ss` reads it): the bytes a phone's TCP connections
//! have carried, and what waits in its sockets while it is paused.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// One socket as a dump lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Socket {
    /// 0 while no process has it: it was closed, or not accepted yet.
    pub inode: u32,
    /// The kernel's own number for the socket: inodes are used again, this is not.
    pub cookie: u64,
    pub listening: bool,
    /// The local port, and the other end (TCP).
    pub port: u16,
    pub peer: Option<SocketAddr>,
    /// The other end is on this machine too (TCP).
    pub from_here: bool,
    /// The other end sends no more (TCP).
    pub ended: bool,
    /// What nobody has read yet: bytes, or on a listening socket the connections waiting to be accepted.
    pub queued: u32,
    /// The cgroup it was made in (TCP, Linux 5.8 and later).
    pub cgroup: Option<u64>,
    /// Bytes sent and acknowledged, and bytes received, since it was opened (TCP).
    pub bytes_sent: u64,
    pub bytes_received: u64,
    /// What the kernel finds it by: its family and struct inet_diag_sockid (TCP).
    pub id: Vec<u8>,
}

const TCP_ESTABLISHED: u8 = 1;
const TCP_CLOSE_WAIT: u8 = 8;
const TCP_LISTEN: u8 = 10;
/// Every state but TIME_WAIT, NEW_SYN_RECV and the like, which have no socket behind them.
const STATES: u32 =
    (1 << TCP_ESTABLISHED) | (1 << 4) | (1 << 5) | (1 << TCP_CLOSE_WAIT) | (1 << TCP_LISTEN);

/// A dump's netlink message header, and the numbers of linux/sock_diag.h, inet_diag.h and unix_diag.h used here.
const HEADER: usize = 16;
const DONE: u16 = 3;
const ERROR: u16 = 2;
const INET_MSG: usize = 72;
const INET_INFO: u16 = 2;
const INET_CGROUP: u16 = 21;
const UNIX_MSG: usize = 16;
const UNIX_RQLEN: u16 = 4;
/// Where struct tcp_info has `tcpi_bytes_acked` and `tcpi_bytes_received`.
const BYTES_ACKED: usize = 120;
const BYTES_RECEIVED: usize = 128;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// The attributes after a message's fixed part: (type, value).
fn attributes(mut b: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = usize::from(u16_at(b, 0)?);
        let kind = u16_at(b, 2)?;
        let value = b.get(4..len)?;
        b = b.get((len + 3) & !3..).unwrap_or_default();
        Some((kind, value))
    })
}

fn inet(m: &[u8]) -> Option<Socket> {
    let state = *m.get(1)?;
    let port = |at: usize| Some(u16::from_be_bytes(m.get(at..at + 2)?.try_into().ok()?));
    let ip = |at: usize| {
        let b: [u8; 16] = m.get(at..at + 16)?.try_into().ok()?;
        Some(if i32::from(m[0]) == libc::AF_INET {
            IpAddr::from(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
        } else {
            Ipv6Addr::from(b).to_canonical()
        })
    };
    let (own, other) = (ip(8)?, ip(24)?);
    let listening = state == TCP_LISTEN;
    let mut s = Socket {
        listening,
        port: port(4)?,
        peer: (!listening).then_some(SocketAddr::new(other, port(6)?)),
        from_here: !listening && (other.is_loopback() || other == own),
        ended: state == TCP_CLOSE_WAIT,
        cookie: u64_at(m, 44)?,
        queued: u32_at(m, 56)?,
        inode: u32_at(m, 68)?,
        id: [&m[..1], &m[4..52]].concat(),
        ..Socket::default()
    };
    for (kind, v) in attributes(m.get(INET_MSG..)?) {
        match kind {
            INET_CGROUP => s.cgroup = u64_at(v, 0),
            INET_INFO => {
                s.bytes_sent = u64_at(v, BYTES_ACKED).unwrap_or(0);
                s.bytes_received = u64_at(v, BYTES_RECEIVED).unwrap_or(0);
            }
            _ => {}
        }
    }
    Some(s)
}

fn unix(m: &[u8]) -> Option<Socket> {
    let mut s = Socket {
        listening: *m.get(2)? == TCP_LISTEN,
        inode: u32_at(m, 4)?,
        cookie: u64_at(m, 8)?,
        ..Socket::default()
    };
    for (kind, v) in attributes(m.get(UNIX_MSG..)?) {
        if kind == UNIX_RQLEN {
            s.queued = u32_at(v, 0)?;
        }
    }
    Some(s)
}

/// Adds the sockets in one datagram of a dump to `out`; true once the dump is over.
fn parse(
    mut b: &[u8],
    one: fn(&[u8]) -> Option<Socket>,
    out: &mut Vec<Socket>,
) -> io::Result<bool> {
    while let (Some(len), Some(kind)) = (u32_at(b, 0), u16_at(b, 4)) {
        let len = len as usize;
        if len < HEADER || len > b.len() {
            break;
        }
        match kind {
            DONE => return Ok(true),
            ERROR => {
                let code = u32_at(b, HEADER).unwrap_or(0) as i32;
                return Err(io::Error::from_raw_os_error(-code));
            }
            _ => out.extend(one(&b[HEADER..len])),
        }
        b = b.get((len + 3) & !3..).unwrap_or_default();
    }
    Ok(false)
}

/// A struct inet_diag_req_v2: family, protocol, which attributes (INFO), a pad, states, and the socket's id (none).
fn tcp_request(family: u8) -> [u8; 56] {
    let mut req = [0u8; 56];
    req[0] = family;
    req[1] = libc::IPPROTO_TCP as u8;
    req[2] = 1 << (INET_INFO - 1);
    req[4..8].copy_from_slice(&STATES.to_ne_bytes());
    req
}

/// Every TCP socket of this network namespace (a phone shares the host's).
pub fn tcp() -> io::Result<Vec<Socket>> {
    let mut out = Vec::new();
    for family in [libc::AF_INET, libc::AF_INET6] {
        ask(&tcp_request(family as u8), true, inet, &mut out)?;
    }
    Ok(out)
}

/// One of `tcp`'s sockets as it is now, None when it is gone. The kernel finds it by its addresses, where `tcp` has it
/// walk the whole table of connections (1 MB on a machine with 16 GB).
pub fn again(s: &Socket) -> io::Result<Option<Socket>> {
    let (family, id) = s.id.split_first().ok_or(io::ErrorKind::InvalidInput)?;
    let mut req = tcp_request(*family);
    req[8..].copy_from_slice(id);
    let mut out = Vec::new();
    match ask(&req, false, inet, &mut out) {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESTALE)) => Ok(None),
        r => r.map(|()| out.pop()),
    }
}

/// Every Unix socket that listens.
pub fn local() -> io::Result<Vec<Socket>> {
    // struct unix_diag_req: family, protocol, a pad, states, an inode, what to show (the queue lengths), a cookie
    let mut req = [0u8; 24];
    req[0] = libc::AF_UNIX as u8;
    req[4..8].copy_from_slice(&(1u32 << TCP_LISTEN).to_ne_bytes());
    req[12..16].copy_from_slice(&(1u32 << UNIX_RQLEN).to_ne_bytes());
    let mut out = Vec::new();
    ask(&req, true, unix, &mut out)?;
    Ok(out)
}

/// The inodes of the sockets a process has open.
pub fn of_process(pid: u32) -> impl Iterator<Item = u32> {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let to = std::fs::read_link(e.path()).ok()?;
            let inode = to.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?;
            inode.parse().ok()
        })
}

/// Sends one request: for `all` sockets it matches (a dump), or for the one it names.
#[cfg(target_os = "linux")]
fn ask(
    req: &[u8],
    all: bool,
    one: fn(&[u8]) -> Option<Socket>,
    out: &mut Vec<Socket>,
) -> io::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    const SOCK_DIAG_BY_FAMILY: u16 = 20;
    const REQUEST: u16 = 1;
    const DUMP: u16 = 0x300;
    // SAFETY: socket(2) with constant arguments; the descriptor it returns is owned by nothing else.
    #[allow(unsafe_code)]
    let fd = unsafe {
        let fd = libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        );
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    let mut msg = Vec::with_capacity(HEADER + req.len());
    msg.extend_from_slice(&((HEADER + req.len()) as u32).to_ne_bytes());
    msg.extend_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    msg.extend_from_slice(&(if all { REQUEST | DUMP } else { REQUEST }).to_ne_bytes());
    msg.extend_from_slice(&[0u8; 8]); // sequence and port: one request on this socket, answered by the kernel
    msg.extend_from_slice(req);
    // SAFETY: send(2) and recv(2) on the socket above, with buffers that live through each call and their lengths.
    #[allow(unsafe_code)]
    unsafe {
        if libc::send(fd.as_raw_fd(), msg.as_ptr().cast(), msg.len(), 0) < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0);
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if n == 0 || parse(&buf[..n as usize], one, out)? || !all {
                return Ok(());
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn ask(_: &[u8], _: bool, _: fn(&[u8]) -> Option<Socket>, _: &mut Vec<Socket>) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut m = ((HEADER + body.len()) as u32).to_ne_bytes().to_vec();
        m.extend(kind.to_ne_bytes());
        m.extend([0u8; 10]);
        m.extend(body);
        m.resize(m.len().next_multiple_of(4), 0);
        m
    }
    fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
        let mut a = ((4 + value.len()) as u16).to_ne_bytes().to_vec();
        a.extend(kind.to_ne_bytes());
        a.extend(value);
        a.resize(a.len().next_multiple_of(4), 0);
        a
    }

    #[test]
    fn reads_a_tcp_socket_with_its_bytes_and_cgroup() {
        let mut m = vec![0u8; INET_MSG];
        m[0] = libc::AF_INET as u8;
        m[1] = TCP_CLOSE_WAIT;
        m[4..6].copy_from_slice(&50123u16.to_be_bytes());
        m[6..8].copy_from_slice(&8081u16.to_be_bytes());
        m[8..12].copy_from_slice(&[10, 0, 0, 5]);
        m[24..28].copy_from_slice(&[10, 0, 0, 5]);
        m[44..52].copy_from_slice(&77u64.to_ne_bytes());
        m[56..60].copy_from_slice(&12u32.to_ne_bytes());
        m[68..72].copy_from_slice(&4242u32.to_ne_bytes());
        let mut info = vec![0u8; 232];
        info[BYTES_ACKED..BYTES_ACKED + 8].copy_from_slice(&1000u64.to_ne_bytes());
        info[BYTES_RECEIVED..BYTES_RECEIVED + 8].copy_from_slice(&234u64.to_ne_bytes());
        m.extend(attribute(INET_INFO, &info));
        m.extend(attribute(INET_CGROUP, &15340u64.to_ne_bytes()));
        let mut out = Vec::new();
        let mut dump = message(20, &m);
        dump.extend(message(DONE, &[0; 4]));
        assert!(parse(&dump, inet, &mut out).unwrap());
        assert_eq!(
            out,
            [Socket {
                inode: 4242,
                cookie: 77,
                listening: false,
                port: 50123,
                peer: Some("10.0.0.5:8081".parse().unwrap()),
                from_here: true,
                ended: true,
                queued: 12,
                cgroup: Some(15340),
                bytes_sent: 1000,
                bytes_received: 234,
                id: [&m[..1], &m[4..52]].concat(),
            }]
        );
    }

    #[test]
    fn reads_a_listening_unix_socket_and_an_error() {
        let mut m = vec![1, 1, TCP_LISTEN, 0];
        m.extend(99u32.to_ne_bytes());
        m.extend(5u64.to_ne_bytes());
        m.extend(attribute(UNIX_RQLEN, &[3, 0, 0, 0, 128, 0, 0, 0]));
        let mut out = Vec::new();
        assert!(!parse(&message(20, &m), unix, &mut out).unwrap());
        assert_eq!((out[0].inode, out[0].queued), (99, 3));
        assert!(out[0].listening);
        let e = parse(&message(ERROR, &(-2i32).to_ne_bytes()), unix, &mut out).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(2));
        // a datagram cut short is read as far as it goes
        assert!(!parse(&message(20, &m)[..20], unix, &mut out).unwrap());
    }

    /// Waits until the kernel says so: on a busy machine a packet comes to the other end of a connection a moment after
    /// the call that sent it has returned.
    #[cfg(target_os = "linux")]
    fn soon(want: u32, look: impl Fn() -> u32) {
        let start = std::time::Instant::now();
        while look() != want {
            assert!(
                start.elapsed().as_secs() < 5,
                "{} instead of {want}",
                look()
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sees_a_connection_nobody_has_accepted() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let waiting = || {
            tcp()
                .unwrap()
                .into_iter()
                .find(|s| s.listening && s.port == port)
                .unwrap()
        };
        let listener = waiting();
        assert_eq!(listener.queued, 0);
        let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        soon(1, || waiting().queued);
        assert!(waiting().inode > 0);
        // the same socket asked for by itself, and the connection's two ends
        assert_eq!(again(&listener).unwrap().unwrap().queued, 1);
        let (other, _) = l.accept().unwrap();
        let ends: Vec<Socket> = tcp()
            .unwrap()
            .into_iter()
            .filter(|s| {
                !s.listening && (s.port == port || s.peer.is_some_and(|p| p.port() == port))
            })
            .collect();
        assert_eq!(ends.len(), 2);
        assert!(ends.iter().all(|s| s.from_here && !s.ended));
        std::io::Write::write_all(&mut c, b"hello").unwrap();
        let queued = |s: &Socket| again(s).unwrap().unwrap().queued;
        soon(5, || ends.iter().map(queued).sum());
        drop(c);
        soon(1, || {
            let now = ends.iter().filter_map(|s| again(s).unwrap());
            now.filter(|s| s.ended).count() as u32
        });
        drop((other, l));
        assert_eq!(again(&listener).unwrap(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_a_socket_again_over_ipv6() {
        let Ok(l) = std::net::TcpListener::bind("[::]:0") else {
            return;
        };
        let port = l.local_addr().unwrap().port();
        let mine = |s: &Socket| s.port == port || s.peer.is_some_and(|p| p.port() == port);
        // one end each of IPv6 and of IPv4 to the same socket
        let a = std::net::TcpStream::connect(("::1", port));
        let _b = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let look = || tcp().unwrap().into_iter().filter(mine);
        soon(1 + u32::from(a.is_ok()), || {
            look().filter(|s| s.listening).map(|s| s.queued).sum()
        });
        let all: Vec<Socket> = look().collect();
        assert!(all.len() >= 3, "{all:?}");
        for s in &all {
            let now = again(s).unwrap().unwrap();
            assert_eq!((now.cookie, now.queued), (s.cookie, s.queued));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sees_a_unix_connection_nobody_has_accepted() {
        use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
        let path = std::env::temp_dir().join(format!("agent-sim-sockets-{}", std::process::id()));
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        // (other tests in this process listen too)
        let fd = format!("/proc/self/fd/{}", l.as_raw_fd());
        let inode = std::fs::metadata(fd).unwrap().ino() as u32;
        assert!(of_process(std::process::id()).any(|i| i == inode));
        let waiting = || {
            let all = local().unwrap();
            all.iter().find(|s| s.inode == inode).unwrap().queued
        };
        assert_eq!(waiting(), 0);
        let _c = std::os::unix::net::UnixStream::connect(&path).unwrap();
        assert_eq!(waiting(), 1);
        std::fs::remove_file(&path).unwrap();
    }
}
