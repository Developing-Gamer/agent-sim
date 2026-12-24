// Random operations on ports, port sets and timers, each checked against a model of them. One thread does them all, so
// it is known at any time what each queue holds and which ports a set has. Now and then a child process does some, with
// ports of its own. Built and run by bench/mach-queues/run.
//
//   model SEED OPERATIONS [timers] [verbose]
//
// Which of its members gives a receive on a set its message is open (XNU promises no order), but it has to be the first
// one that member has.
#include "test.h"

enum { PORTS = 20, SETS = 6, QUEUE = 120, MOVING = 32 };
enum { HOUR = 3600000 }; // in MS

// A message that should be on a queue. `reply` is the uid of the port its send-once right is for (0: it has none), and
// moving[right - 1] the port whose receive right it carries (0: none).
typedef struct { u32 id, size, sum, reply; int right; } message_t;
// A port and what it should hold. `uid` tells it from others that have had its name, `in` has a bit for each set it is
// in, and `made` counts the send rights made from it.
typedef struct {
	port_t name;
	u32 uid;
	int timer, armed, queued;
	u32 limit, seqno, made, in;
	message_t queue[QUEUE];
} model_t;

static port_t me, set[SETS], notify;
static model_t port[PORTS], moving[MOVING];
static int on_the_way[MOVING]; // moving[i] is in use
static random_t r;
static u32 seed, operation, last_id, last_uid;
// How rarely sets are destroyed, and how often a run loop's pass comes: different ones for different seeds
static u32 calm, loops;
static int timers, verbose, is_child;
static struct { u32 on_ports, on_sets, kept, lost, sent, full, passes, fired, children; } count;
static u8 buf[8192] __attribute__((aligned(8)));
static const u8 zeros[24];

#define SAY(...) do { if (verbose) { printf("%u ", operation); printf(__VA_ARGS__); printf("\n"); } } while (0)
#define BAD(...) do { \
	printf("BAD seed %u, operation %u: ", seed, operation); printf(__VA_ARGS__); printf("\n"); \
	fflush(0); \
	_exit(1); \
} while (0)
#define CHECK(call) do { kr_t kr_ = (call); if (kr_) BAD("%s: %x", #call, kr_); } while (0)

static u32 sum(const u8 *p, u32 n) {
	u32 h = 2166136261u;
	for (u32 i = 0; i < n; i++) h = (h ^ p[i]) * 16777619u;
	return h;
}

static int by_name(port_t name) {
	for (int i = 0; i < PORTS; i++) if (name && port[i].name == name) return i;
	return -1;
}

static model_t *by_uid(u32 uid) {
	for (int i = 0; i < PORTS; i++) if (port[i].name && port[i].uid == uid) return &port[i];
	for (int i = 0; i < MOVING; i++) if (on_the_way[i] && moving[i].uid == uid) return &moving[i];
	return 0;
}

static int any_port(void) {
	int k = rnd(&r, PORTS);
	for (int i = 0; i < PORTS; i++) if (port[(k + i) % PORTS].name) return (k + i) % PORTS;
	return -1;
}

static int any_set(void) {
	int k = rnd(&r, SETS);
	for (int i = 0; i < SETS; i++) if (set[(k + i) % SETS]) return (k + i) % SETS;
	return -1;
}

static int free_port(void) {
	for (int i = 0; i < PORTS; i++) if (!port[i].name) return i;
	return -1;
}

static int is_member(int p, int s) { return port[p].in >> s & 1; }

static void push(model_t *p, message_t m) {
	if (p->queued == QUEUE) BAD("the model's queue is full");
	p->queue[p->queued++] = m;
}

static void pop(int p) {
	port[p].queued--;
	port[p].seqno++;
	for (int i = 0; i < port[p].queued; i++) port[p].queue[i] = port[p].queue[i + 1];
}

// A send-once right goes without having been used: its port is sent the notification that says so
static void once_goes(u32 uid) {
	model_t *p = by_uid(uid);
	if (p) push(p, (message_t){ NOTIFY_SEND_ONCE, 24, sum(zeros, 0), 0, 0 });
}

// A message goes without having been received, and the rights in it
static void lose(const message_t *m) {
	if (m->reply) once_goes(m->reply);
	if (!m->right) return;
	model_t *p = &moving[m->right - 1];
	on_the_way[m->right - 1] = 0;
	for (int i = 0; i < p->queued; i++) lose(&p->queue[i]);
	p->queued = 0;
}

