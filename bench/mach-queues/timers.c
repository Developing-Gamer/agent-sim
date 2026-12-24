// What a timer port (mk_timer, which iOS's run loops wait for) does when it is set again, cancelled, watched by a
// kqueue, sent a message, taken out of its set or received from by the server, and how late it is. Built and run by
// bench/mach-queues/run.
//
//   timers SECONDS     (of the last part, in which many timers come and go)
#include "test.h"

typedef struct { header_t h; u32 body[60]; } message_t;
enum { LATE = 20 }; // ms: a wait that ends so long after the time is wrong, and not just a busy machine's

static port_t me;
static int failed;

#define CHECK(call) do { \
	kr_t kr_ = (call); \
	if (kr_) { printf("BAD line %d, %s: %x\n", __LINE__, #call, kr_); fflush(0); _exit(1); } \
} while (0)
// Counts a failure and goes on: the later tests may say more about it
#define EXPECT(what, condition, ...) do { \
	if (!(condition)) { failed++; printf("BAD %s: ", what); printf(__VA_ARGS__); printf("\n"); } \
} while (0)

static u64 now(void) { return mach_absolute_time(); }
static double since(u64 t) { return (double)(long long)(now() - t) / MS; }

static port_t new_set(void) {
	port_t s;
	CHECK(mach_port_allocate(me, RIGHT_SET, &s));
	return s;
}

static port_t new_timer(port_t in) {
	port_t t = mk_timer_create();
	CHECK(mach_port_insert_member(me, t, in));
	return t;
}

static kr_t receive(port_t from, message_t *m, u32 timeout, int options) {
	m->h = (header_t){ .id = -1 };
	return mach_msg(&m->h, RCV_MSG | RCV_TIMEOUT | TRAILER(3) | options, 0, sizeof *m, from, timeout, 0);
}

static u32 queued(port_t p) {
	status_t st;
	u32 n = 10;
	CHECK(mach_port_get_attributes(me, p, RECEIVE_STATUS, &st, &n));
	return st.msgcount;
}

// Whether this is the message XNU sends when `timer` expires: 24 bytes of zeros, and a trailer with the kernel's tokens
static int is_expiry(kr_t kr, const message_t *m, port_t timer) {
	const u32 *trailer = m->body + 6;
	if (kr || m->h.bits != 0x1100 || m->h.size != 48 || m->h.id || m->h.local != timer || m->h.remote) return 0;
	for (int i = 0; i < 6; i++) if (m->body[i]) return 0;
	return trailer[0] == 0 && trailer[1] == 52 && trailer[3] == 0 && trailer[4] == 1 && !trailer[5] && !trailer[7] &&
		!trailer[12];
}

// Waits on `from` for the expiry of `timer`, which has to come `after` ms from `start`
static void expect_expiry(const char *what, port_t from, port_t timer, u64 start, double after, int options) {
	message_t m;
	kr_t kr = receive(from, &m, 1000, options);
	double ms = since(start);
	EXPECT(what, is_expiry(kr, &m, timer) && ms >= after && ms < after + LATE,
		"%x, id %d, size %u after %.2f ms (not %.0f)", kr, m.h.id, m.h.size, ms, after);
}

static void expect_nothing(const char *what, port_t from, u32 timeout) {
	message_t m;
	kr_t kr = receive(from, &m, timeout, 0);
	EXPECT(what, kr == RCV_TIMED_OUT, "%x, id %d", kr, m.h.id);
}

// ---- one timer, waited for on `on`: its port, or the set it is in ----

