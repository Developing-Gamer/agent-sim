// Two threads that use the same ports, port sets and timers at the same moment. What both are told, and what is there
// afterwards, has to be what the same operations give one after another, in some order of them. Built and run by
// bench/mach-queues/run.
//
//   races SEED SECONDS [verbose [FIRST AGAIN SECOND]]
//
// One thread goes through a few operations again and again. In half of the runs the other one suspends it wherever it
// is, does all of its own operations, and lets it go on. That is what happens to a thread that loses its CPU, or that a
// garbage collector stops. In the other runs both go on at once. The orders to compare with are run before that, by one
// thread.
//
// An operation is a letter, a port and a set: "x01" takes port 0 out of set 1. Port 2 is a timer. FIRST, AGAIN and
// SECOND are the operations of one case, as below, to run nothing else.
#include "test.h"

enum { PORTS = 3, TIMER = 2, SETS = 2, STEPS = 6, KNOWN = 60, PATIENCE = 20 /* ms */ };
enum { SOON = 60, NOT_SO_SOON = 10000 }; // 2.5 us, and 0.4 ms

typedef struct { port_t port[PORTS], set[SETS]; } names_t;
typedef struct { char said[40]; } outcome_t; // what the first thread was told, what the second one, and what is left

// What is there first, and what the first thread does all the time: the last step leaves everything as it was
static const struct { const char *first, *again; } firsts[] = {
	{ "i00 i10", "x00 i00" }, // a run loop's port
	{ "i00 s00", "x00 i00" }, // the same with a message
	{ "i00 i01", "x00 x01 i01 i00" },
	{ "i00 l00 i10", "x00 i00" }, // with one that the server delivered
	{ "o00 i00 i10", "x00 i00" }, // a port whose queue is the server's
	{ "i01", "m00 m01" },
	{ "i00", "r00" },
	{ "i00 i01", "s00 r00" },
	{ "i10", "s00 p00" },
	{ "i00", "l00 r00" },
	{ "o00 i00 i10", "s00 r00" },
	{ "i00", "s00 x00 r00 i00 r00" },
	{ "i00 i10", "s00 R00" },
	{ "i20", "a22 k20" },
	{ "i20 i00 a22", "x20 i20" },
	{ "i20 i00", "a21 R00" },
	{ "i20", "a21 x20 w00 i20 R00" },
	{ "i21", "a21 P20" },
};

// What the second thread does. The place of what goes is given to the next that comes, so some make something at once
static const char *seconds[] = {
	"x00", "i00", "x00 i00", "m01", "s00", "l00", "r00", "p00", "t00", "T00", "q00", "x00 s00 i00",
	"o00", "o00 s00", "o00 x00", "d00", "d00 n00 i00", "d00 n00 i00 s00", "c01 o00 N01 i01 s00", "d10 o00 n10 i10 s10",
	"O00", "O00 s00", "c01 O00 N01 i11 s10", "d10 O00 n10 i10", "c00", "c00 N00 i00", "c00 N00 i00 s00",
	"c00 N00 i10 s10", "d00 c00 N00 n00 i00",
	"a21", "a22", "k20", "x20", "i20", "x20 i20", "m21", "t20", "p20", "o20", "o20 a22", "o20 a21", "d20",
	"d20 n20 i20 a21", "d20 n20 i20 a22",
};
enum { FIRSTS = sizeof firsts / sizeof *firsts, SECONDS = sizeof seconds / sizeof *seconds };

static port_t me, notify;
static u32 seed;
static int verbose, failed;
static u32 soon = SOON; // when a timer that is set for soon expires
static u64 late; // how much later that may be seen
static random_t r;
static kr_t unknown; // a code that said() has no letter for
static names_t names, old; // as they are now, and as the first thread knows them
static const char *first, *again, *second; // the case
static int steps, seconds_steps, ports; // (a case without a timer has none: that saves a third of the calls)
static u64 seconds_time; // how long the second thread's operations have taken in all the orders
static char usual[STEPS]; // what the first thread is told while it is alone
static struct { int count; outcome_t outcome[KNOWN]; } known[STEPS]; // what whole operations give, for each step
static struct { u32 cases, stopped, free, orders; } count;

#define BAD(...) do { printf("BAD seed %u: ", seed); printf(__VA_ARGS__); printf("\n"); fflush(0); _exit(1); } while (0)
#define CHECK(call) do { kr_t kr_ = (call); if (kr_) BAD("line %d, %s: %x", __LINE__, #call, kr_); } while (0)

static u64 now(void) { return mach_absolute_time(); }
static void pause_for(u64 ticks) { for (u64 start = now(); now() - start < ticks; ) ; }

static int length(const char *operations) { // how many there are
	int n = 0;
	while (operations[n]) n++;
	return (n + 1) / 4;
}