static void forget(int p) {
	port[p].name = port[p].in = 0;
	for (int i = 0; i < port[p].queued; i++) lose(&port[p].queue[i]);
	port[p].queued = 0;
}

// Uses the send-once right a message brought, or gives it up
static void answer(port_t once, u32 uid) {
	model_t *p = by_uid(uid);
	header_t *h = (header_t *)buf;
	u32 size = 24 + 4 * rnd(&r, 20);
	if (rnd(&r, 2)) {
		SAY("  gives up the send-once right of %u", uid);
		mach_port_deallocate(me, once);
		once_goes(uid);
		return;
	}
	for (u32 i = 6; i < 60; i++) ((u32 *)buf)[i] = rnd(&r, ~0u);
	*h = (header_t){ BITS(MOVE_SEND_ONCE, 0), size, once, 0, 0, ++last_id };
	message_t m = { last_id, size, sum(buf + 24, size - 24), 0, 0 };
	kr_t kr = mach_msg(h, SEND_MSG | (rnd(&r, 2) ? SEND_TIMEOUT : 0), size, 0, 0, 0, 0);
	SAY("  answers %u with id %u: %x", uid, m.id, kr);
	if (kr != (p ? 0 : SEND_INVALID_DEST)) BAD("a reply to %u: %x", uid, kr);
	if (p) push(p, m);
	else mach_port_deallocate(me, once);
}

// A receive right that comes back in a message, with its queue. It may have another name now.
static void right_is_back(int right, const char *what) {
	const header_t *h = (header_t *)buf;
	const u32 *body = (u32 *)(buf + 24);
	model_t *m = &moving[right - 1];
	int p = free_port();
	on_the_way[right - 1] = 0;
	if (!(h->bits & COMPLEX) || body[0] != 1 || !body[1]) BAD("%s: id %d brings no right", what, h->id);
	SAY("  the right is port %d now", p);
	if (p < 0) {
		mach_port_destroy(me, body[1]);
		for (int i = 0; i < m->queued; i++) lose(&m->queue[i]);
		return;
	}
	port[p] = *m;
	port[p].name = body[1];
	port[p].in = port[p].seqno = port[p].made = 0;
}

// Receives on port p or, with p < 0, on set s
static void receive(const char *what, int p, int s, u32 timeout) {
	static const struct { int elements; u32 size; } trailers[] = {
		{ 0, 8 }, { 1, 12 }, { 2, 20 }, { 3, 52 }, { 4, 60 }, { 7, 68 },
	};
	header_t *h = (header_t *)buf;
	int kind = rnd(&r, 6), options = RCV_MSG | RCV_TIMEOUT | TRAILER(trailers[kind].elements), ready = 0;
	u32 trailer = trailers[kind].size, room = rnd(&r, 4) ? sizeof buf : 24 + 4 * rnd(&r, 80);
	if (rnd(&r, 3) == 0) options |= RCV_LARGE;
	if (rnd(&r, 3) == 0) options |= RCV_LARGE_IDENTITY;
	for (int i = 0; i < 80; i++) ((u32 *)buf)[i] = 0x5a5a5a5a;
	for (int i = 0; i < PORTS; i++) if (p >= 0 ? i == p : port[i].name && is_member(i, s)) ready += port[i].queued > 0;

	kr_t kr = mach_msg(h, options, 0, room, p >= 0 ? port[p].name : set[s], timeout, 0);
	int from = by_name(h->local); // the header says whose message it was, also when it was too large and is lost
	SAY("%s port %d set %d options %x room %u: %x (%d ready) id %d size %u from %d", what, p, s, options, room, kr, ready,
		h->id, h->size, from);
	if (p >= 0) count.on_ports++;
	else count.on_sets++;
	if (kr == RCV_TIMED_OUT) {
		if (ready) BAD("%s port %d set %d timed out, and %d queues have a message", what, p, s, ready);
		return;
	}
	if (kr && kr != RCV_TOO_LARGE) BAD("%s port %d set %d: %x", what, p, s, kr);
	if (!ready) BAD("%s port %d set %d: %x with id %d, and nothing is queued", what, p, s, kr, h->id);

	if (kr && (options & RCV_LARGE)) { // it stays, and the header has its size and, if asked for, its port
		int found = 0;
		count.kept++;
		for (int i = 0; i < PORTS; i++) {
			if (!port[i].queued || !(p >= 0 ? i == p : is_member(i, s))) continue;
			if (port[i].queue[0].size == h->size && (!(options & RCV_LARGE_IDENTITY) || i == from)) found = 1;
		}
		if (!found || h->size + trailer <= room)
			BAD("%s port %d set %d: size %u of port %d is too large for %u", what, p, s, h->size, from, room);
		return;
	}
	if (from < 0 || (p >= 0 ? from != p : !is_member(from, s)))
		BAD("%s port %d set %d: a message of %d (%x), which is not a member", what, p, s, from, h->local);
	if (!port[from].queued) BAD("%s port %d set %d: id %d of port %d, which has none", what, p, s, h->id, from);
	message_t m = port[from].queue[0];
	u32 seqno = port[from].seqno;
	if (h->id != (int)m.id) BAD("%s port %d set %d: id %d, the first of port %d is %u", what, p, s, h->id, from, m.id);
	if ((m.size + trailer > room) != (kr == RCV_TOO_LARGE))
		BAD("%s port %d set %d: %x for size %u and room %u", what, p, s, kr, m.size, room);
	pop(from);
	if (kr) {
		count.lost++;
		lose(&m);
		return;
	}
	u32 *t = (u32 *)(buf + ((h->size + 3) & ~3u));
	if (h->size != m.size || (h->remote != 0) != (m.reply != 0) || t[0] != 0 || t[1] != trailer ||
		(kind >= 1 && t[2] != seqno) || (kind >= 2 && m.id && t[3] == 0x5a5a5a5a))
		BAD("%s port %d: id %u has size %u (%u), a reply right %x (of %u), trailer %x %u (%u), number %u (%u)", what, from,
			m.id, h->size, m.size, h->remote, m.reply, t[0], t[1], trailer, t[2], seqno);
	if (m.right) right_is_back(m.right, what);
	else if (sum(buf + 24, h->size - 24) != m.sum) BAD("%s port %d: id %u has another body", what, from, m.id);
	if (h->remote) answer(h->remote, m.reply);
}