static void set_and_cancel(const char *what, port_t timer, port_t on) {
	message_t m;
	u64 left, t = now();
	CHECK(mk_timer_arm(timer, t + 5 * MS));
	expect_expiry(what, on, timer, t, 5, 0);
	CHECK(mk_timer_arm(timer, 0));
	expect_expiry(what, on, timer, now(), 0, 0);
	CHECK(mk_timer_arm(timer, 1));
	kr_t kr = receive(on, &m, 1000, 0);
	EXPECT(what, is_expiry(kr, &m, timer) && m.body[8] == 2, "%x, its third message has the number %u", kr, m.body[8]);
	CHECK(mk_timer_arm(timer, ~0ull));
	expect_nothing("set for ever", on, 5);
	t = now();
	CHECK(mk_timer_arm(timer, t + 1000 * MS));
	CHECK(mk_timer_arm(timer, t + 3 * MS));
	expect_expiry("set again for earlier", on, timer, t, 3, 0);
	t = now();
	CHECK(mk_timer_arm(timer, t + 3 * MS));
	CHECK(mk_timer_arm(timer, t + 20 * MS));
	expect_expiry("set again for later", on, timer, t, 20, 0);
	t = now();
	CHECK(mk_timer_arm(timer, t + 5 * MS));
	CHECK(mk_timer_cancel(timer, &left));
	EXPECT(what, left > t + 4 * MS && left < t + 6 * MS, "cancelled, and %lld ticks were left", (long long)(left - t));
	expect_nothing("cancelled", on, 15);
	CHECK(mk_timer_cancel(timer, &left));
	EXPECT(what, left == 0, "cancelled twice, and it was set for %llu", left);
	CHECK(mk_timer_cancel(timer, 0));
}

static void expires_unseen(const char *what, port_t timer, port_t on) {
	u64 left, t;
	for (int i = 0; i < 2; i++) { // the second time its message is there already
		CHECK(mk_timer_arm(timer, now() + MS));
		usleep(5000);
		EXPECT(what, queued(timer) == 1, "expired %d times, and %u messages are queued", i + 1, queued(timer));
		CHECK(mk_timer_cancel(timer, &left));
		EXPECT(what, left == 0 && queued(timer) == 1, "cancelled after it expired: %llu, %u queued", left, queued(timer));
	}
	expect_expiry(what, on, timer, now(), 0, 0);
	expect_nothing(what, on, 5);
	t = now();
	CHECK(mk_timer_arm(timer, 1));
	while (!queued(timer)) ;
	CHECK(mk_timer_arm(timer, t + 8 * MS)); // with its message of the last time queued
	expect_expiry("queued and set again", on, timer, t, 0, 0);
	expect_expiry("queued and set again, the second", on, timer, t, 8, 0);
}

typedef struct { port_t on, timer; u64 start; double after; const char *what; } wait_t;
static volatile int waiting;

static void *waiter(void *arg) {
	wait_t *w = arg;
	message_t m;
	waiting = 1;
	kr_t kr = receive(w->on, &m, 2000, 0);
	double ms = since(w->start);
	EXPECT(w->what, is_expiry(kr, &m, w->timer) && ms >= w->after && ms < w->after + LATE,
		"another thread waited: %x after %.2f ms (not %.0f)", kr, ms, w->after);
	return 0;
}

static void *start_waiter(wait_t *w) {
	void *thread;
	waiting = 0;
	pthread_create(&thread, 0, waiter, w);
	while (!waiting) ;
	return thread;
}

static void set_while_a_thread_waits(const char *what, port_t timer, port_t on) {
	void *result;
	for (int i = 0; i < 4; i++) {
		wait_t w = { on, timer, .after = i == 2 ? 80 : 5, .what = what };
		if (i == 1) CHECK(mk_timer_arm(timer, now() + 100000 * MS)); // for earlier than it is set
		if (i == 2) CHECK(mk_timer_arm(timer, now() + 50 * MS)); // for later
		void *thread = start_waiter(&w);
		usleep(8000);
		if (i == 3) {
			CHECK(mk_timer_arm(timer, now() + 4 * MS));
			CHECK(mk_timer_cancel(timer, 0));
			usleep(6000);
		}
		w.start = now();
		CHECK(mk_timer_arm(timer, w.start + (u64)w.after * MS));
		pthread_join(thread, &result);
	}
}

// With this option the server does the receive
static void received_by_the_server(const char *what, port_t timer, port_t on) {
	u64 t = now();
	CHECK(mk_timer_arm(timer, t + MS));
	usleep(4000);
	expect_expiry(what, on, timer, t, 4, STRICT_REPLY);
	t = now();
	CHECK(mk_timer_arm(timer, t + 5 * MS));
	expect_expiry(what, on, timer, t, 5, STRICT_REPLY);
	t = now();
	CHECK(mk_timer_arm(timer, t + 5 * MS));
	expect_expiry(what, on, timer, t, 5, 0);
}

// ---- a timer and its set ----