static int uses_timer(const char *operations) {
	for (int i = 0; i < length(operations); i++) if (operations[4 * i + 1] == '2') return 1;
	return 0;
}

// ---- the operations ----

static char said(kr_t kr) {
	switch (kr) {
	case 0: return '0';
	case ALREADY_IN_SET: case NOT_IN_SET: return '=';
	case RCV_TIMED_OUT: case SEND_TIMED_OUT: return '.'; // empty, or full
	case INVALID_NAME: case INVALID_RIGHT: case SEND_INVALID_DEST: case RCV_INVALID_NAME: case RCV_PORT_CHANGED:
	case RCV_PORT_DIED: return '-'; // it is gone
	}
	unknown = kr;
	return '?';
}

static char send(port_t to, u32 size) {
	struct { header_t h; u32 body[80]; } m = { { BITS(MAKE_SEND, 0), size, to, 0, 0, 1 } };
	return said(mach_msg(&m.h, SEND_MSG | SEND_TIMEOUT, size, 0, 0, 0, 0));
}

static char receive(port_t from, u32 timeout) { // m: a message, e: a timer's
	struct { header_t h; u32 body[100]; } m;
	kr_t kr = mach_msg(&m.h, RCV_MSG | RCV_TIMEOUT, 0, sizeof m, from, timeout, 0);
	return kr ? said(kr) : m.h.id == 1 ? 'm' : 'e';
}

static int take_all(port_t from) { // how many messages there were
	int n = 0;
	for (char c; (c = receive(from, 0)) == 'm' || c == 'e'; n++) ;
	return n;
}

static port_t new_port(int p) {
	port_t port = p == TIMER ? mk_timer_create() : 0;
	if (port) return port;
	CHECK(mach_port_allocate(me, RIGHT_RECEIVE, &port));
	CHECK(mach_port_insert_right(me, port, port, MAKE_SEND));
	return port;
}

static port_t new_set(void) {
	port_t set;
	CHECK(mach_port_allocate(me, RIGHT_SET, &set));
	return set;
}

static char destroy(int p, port_t port) {
	if (p == TIMER) return said(mk_timer_destroy(port));
	kr_t kr = mach_port_mod_refs(me, port, RIGHT_RECEIVE, -1);
	mach_port_deallocate(me, port); // the send right
	return said(kr);
}

// A set or a timer that a kqueue has watched is the server's from then on
static char watch(port_t port) {
	static const struct { long s, ns; } at_once;
	int queue = kqueue();
	event_t e = { port, -8 /* EVFILT_MACHPORT */, 1 /* EV_ADD */ };
	int n = kevent64(queue, &e, 1, 0, 0, 0, &at_once);
	close(queue);
	return n < 0 ? '-' : '0';
}

static char do_it(names_t *n, const char *operation) {
	int p = operation[1] - '0', s = operation[2] - '0';
	port_t port = n->port[p], set = n->set[s], before = 0, *members;
	u32 size = 10, limit = 3;
	u64 left = 0;
	status_t st;
	char c;
	switch (operation[0]) {
	case 'i': return said(mach_port_insert_member(me, port, set));
	case 'x': return said(mach_port_extract_member(me, port, set));
	case 'm': return said(mach_port_move_member(me, port, set));
	case 's': return send(port, 40);
	case 'l': return send(port, 300); // too large for the shared memory
	case 'p': return receive(port, 0);
	case 'P': return receive(port, PATIENCE);
	case 'r': return receive(set, 0);
	case 'R': return receive(set, PATIENCE);
	case 'a': return said(mk_timer_arm(port, now() + (s == 1 ? soon : 1ull << 40))); // for soon, or not today
	case 'k': c = said(mk_timer_cancel(port, &left)); return c == '0' && left ? '1' : c;
	case 't': return said(mach_port_get_attributes(me, port, RECEIVE_STATUS, &st, &size));
	case 'T':
		c = said(mach_port_get_set_status(me, set, &members, &size));
		if (c == '0' && size) vm_deallocate(me, (unsigned long)members, size * sizeof *members);
		return c;
	case 'q': return said(mach_port_set_attributes(me, port, LIMITS_INFO, &limit, 1));
	case 'o': // the server has the port's queue from now on
		if (p == TIMER) return watch(port);
		return said(mach_port_request_notification(me, port, NOTIFY_NO_SENDERS, 0, notify, MAKE_SEND_ONCE, &before));
	case 'O': return watch(set);
	case 'd': n->port[p] = 0; return destroy(p, port);
	case 'c': n->set[s] = 0; return said(mach_port_mod_refs(me, set, RIGHT_SET, -1));
	case 'n': n->port[p] = new_port(p); return '0';
	case 'N': n->set[s] = new_set(); return '0';
	case 'w': pause_for(100); return '0'; // until a timer that is set for soon has expired
	}
	BAD("there is no operation %s", operation);
}