// Sends port p a message, with the receive right of another port in it or not
static void send(int p, int with_right) {
	static const u32 sizes[] = { 24, 28, 64, 100, 236, 240, 1000, 48 };
	header_t *h = (header_t *)buf;
	u32 *body = (u32 *)(buf + 24), size = sizes[rnd(&r, 8)];
	int make = rnd(&r, 3) == 0, reply = rnd(&r, 8) == 0 ? any_port() : -1, right = -1, slot = -1;
	int options = SEND_MSG | SEND_TIMEOUT | (rnd(&r, 4) ? 0 : SEND_NOIMPORTANCE);
	if (reply >= 0 && port[reply].timer) reply = -1;
	for (u32 i = 6; i < 250; i++) ((u32 *)buf)[i] = rnd(&r, ~0u);
	*h = (header_t){ BITS(make ? MAKE_SEND : COPY_SEND, reply >= 0 ? MAKE_SEND_ONCE : 0), size, port[p].name,
		reply >= 0 ? port[reply].name : 0, 0, ++last_id };
	if (with_right) {
		right = any_port();
		if (right == p || right == reply || port[right].timer) right = -1;
		if (right >= 0) for (slot = 0; slot < MOVING && on_the_way[slot]; slot++) ;
		if (slot == MOVING) right = -1;
	}
	if (right >= 0) {
		body[0] = 1;
		body[1] = port[right].name;
		body[2] = 0;
		body[3] = MOVE_RECEIVE << 16;
		h->bits |= COMPLEX;
		size = h->size = 40;
	}
	message_t m = { last_id, size, sum(buf + 24, size - 24), reply >= 0 ? port[reply].uid : 0, right >= 0 ? slot + 1 : 0 };
	kr_t kr = mach_msg(h, options, size, 0, 0, 0, 0);
	SAY("send to %d make %d reply %d size %u right %d id %u options %x: %x", p, make, reply, size, right, m.id, options,
		kr);
	count.sent++;
	if (kr == SEND_INVALID_DEST && !make) return; // there is no send right
	int full = port[p].queued >= (int)port[p].limit;
	if (kr != (full ? SEND_TIMED_OUT : 0))
		BAD("send to %d (%d queued, limit %u): %x", p, port[p].queued, port[p].limit, kr);
	port[p].made += make;
	if (!full) {
		push(&port[p], m);
		if (right < 0) return;
		moving[slot] = port[right];
		on_the_way[slot] = 1;
		port[right].name = port[right].in = port[right].queued = 0;
		return;
	}
	count.full++; // the rights came back
	if (h->remote) mach_port_deallocate(me, h->remote);
	if (right >= 0) {
		if (!body[1]) BAD("a send that timed out did not give the receive right back");
		port[right].name = body[1];
		port[right].in = port[right].seqno = port[right].made = 0;
	}
	if (reply >= 0) {
		if (!h->local) BAD("a send that timed out kept the reply right");
		mach_port_deallocate(me, h->local);
		once_goes(port[reply].uid);
	}
}