static void out_of_its_set(void) {
	port_t s = new_set(), timer = new_timer(s);
	void *result;
	CHECK(mk_timer_arm(timer, now() + 3 * MS));
	CHECK(mach_port_extract_member(me, timer, s));
	expect_nothing("out of its set", s, 8);
	CHECK(mach_port_insert_member(me, timer, s));
	expect_expiry("back in its set", s, timer, now(), 0, 0);
	CHECK(mach_port_extract_member(me, timer, s));
	wait_t w = { s, timer, now(), 12, "put back while a thread waits" };
	CHECK(mk_timer_arm(timer, w.start + 12 * MS));
	void *thread = start_waiter(&w);
	usleep(5000);
	CHECK(mach_port_insert_member(me, timer, s));
	pthread_join(thread, &result);
}

// A kqueue starts to watch the port or its set when the timer is set (0), has expired unseen (1), or has its message
// queued (2)
static void watched_by_a_kqueue(int state, int port) {
	static const struct { long s, ns; } second = { 1, 0 };
	port_t s = new_set(), timer = new_timer(s), on = port ? timer : s;
	u64 t = now();
	CHECK(mk_timer_arm(timer, state == 0 ? t + 10 * MS : state == 1 ? t + MS : 1));
	if (state) usleep(4000);
	while (state == 2 && !queued(timer)) ;
	int queue = kqueue();
	event_t e = { on, -8 /* EVFILT_MACHPORT */, 1 /* EV_ADD */ };
	int n = kevent64(queue, &e, 1, &e, 1, 0, &second);
	double ms = since(t);
	EXPECT("kqueue", n == 1 && (state || (ms >= 10 && ms < 10 + LATE)), "%d on its %s: %d events after %.2f ms", state,
		port ? "port" : "set", n, ms);
	expect_expiry("kqueue", on, timer, now(), 0, 0);
	close(queue);
}

// XNU does not let a timer's receive right go into a message: the send is refused, and the timer goes on
static void sent_away(int unseen) { // (after it expired, or before)
	port_t s = new_set(), timer = new_timer(s), other;
	CHECK(mach_port_allocate(me, RIGHT_RECEIVE, &other));
	u64 t = now();
	CHECK(mk_timer_arm(timer, t + (unseen ? 1 : 10) * MS));
	if (unseen) usleep(3000);
	message_t m = { { BITS(MAKE_SEND, 0) | COMPLEX, 40, other }, { 1, timer, 0, MOVE_RECEIVE << 16 } };
	kr_t kr = mach_msg(&m.h, SEND_MSG, m.h.size, 0, 0, 0, 0);
	EXPECT("sent away", kr == SEND_INVALID_RIGHT, "%x", kr);
	expect_expiry("sent away", unseen ? s : timer, timer, t, unseen ? 1 : 10, 0);
	t = now();
	CHECK(mk_timer_arm(timer, t + 2 * MS));
	expect_expiry("sent away, set again", s, timer, t, 2, 0);
}

static void sent_a_message(void) {
	port_t s = new_set(), timer = new_timer(s);
	message_t m = { { BITS(MAKE_SEND, 0), sizeof m.h, timer, 0, 0, 77 } };
	u64 t = now();
	CHECK(mk_timer_arm(timer, t + 8 * MS));
	CHECK(mach_msg(&m.h, SEND_MSG, m.h.size, 0, 0, 0, 0));
	kr_t kr = receive(s, &m, 100, 0);
	EXPECT("sent a message", !kr && m.h.id == 77 && since(t) < 8, "%x, id %d", kr, m.h.id);
	expect_expiry("sent a message", s, timer, t, 8, 0);
}

static void how_late(void) {
	enum { TIMES = 400, SETTINGS = 20000 };
	static double late[TIMES];
	port_t s = new_set(), timer = new_timer(s);
	message_t m;
	for (int i = 0; i < TIMES; i++) {
		u64 at = now() + MS / 2 + i * 37 % 12000;
		CHECK(mk_timer_arm(timer, at));
		CHECK(receive(s, &m, 1000, 0));
		double x = since(at) * 1000;
		int k = i;
		for (; k > 0 && late[k - 1] > x; k--) late[k] = late[k - 1];
		late[k] = x;
	}
	EXPECT("late", late[0] >= -0.2, "%.2f us early", -late[0]);
	u64 t = now();
	for (int i = 0; i < SETTINGS; i++) mk_timer_arm(timer, t + 100000 * MS + i);
	printf("a wait ends %.0f us after the time (median; 90%% within %.0f), and setting a timer takes %.2f us\n",
		late[TIMES / 2], late[TIMES * 9 / 10], since(t) * 1000 / SETTINGS);
}