// ---- one run ----

// Makes the ports, does what comes first, and the first thread's operations before `step`
static void start_over(int step) {
	for (int p = 0; p < ports; p++) names.port[p] = new_port(p);
	for (int s = 0; s < SETS; s++) names.set[s] = new_set();
	old = names;
	for (int i = 0; i < length(first); i++) do_it(&names, first + 4 * i);
	for (int i = 0; i < step; i++) usual[i] = do_it(&old, again + 4 * i);
}

// Adds to the outcome what is there after a while, and removes it
static void look(outcome_t *o, u64 wait) {
	char *out = o->said + 1 + seconds_steps;
	int left = 0;
	*out++ = ' ';
	if (ports > TIMER) {
		pause_for(wait);
		for (int i = 0; i < 3; i++) do_it(&names, "t20"); // a server that was held up is through with it then
		*out++ = do_it(&names, "k20"); // is it set?
	}
	for (int p = 0; p < ports; p++) left += take_all(names.port[p]);
	*out++ = '0' + left;
	*out++ = ' ';
	for (int p = 0; p < ports; p++) for (int s = 0; s < SETS; s++) { // which ports' messages come from which set?
		send(names.port[p], 40);
		*out++ = '0' + take_all(names.set[s]);
		take_all(names.port[p]);
	}
	*out++ = ' ';
	for (int p = 0; p < ports; p++) for (int s = 0; s < SETS; s++)
		*out++ = said(mach_port_insert_member(me, names.port[p], names.set[s]));
	*out = 0;
	for (int p = 0; p < ports; p++) if (names.port[p]) destroy(p, names.port[p]);
	for (int s = 0; s < SETS; s++) if (names.set[s]) mach_port_mod_refs(me, names.set[s], RIGHT_SET, -1);
	take_all(notify); // what came of the notifications asked for
}

static int same(const outcome_t *a, const outcome_t *b) {
	int i = 0;
	while (a->said[i] && a->said[i] == b->said[i]) i++;
	return a->said[i] == b->said[i];
}

static int is_known(int step, const outcome_t *o) {
	for (int i = 0; i < known[step].count; i++) if (same(&known[step].outcome[i], o)) return 1;
	return 0;
}

// What the first thread was told by its operation at `step`. XNU takes the ports out of a set that is destroyed before
// it tells those who receive on it, so that the set may seem to be empty.
static char answer(int step, char c) {
	char set = again[4 * step + 2];
	if (c != '.' || (again[4 * step] != 'r' && again[4 * step] != 'R')) return c;
	for (int i = 0; i < seconds_steps; i++) if (second[4 * i] == 'c' && second[4 * i + 2] == set) return '-';
	return c;
}

// Runs whole operations: the first thread's at `step` after `before` ones of the second. A timer that is set for soon
// may have expired when the next one comes or not: there is a pause or not, and it is set for later than soon or not.
static void in_order(int step, int before) {
	outcome_t o;
	start_over(step);
	for (int i = 0; i <= seconds_steps; i++) {
		if (rnd(&r, 2)) pause_for(100);
		soon = rnd(&r, 2) ? SOON : NOT_SO_SOON;
		if (i == before) {
			o.said[0] = answer(step, do_it(&old, again + 4 * step));
			if (rnd(&r, 2)) pause_for(100);
		}
		u64 start = now();
		if (i < seconds_steps) o.said[1 + i] = do_it(&names, second + 4 * i);
		seconds_time += now() - start;
	}
	look(&o, late + NOT_SO_SOON);
	soon = SOON;
	count.orders++;
	// a wait that ends without a message is only right when there was none at the end either
	int waited = again[4 * step] == 'R' || again[4 * step] == 'P';
	if (waited && o.said[0] == '.' && before < seconds_steps) return;
	if (!is_known(step, &o) && known[step].count < KNOWN) known[step].outcome[known[step].count++] = o;
}

static volatile int go, stopped, done; // go: what the first thread is to do
static volatile int at; // the step it is at
static volatile char told; // what it was told there
static u32 delay;
enum { UNTIL_STOPPED = 1, ONE_STEP };

static void *first_thread(void *arg) {
	for (;;) {
		while (!go) ;
		int what = go;
		go = 0;
		if (what == ONE_STEP) {
			pause_for(delay);
			told = do_it(&old, again + 4 * at);
		} else for (;; at = (at + 1) % steps) {
			told = do_it(&old, again + 4 * at);
			if (stopped) break; // it was in this operation, or just before or after it
			if (told != usual[at])
				BAD("[%s] A [%s]: step %d alone gave %c and not %c (%x)", first, again, at, told, usual[at], unknown);
		}
		done = 1;
	}
	return 0;
}