// ---- the operations: p is a port and s a set, any of those there are ----

static void check_status(int p, int s) {
	model_t *m = &port[p];
	status_t st;
	u32 n = 10;
	kr_t kr = mach_port_get_attributes(me, m->name, RECEIVE_STATUS, &st, &n);
	SAY("status of %d: %x, %u queued, seqno %u", p, kr, st.msgcount, st.seqno);
	if (kr || st.msgcount != (u32)m->queued || st.seqno != m->seqno || (!m->timer && st.mscount != m->made) ||
		st.qlimit != m->limit || (m->in && !st.pset))
		BAD("status of %d: %x, %u queued (%d), seqno %u (%u), mscount %u (%u), limit %u (%u), in a set %u (%x)", p, kr,
			st.msgcount, m->queued, st.seqno, m->seqno, st.mscount, m->made, st.qlimit, m->limit, st.pset, m->in);
}

static void check_members(int p, int s) {
	port_t *name = 0;
	u32 n = 0, want = 0, got = 0;
	kr_t kr = mach_port_get_set_status(me, set[s], &name, &n);
	SAY("members of set %d: %x, %u", s, kr, n);
	for (int i = 0; i < PORTS; i++) if (port[i].name && is_member(i, s)) want |= 1u << i;
	for (u32 i = 0; !kr && i < n; i++) {
		int x = by_name(name[i]);
		if (x < 0) BAD("set %d has the unknown member %x", s, name[i]);
		got |= 1u << x;
	}
	if (kr || got != want) BAD("members of set %d: %x, %x (%x)", s, kr, got, want);
	if (n) vm_deallocate(me, (unsigned long)name, n * sizeof *name);
	if (rnd(&r, 2)) check_status(p, s);
}

static void new_port(int p, int s) {
	int i = free_port();
	if (i < 0) return;
	port[i] = (model_t){ .uid = ++last_uid, .limit = 5 };
	CHECK(mach_port_allocate(me, RIGHT_RECEIVE, &port[i].name));
	port[i].made = rnd(&r, 5) != 0;
	if (port[i].made) CHECK(mach_port_insert_right(me, port[i].name, port[i].name, MAKE_SEND));
	SAY("port %d is %x", i, port[i].name);
}

static void new_set(int p, int s) {
	for (int i = 0; i < SETS; i++) {
		if (set[i]) continue;
		CHECK(mach_port_allocate(me, RIGHT_SET, &set[i]));
		SAY("set %d is %x", i, set[i]);
		return;
	}
}

static void destroy_port(int p, int s) {
	SAY("destroy port %d", p);
	if (port[p].timer) {
		CHECK(mk_timer_destroy(port[p].name));
	} else {
		CHECK(mach_port_mod_refs(me, port[p].name, RIGHT_RECEIVE, -1));
		for (int i = 0; i < 100 && !mach_port_deallocate(me, port[p].name); i++) ; // the send rights
	}
	forget(p);
}

static void destroy_set(int p, int s) {
	if (rnd(&r, 1 + 4 * calm)) return;
	SAY("destroy set %d", s);
	CHECK(mach_port_mod_refs(me, set[s], RIGHT_SET, -1));
	set[s] = 0;
	for (int i = 0; i < PORTS; i++) port[i].in &= ~(1u << s);
}

static void insert(int p, int s) {
	int in = is_member(p, s);
	kr_t kr = mach_port_insert_member(me, port[p].name, set[s]);
	SAY("insert %d into %d: %x", p, s, kr);
	if (kr != (in ? ALREADY_IN_SET : 0)) BAD("insert %d into %d (%d): %x", p, s, in, kr);
	port[p].in |= 1u << s;
}