// ---- timers that come and go in one set, so that each soon has the place of one before it ----

static port_t crowd;
static volatile int stop;
static volatile port_t resting[4]; // those that must not expire
static volatile u32 came, rested, expired;

static void *come_and_go(void *arg) {
	random_t r = random_from((u32)(u64)arg);
	while (!stop) {
		port_t timer = new_timer(crowd);
		CHECK(mk_timer_arm(timer, now() + rnd(&r, 3000)));
		if (rnd(&r, 2)) CHECK(mk_timer_arm(timer, now() + 200));
		if (rnd(&r, 2)) usleep(20);
		if (rnd(&r, 2)) CHECK(mk_timer_cancel(timer, 0));
		CHECK(mk_timer_destroy(timer));
		came++;
	}
	return 0;
}

static void *rest(void *arg) { // not set at all, or for ever
	int i = (int)(u64)arg;
	for (u32 n = 0; !stop; n++) {
		port_t timer = new_timer(crowd);
		u64 left;
		resting[i] = timer;
		CHECK(mk_timer_cancel(timer, &left));
		EXPECT("a new timer", !left, "is set for %llu", left);
		if (n & 1) CHECK(mk_timer_arm(timer, ~0ull));
		usleep(n % 200);
		CHECK(mk_timer_cancel(timer, &left));
		EXPECT("a resting timer", n & 1 ? left > 1ull << 56 : !left, "is set for %llu", left);
		resting[i] = 0;
		CHECK(mk_timer_destroy(timer));
		rested++;
	}
	return 0;
}

static void *look(void *arg) {
	message_t m;
	while (!stop) {
		kr_t kr = receive(crowd, &m, (u32)(u64)arg, 0);
		if (kr == RCV_TIMED_OUT) continue;
		EXPECT("a timer of many", is_expiry(kr, &m, m.h.local), "%x, id %d", kr, m.h.id);
		for (int i = 0; i < 4; i++) EXPECT("a resting timer", resting[i] != m.h.local, "%x expired", m.h.local);
		expired++;
	}
	return 0;
}

static void many(int seconds) {
	void *thread[12], *result;
	int n = 0;
	crowd = new_set();
	for (u64 i = 0; i < 4; i++) {
		pthread_create(&thread[n++], 0, come_and_go, (void *)i);
		pthread_create(&thread[n++], 0, rest, (void *)i);
		pthread_create(&thread[n++], 0, look, (void *)(i & 1));
	}
	usleep(seconds * 1000000);
	stop = 1;
	while (n) pthread_join(thread[--n], &result);
	printf("%u timers came and went and %u of them expired; %u did not, as they should not\n", came, expired, rested);
}

int main(int argc, char **argv) {
	me = mach_task_self_;
	for (int port = 0; port < 2; port++) {
		port_t s = new_set(), timer = new_timer(s), on = port ? timer : s;
		const char *what = port ? "on its port" : "on its set";
		set_and_cancel(what, timer, on);
		expires_unseen(what, timer, on);
		set_while_a_thread_waits(what, timer, on);
		received_by_the_server(what, timer, on);
		CHECK(mk_timer_arm(timer, now() + 1000 * MS));
		CHECK(mk_timer_destroy(timer));
		EXPECT(what, mk_timer_arm(timer, 1) && mk_timer_cancel(timer, 0), "a destroyed timer can be set or cancelled");
	}
	out_of_its_set();
	for (int state = 0; state < 3; state++) for (int port = 0; port < 2; port++) watched_by_a_kqueue(state, port);
	sent_away(0);
	sent_away(1);
	sent_a_message();
	how_late();
	many(atoi(argv[1]));
	if (failed) printf("BAD: %d checks failed\n", failed);
	else printf("ok\n");
	fflush(0);
	_exit(failed != 0);
}