// Both threads at once; 0: that took so long that a wait may have ended by itself
static int race(port_t thread, int stop, u32 spread, outcome_t *o) {
	int step = rnd(&r, steps);
	start_over(step);
	at = step;
	stopped = done = 0;
	delay = rnd(&r, spread);
	u32 mine = rnd(&r, stop ? 100 : 30);
	u64 start = now();
	go = stop ? UNTIL_STOPPED : ONE_STEP;
	pause_for(mine);
	if (stop) CHECK(thread_suspend(thread));
	stopped = 1;
	for (int i = 0; i < seconds_steps; i++) o->said[1 + i] = do_it(&names, second + 4 * i);
	int in_time = now() - start < PATIENCE * MS / 2;
	if (stop) CHECK(thread_resume(thread));
	while (!done) ;
	o->said[0] = answer(at, told);
	look(o, late);
	return in_time;
}

static void try_case(port_t thread, u64 time) {
	outcome_t o;
	int bad = 0, runs = 0;
	steps = length(again);
	seconds_steps = length(second);
	if (steps > STEPS || seconds_steps > 20) BAD("too many operations: [%s] [%s]", again, second);
	ports = uses_timer(again) ? PORTS : TIMER;
	seconds_time = 0;
	for (int step = 0; step < steps; step++) {
		known[step].count = 0;
		for (int i = 0; i < 2 * (seconds_steps + 1); i++) in_order(step, i / 2);
	}
	start_over(steps); // (for what it is told usually)
	look(&o, 0);
	u32 spread = 60 + seconds_time / (2 * steps * (seconds_steps + 1));
	for (u64 end = now() + time; now() < end; runs++) {
		int stop = runs & 1;
		unknown = 0;
		if (!race(thread, stop, spread, &o)) continue;
		if (stop) count.stopped++;
		else count.free++;
		if (is_known(at, &o)) continue;
		// perhaps it depends on when a timer expired
		for (int i = 0; i < 40 * (seconds_steps + 1) && !is_known(at, &o); i++) in_order(at, i % (seconds_steps + 1));
		if (is_known(at, &o) || known[at].count == KNOWN) continue;
		if (bad++) continue;
		printf("BAD seed %u: [%s] A [%s] at step %d, B [%s], %s, gave\n  %s%s", seed, first, again, at, second,
			stop ? "with A stopped there" : "both at once", o.said, unknown ? "" : "\n");
		if (unknown) printf(" (? is %x)\n", unknown);
		for (int i = 0; i < known[at].count; i++) printf("  %s would be right\n", known[at].outcome[i].said);
		if (!verbose) {
			fflush(0);
			_exit(1);
		}
	}
	count.cases++;
	failed += bad > 0;
	if (verbose) printf("%s[%s] A [%s] B [%s]: %d of %d runs\n", bad ? "BAD " : "", first, again, second, bad, runs);
}

// Until when a timer of the server, which is later than one in the shared memory, has expired
static u64 how_late(void) {
	enum { TIMES = 21 };
	u64 took[TIMES];
	port_t timer = new_port(TIMER);
	watch(timer);
	for (int i = 0; i < TIMES; i++) {
		u64 start = now();
		CHECK(mk_timer_arm(timer, start + SOON));
		if (receive(timer, 1000) != 'e') BAD("a timer did not expire");
		u64 this = now() - start;
		int k = i;
		for (; k > 0 && took[k - 1] > this; k--) took[k] = took[k - 1];
		took[k] = this;
	}
	destroy(TIMER, timer);
	return took[TIMES / 2] * 3;
}

int main(int argc, char **argv) {
	void *thread;
	port_t its_port;
	me = mach_task_self_;
	seed = atoi(argv[1]);
	r = random_from(seed);
	u64 end = now() + atoi(argv[2]) * 1000 * MS;
	verbose = argc > 3;
	CHECK(mach_port_allocate(me, RIGHT_RECEIVE, &notify));
	if (pthread_create(&thread, 0, first_thread, 0)) BAD("pthread_create");
	its_port = pthread_mach_thread_np(thread);
	late = how_late();
	while (now() < end) {
		if (argc > 6) {
			first = argv[4], again = argv[5], second = argv[6];
			try_case(its_port, 1000 * MS);
			continue;
		}
		int i = rnd(&r, FIRSTS);
		first = firsts[i].first;
		again = firsts[i].again;
		second = seconds[rnd(&r, SECONDS)];
		if (uses_timer(second) && !uses_timer(again)) continue;
		try_case(its_port, 100 * MS);
	}
	if (failed) printf("BAD seed %u: %d of %u cases\n", seed, failed, count.cases);
	else printf("ok seed %u: %u cases, %u times stopped and %u times both at once, compared with %u orders\n", seed,
		count.cases, count.stopped, count.free, count.orders);
	fflush(0);
	_exit(failed > 0);
}