static void extract(int p, int s) {
	int in = is_member(p, s);
	kr_t kr = mach_port_extract_member(me, port[p].name, set[s]);
	SAY("extract %d from %d: %x", p, s, kr);
	if (kr != (in ? 0 : NOT_IN_SET)) BAD("extract %d from %d (%d): %x", p, s, in, kr);
	port[p].in &= ~(1u << s);
}

static void move(int p, int s) { // into one set, or out of all
	if (rnd(&r, 1 + calm)) return;
	if (!rnd(&r, 2)) s = -1;
	kr_t kr = mach_port_move_member(me, port[p].name, s < 0 ? 0 : set[s]);
	SAY("move %d to %d: %x", p, s, kr);
	if (kr) BAD("move %d (in %x) to %d: %x", p, port[p].in, s, kr);
	port[p].in = s < 0 ? 0 : 1u << s;
}

static void send_message(int p, int s) { if (!port[p].timer) send(p, rnd(&r, 40) == 0); }

static void receive_on_port(int p, int s) { receive("receive", p, -1, 0); }

static void receive_on_set(int p, int s) { receive("receive", -1, s, 0); }

static void change_limit(int p, int s) {
	port[p].limit = 1 + rnd(&r, 10);
	SAY("limit of %d: %u", p, port[p].limit);
	CHECK(mach_port_set_attributes(me, port[p].name, LIMITS_INFO, &port[p].limit, 1));
}

// A notification when the port has no send rights any more: a port with one is the server's
static void ask_for_notification(int p, int s) {
	if (rnd(&r, 1 + 3 * calm)) return;
	port_t before = 0;
	int on = rnd(&r, 3) != 0;
	kr_t kr = mach_port_request_notification(me, port[p].name, NOTIFY_NO_SENDERS, 0, on ? notify : 0,
		on ? MAKE_SEND_ONCE : MOVE_SEND_ONCE, &before);
	SAY("notification of %d, %d: %x", p, on, kr);
	if (before) mach_port_deallocate(me, before);
}

static void take_notification(int p, int s) {
	header_t *h = (header_t *)buf;
	if (!mach_msg(h, RCV_MSG | RCV_TIMEOUT, 0, sizeof buf, notify, 0, 0) && h->remote) mach_port_deallocate(me, h->remote);
}

static void new_timer(int p, int s) {
	int i = free_port();
	status_t st;
	u32 n = 10;
	if (i < 0) return;
	port[i] = (model_t){ .uid = ++last_uid, .timer = 1, .name = mk_timer_create() };
	SAY("timer %d is %x", i, port[i].name);
	CHECK(mach_port_get_attributes(me, port[i].name, RECEIVE_STATUS, &st, &n));
	port[i].limit = st.qlimit;
}

static void wait_for_timer(int p) {
	status_t st = { 0 };
	int s = -1;
	if (rnd(&r, 2)) { // nobody receives: its message is there all the same
		for (int i = 0; i < 1000 && !st.msgcount; i++) {
			u32 n = 10;
			CHECK(mach_port_get_attributes(me, port[p].name, RECEIVE_STATUS, &st, &n));
			if (!st.msgcount) usleep(500);
		}
		if (!st.msgcount) BAD("timer %d never expired", p);
		return;
	}
	// in one of its sets, if no other member has a message
	for (int i = 0; i < SETS; i++) if (is_member(p, i)) s = i;
	for (int i = 0; s >= 0 && i < PORTS; i++) if (i != p && port[i].name && is_member(i, s) && port[i].queued) s = -1;
	receive("wait for the timer", s < 0 ? p : -1, s, 1000);
}

static void use_timer(int p, int s) {
	for (int i = 0; i < PORTS && !port[p].timer; i++) p = (p + 1) % PORTS;
	model_t *m = &port[p];
	if (!m->name || !m->timer) return;
	u32 what = rnd(&r, 4);
	u64 left = 0, t = mach_absolute_time();
	if (what == 0) {
		SAY("timer %d: in an hour", p);
		CHECK(mk_timer_arm(m->name, t + HOUR * MS));
		m->armed = 1;
	} else if (what == 1) {
		CHECK(mk_timer_cancel(m->name, &left));
		SAY("timer %d: cancelled, %d", p, left > t);
		if ((left > t) != m->armed) BAD("cancel timer %d, armed %d: it says %llu at %llu", p, m->armed, left, t);
		m->armed = 0;
	} else { // long ago, or in 0.3 ms
		SAY("timer %d: now", p);
		CHECK(mk_timer_arm(m->name, what == 2 ? 1 : t + 3 * MS / 10));
		m->armed = 0;
		count.fired++;
		if (m->queued) { // with a message there, its expiry adds none
			usleep(2000);
			return;
		}
		push(m, (message_t){ 0, 48, sum(zeros, 24), 0, 0 });
		wait_for_timer(p);
	}
}

// What a run loop does: looks at its first port, puts it into its set, waits there, takes it out again
static void pass(int p, int s) {
	count.passes++;
	if (rnd(&r, 2)) receive("look", p, -1, 0);
	if (!is_member(p, s)) insert(p, s);
	if (rnd(&r, 4) == 0 && !port[p].timer) send(p, 0);
	receive("pass", -1, s, rnd(&r, 20) ? 0 : 2);
	if (rnd(&r, 8) == 0) receive("pass", -1, s, 0);
	extract(p, s);
	if (rnd(&r, 4) == 0) receive("after the pass", -1, s, 0);
	if (rnd(&r, 4) == 0) check_status(p, s);
}

static void run(u32 how_many);

// A child process has none of its parent's ports, and queues of its own
static void have_a_child(int p, int s) {
	int status = 0;
	if (is_child || rnd(&r, 8)) return;
	SAY("a child");
	fflush(0);
	int pid = fork();
	if (!pid) {
		is_child = 1;
		me = mach_task_self_;
		for (int i = 0; i < PORTS; i++) port[i].name = port[i].queued = 0;
		for (int i = 0; i < SETS; i++) set[i] = 0;
		for (int i = 0; i < MOVING; i++) on_the_way[i] = 0;
		CHECK(mach_port_allocate(me, RIGHT_RECEIVE, &notify));
		run(300);
		_exit(0);
	}
	if (pid < 0 || waitpid(pid, &status, 0) != pid || status) BAD("child %d ended with status %x", pid, status);
	count.children++;
}

enum { PORT = 1, SET = 2, TIMER = 4 }; // what an operation needs
static const struct { u32 share, needs; void (*run)(int p, int s); } operations[] = {
	{ 6, 0, new_port },
	{ 3, 0, new_set },
	{ 2, PORT, destroy_port },
	{ 1, PORT | SET, destroy_set },
	{ 10, PORT | SET, insert },
	{ 7, PORT | SET, extract },
	{ 2, PORT, move },
	{ 24, PORT, send_message },
	{ 11, PORT, receive_on_port },
	{ 14, PORT | SET, receive_on_set },
	{ 10, PORT | SET, check_members },
	{ 3, PORT, check_status },
	{ 1, PORT, change_limit },
	{ 1, PORT, ask_for_notification },
	{ 1, PORT, take_notification },
	{ 1, PORT | TIMER, new_timer },
	{ 3, PORT | TIMER, use_timer },
	{ 1, 0, have_a_child },
	{ 20, PORT | SET, pass }, // (`loops` of them: 0, 10 or 20)
};

static void run(u32 how_many) {
	for (u32 end = operation + how_many; operation < end; operation++) {
		int p = any_port(), s = any_set(), i = 0;
		u32 x = rnd(&r, 101 + loops);
		for (; x >= operations[i].share; i++) x -= operations[i].share;
		u32 needs = operations[i].needs;
		if ((needs & PORT && p < 0) || (needs & SET && s < 0) || (needs & TIMER && !timers)) continue;
		operations[i].run(p, s);
	}
	for (int p = 0; p < PORTS; p++) while (port[p].name && port[p].queued) receive("drain", p, -1, 0);
}

int main(int argc, char **argv) {
	me = mach_task_self_;
	seed = atoi(argv[1]);
	r = random_from(seed);
	for (int i = 3; i < argc; i++) {
		timers |= argv[i][0] == 't';
		verbose |= argv[i][0] == 'v';
	}
	CHECK(mach_port_allocate(me, RIGHT_RECEIVE, &notify));
	calm = rnd(&r, 3);
	loops = 10 * rnd(&r, 3);
	run(atoi(argv[2]));
	printf("ok seed %u: %u operations: %u receives on ports and %u on sets (%u too large and kept, %u lost), %u sends "
		"(%u to a full queue), %u passes, %u timers, %u children\n", seed, operation, count.on_ports, count.on_sets,
		count.kept, count.lost, count.sent, count.full, count.passes, count.fired, count.children);
	fflush(0);
	_exit(0);
}
