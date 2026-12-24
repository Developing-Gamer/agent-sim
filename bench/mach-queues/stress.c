// Many threads on the same ports, port sets and timers. Every message has to arrive once, and those of one sender in
// its order; every wait has to be woken; no timer may expire early or be lost. Built and run by bench/mach-queues/run.
//
//   stress SEED SECONDS [signals] [timers] [pauses]
//
// Three threads send to a dozen ports. Two receive on sets of these and one on the ports themselves, while another one
// changes which ports the sets have, and yet another makes and destroys ports in them. Beside them two run loops wait
// on sets of their own, each for a peer that sends to it and waits for its answer. signals: threads are interrupted by
// a handler that sends and receives; timers: the run loops' sets have a timer; pauses: threads are suspended for a
// moment wherever they are, as by a garbage collector, while the others go on.
//
// There are no child processes here: the memory the translator of a phone's programs uses has a lock, and a child that
// is made while another thread holds it hangs. model.c has some, with one thread.
#include "test.h"

enum { PORTS = 12, SETS = 4, SENDERS = 3, LOOPS = 2, THREADS = 24, NUMBERS = 1 << 19 };
enum { NUMBERED = 1, OF_A_NEW_PORT, PING, PONG, OF_A_SIGNAL }; // a message's id: what it is

static port_t me, port[PORTS], set[SETS], signal_port;
static u32 sent[SENDERS][PORTS]; // how many messages this sender has sent to this port
static u32 got[PORTS][NUMBERS]; // the message a port gave as its nth: its sender + 1 and that sender's number for it
static volatile int stop, drained, failed, in_handler;
static u32 seed;
static int with_signals, with_timers, with_pauses, threads;
static void *thread[THREADS];
static struct {
	u32 sent, full, on_sets, on_ports, large, members, new_ports, passes, pings, signals, timers, pauses;
} count;

#define COUNT(what) __atomic_fetch_add(&count.what, 1, __ATOMIC_RELAXED)
#define BAD(...) do { \
	if (!__atomic_exchange_n(&failed, 1, __ATOMIC_SEQ_CST)) { \
		printf("BAD seed %u: ", seed); printf(__VA_ARGS__); printf("\n"); \
		fflush(0); \
		_exit(1); \
	} \
	for (;;) usleep(1000000); \
} while (0)
#define CHECK(call) do { kr_t kr_ = (call); if (kr_) BAD("line %d, %s: %x", __LINE__, #call, kr_); } while (0)

typedef struct { header_t h; u32 sender, port, number, sum, body[200], trailer[20]; } message_t;
enum { EMPTY = sizeof(header_t) + 4 * sizeof(u32) }; // a message without a body

static port_t new_port(void) {
	port_t p;
	CHECK(mach_port_allocate(me, RIGHT_RECEIVE, &p));
	CHECK(mach_port_insert_right(me, p, p, MAKE_SEND));
	return p;
}

static u32 queued(port_t p) {
	status_t st;
	u32 n = 10;
	CHECK(mach_port_get_attributes(me, p, RECEIVE_STATUS, &st, &n));
	return st.msgcount;
}

static u32 sum(const message_t *m) {
	u32 h = m->sender * 31 + m->port * 17 + m->number;
	for (u32 i = 0; i < (m->h.size - EMPTY) / 4; i++) h = (h ^ m->body[i]) * 16777619u;
	return h;
}

static void *sender(void *arg) {
	static const u32 words[] = { 0, 1, 8, 40, 49, 50, 200, 3 };
	u32 me_ = (u32)(u64)arg;
	random_t r = random_from(seed * 64 + 1 + me_);
	while (!stop) {
		int p = rnd(&r, PORTS), wait = rnd(&r, 3) != 0;
		if (sent[me_][p] >= NUMBERS / SENDERS) break; // there is no room to note more
		u32 size = EMPTY + 4 * words[rnd(&r, 8)];
		message_t m = { { BITS(COPY_SEND, 0), size, port[p], 0, 0, NUMBERED }, me_, p, sent[me_][p] + 1 };
		for (u32 i = 0; i < (size - EMPTY) / 4; i++) m.body[i] = rnd(&r, ~0u);
		m.sum = sum(&m);
		kr_t kr = mach_msg(&m.h, SEND_MSG | (wait ? 0 : SEND_TIMEOUT), size, 0, 0, 0, 0);
		if (kr == SEND_TIMED_OUT && !wait) {
			COUNT(full);
			if (m.h.remote) mach_port_deallocate(me, m.h.remote);
		} else {
			CHECK(kr);
			COUNT(sent);
			sent[me_][p]++;
		}
		if (rnd(&r, 200) == 0) usleep(rnd(&r, 300));
	}
	return 0;
}

// Receives on a set or a port, and notes the message under the number the port gave it
static int receive(random_t *r, port_t from, u32 timeout) {
	message_t m;
	int options = RCV_MSG | RCV_TIMEOUT | RCV_LARGE | TRAILER(1);
	kr_t kr = mach_msg(&m.h, options, 0, rnd(r, 8) ? sizeof m : 100, from, timeout, 0);
	if (kr == RCV_TOO_LARGE) {
		COUNT(large);
		kr = mach_msg(&m.h, options, 0, sizeof m, from, 0, 0); // another thread may be faster
	}
	if (kr == RCV_TIMED_OUT) return 0;
	CHECK(kr);
	if (m.h.id == OF_A_NEW_PORT) return 1;
	const u32 *trailer = (u32 *)((u8 *)&m + m.h.size), number = trailer[2];
	if (m.h.id != NUMBERED || m.sender >= SENDERS || m.port >= PORTS || port[m.port] != m.h.local || m.sum != sum(&m) ||
		trailer[1] != 12)
		BAD("a message with id %d, size %u, of sender %u to port %u, number %u", m.h.id, m.h.size, m.sender, m.port,
			m.number);
	if (number >= NUMBERS) BAD("port %u is at number %u", m.port, number);
	u32 this = (m.sender + 1) << 24 | m.number;
	u32 before = __atomic_exchange_n(&got[m.port][number], this, __ATOMIC_SEQ_CST);
	if (before) BAD("port %u gave two messages the number %u: %x and %x", m.port, number, before, this);
	return 1;
}

static void *receive_on_sets(void *arg) {
	random_t r = random_from(seed * 64 + 21 + (u32)(u64)arg);
	while (!drained) {
		port_t from = set[rnd(&r, SETS)];
		if (receive(&r, from, rnd(&r, 4) ? rnd(&r, 3) : 0)) COUNT(on_sets);
	}
	return 0;
}

static void *receive_on_ports(void *arg) {
	random_t r = random_from(seed * 64 + 31);
	while (!drained) {
		port_t from = port[rnd(&r, PORTS)];
		if (receive(&r, from, rnd(&r, 8) == 0)) COUNT(on_ports);
	}
	return 0;
}

static void *change_members(void *arg) {
	random_t r = random_from(seed * 64 + 41);
	while (!stop) {
		port_t p = port[rnd(&r, PORTS)], s = set[rnd(&r, SETS)];
		kr_t kr = rnd(&r, 2) ? mach_port_insert_member(me, p, s) : mach_port_extract_member(me, p, s);
		if (kr != ALREADY_IN_SET && kr != NOT_IN_SET) CHECK(kr);
		COUNT(members);
		if (rnd(&r, 50) == 0) usleep(rnd(&r, 200));
	}
	return 0;
}

// Ports that come and go in the sets, with messages
static void *make_ports(void *arg) {
	random_t r = random_from(seed * 64 + 51);
	while (!stop) {
		port_t p = new_port();
		for (int i = rnd(&r, 3); i > 0; i--) {
			kr_t kr = mach_port_insert_member(me, p, set[rnd(&r, SETS)]);
			if (kr != ALREADY_IN_SET) CHECK(kr);
		}
		for (int i = rnd(&r, 5); i > 0; i--) {
			header_t h = { BITS(COPY_SEND, 0), sizeof h, p, 0, 0, OF_A_NEW_PORT };
			CHECK(mach_msg(&h, SEND_MSG | SEND_TIMEOUT, h.size, 0, 0, 0, 0));
		}
		if (rnd(&r, 4) == 0) usleep(rnd(&r, 100));
		CHECK(mach_port_mod_refs(me, p, RIGHT_RECEIVE, -1));
		CHECK(mach_port_deallocate(me, p));
		COUNT(new_ports);
	}
	return 0;
}

// A run loop as iOS's: it looks at its first port, puts it into its set, waits there, and takes it out again.
typedef struct { int id; port_t in[4], set, back, back_set, timer; } loop_t;
typedef struct { header_t h; u32 number, rest[40]; } ping_t;
static loop_t loops[LOOPS];

// Waits for a message that is sure to come, unless the test is over (0). A wait that nobody ends finds the message
// after its time is up, so that has to be noticed by the time.
static int wait_for(ping_t *m, port_t on, const char *who, int id) {
	enum { PATIENCE = 3000 };
	u64 start = mach_absolute_time();
	kr_t kr = mach_msg(&m->h, RCV_MSG | RCV_TIMEOUT, 0, sizeof *m, on, PATIENCE, 0);
	u64 end = mach_absolute_time();
	if (stop) return !kr;
	if (kr) BAD("%s %d waited for a message and got %x (after %u pings)", who, id, kr, count.pings);
	if (end - start >= PATIENCE * MS)
		BAD("%s %d was not woken when its message came (after %u pings)", who, id, count.pings);
	return 1;
}

static void *run_loop(void *arg) {
	loop_t *l = arg;
	random_t r = random_from(seed * 64 + 61 + l->id);
	u32 armed = 0, expired = 0;
	u64 due = 0, left; // when its timer expires (0: it is not armed)
	ping_t m;
	while (!stop) {
		m.h.local = 0;
		if (rnd(&r, 3) == 0 || mach_msg(&m.h, RCV_MSG | RCV_TIMEOUT, 0, sizeof m, l->in[0], 0, 0)) {
			if (l->timer && !due) {
				due = mach_absolute_time() + rnd(&r, 2 * MS);
				CHECK(mk_timer_arm(l->timer, due));
				armed++;
				if (rnd(&r, 6) == 0) {
					CHECK(mk_timer_cancel(l->timer, &left));
					if (left) {
						due = 0;
						armed--;
					}
				}
			}
			CHECK(mach_port_insert_member(me, l->in[0], l->set));
			if (!wait_for(&m, l->set, "run loop", l->id)) break;
			int late = due && mach_absolute_time() > due + 1000 * MS && m.h.local != l->timer;
			if (late) BAD("the timer of run loop %d is a second late", l->id);
			CHECK(mach_port_extract_member(me, l->in[0], l->set));
			COUNT(passes);
		}
		if (l->timer && m.h.local == l->timer) {
			if (!due || mach_absolute_time() + 3 < due) BAD("the timer of run loop %d expired early", l->id);
			if (m.h.size != 48 || m.h.id) BAD("a timer's message has size %u and id %d", m.h.size, m.h.id);
			due = 0;
			expired++;
			COUNT(timers);
			continue;
		}
		m.h = (header_t){ BITS(COPY_SEND, 0), sizeof m.h + sizeof m.number, l->back, 0, 0, PONG };
		CHECK(mach_msg(&m.h, SEND_MSG, m.h.size, 0, 0, 0, 0));
	}
	if (expired > armed || armed > expired + 1)
		BAD("run loop %d set its timer %u times, and it expired %u times", l->id, armed, expired);
	return 0;
}

// Sends to any of a run loop's ports and waits for its answer, on a port or on the set that has it
static void *peer(void *arg) {
	loop_t *l = arg;
	random_t r = random_from(seed * 64 + 71 + l->id);
	ping_t m;
	for (u32 number = 1; !stop; number++) {
		u32 size = sizeof m.h + sizeof m.number + (rnd(&r, 20) ? 0 : 148);
		m.h = (header_t){ BITS(COPY_SEND, 0), size, l->in[rnd(&r, 4)], 0, 0, PING };
		m.number = number;
		CHECK(mach_msg(&m.h, SEND_MSG, m.h.size, 0, 0, 0, 0));
		if (!(rnd(&r, 2) ? wait_for(&m, l->back_set, "peer (on a set)", l->id) : wait_for(&m, l->back, "peer", l->id))) break;
		if (m.number != number) BAD("peer %d got answer %u to ping %u", l->id, m.number, number);
		COUNT(pings);
		if (rnd(&r, 100) == 0) usleep(rnd(&r, 400));
	}
	// so that the loop sees that it is over
	m.h = (header_t){ BITS(COPY_SEND, 0), sizeof m.h + sizeof m.number, l->in[1], 0, 0, PING };
	mach_msg(&m.h, SEND_MSG | SEND_TIMEOUT, m.h.size, 0, 0, 0, 0);
	return 0;
}

// Interrupts a thread wherever it is, which may be in the middle of a send or a receive
static void handler(int number) {
	if (__atomic_exchange_n(&in_handler, 1, __ATOMIC_ACQUIRE)) return;
	ping_t m = { { BITS(COPY_SEND, 0), sizeof m.h, signal_port, 0, 0, OF_A_SIGNAL } };
	kr_t kr = mach_msg(&m.h, SEND_MSG | SEND_TIMEOUT, m.h.size, 0, 0, 0, 0);
	if (!kr) kr = mach_msg(&m.h, RCV_MSG | RCV_TIMEOUT, 0, sizeof m, signal_port, 0, 0);
	if (kr || m.h.id != OF_A_SIGNAL) BAD("in a signal handler: %x", kr);
	COUNT(signals);
	__atomic_store_n(&in_handler, 0, __ATOMIC_RELEASE);
}

static void *send_signals(void *arg) {
	random_t r = random_from(seed * 64 + 81);
	int others = threads - 1; // it is the last one
	while (!stop) {
		pthread_kill(thread[rnd(&r, others)], 30);
		usleep(50 + rnd(&r, 300));
	}
	return 0;
}

static void *pause_threads(void *arg) {
	random_t r = random_from(seed * 64 + 91);
	int others = threads - 1; // those that were started before it
	while (!stop) {
		port_t it = pthread_mach_thread_np(thread[rnd(&r, others)]);
		CHECK(thread_suspend(it));
		for (u64 start = mach_absolute_time(), time = rnd(&r, MS / 4); mach_absolute_time() - start < time; ) ;
		CHECK(thread_resume(it));
		COUNT(pauses);
		if (rnd(&r, 4) == 0) usleep(rnd(&r, 200));
	}
	return 0;
}

static void start(void *(*run)(void *), void *arg) {
	threads++;
	if (pthread_create(&thread[threads - 1], 0, run, arg)) BAD("pthread_create");
}

static void start_loop(int i) {
	loop_t *l = &loops[i];
	l->id = i;
	CHECK(mach_port_allocate(me, RIGHT_SET, &l->set));
	CHECK(mach_port_allocate(me, RIGHT_SET, &l->back_set));
	for (int k = 0; k < 4; k++) l->in[k] = new_port();
	for (int k = 1; k < 4; k++) CHECK(mach_port_insert_member(me, l->in[k], l->set));
	l->back = new_port();
	CHECK(mach_port_insert_member(me, l->back, l->back_set));
	if (with_timers) {
		l->timer = mk_timer_create();
		CHECK(mach_port_insert_member(me, l->timer, l->set));
	}
	start(run_loop, l);
	start(peer, l);
}

// Every number of every port was given once, and the messages of each sender came in the order in which it sent them
static void check_order(void) {
	u32 all = 0, received = 0;
	for (int i = 0; i < SENDERS; i++) for (int p = 0; p < PORTS; p++) all += sent[i][p];
	for (int p = 0; p < PORTS; p++) {
		u32 last[SENDERS] = { 0 }, n = 10;
		status_t st;
		CHECK(mach_port_get_attributes(me, port[p], RECEIVE_STATUS, &st, &n));
		for (u32 k = 0; k < st.seqno; k++) {
			u32 from = (got[p][k] >> 24) - 1, number = got[p][k] & 0xffffff;
			if (!got[p][k]) BAD("nobody got number %u of port %d", k, p);
			if (number != ++last[from])
				BAD("port %d, number %u: message %u of sender %u, not %u", p, k, number, from, last[from]);
			received++;
		}
	}
	if (received != all) BAD("%u messages were sent and %u received", all, received);
}

int main(int argc, char **argv) {
	me = mach_task_self_;
	seed = atoi(argv[1]);
	int seconds = atoi(argv[2]);
	void *result;
	for (int i = 3; i < argc; i++) {
		with_signals |= argv[i][0] == 's';
		with_timers |= argv[i][0] == 't';
		with_pauses |= argv[i][0] == 'p';
	}
	for (int p = 0; p < PORTS; p++) port[p] = new_port();
	for (int s = 0; s < SETS; s++) {
		CHECK(mach_port_allocate(me, RIGHT_SET, &set[s]));
		for (int p = 0; p < PORTS; p++) if (p % SETS == s || p % 3 == s) CHECK(mach_port_insert_member(me, port[p], set[s]));
	}
	signal_port = new_port();
	signal(30, handler);

	for (u64 i = 0; i < SENDERS; i++) start(sender, (void *)i);
	for (int i = 0; i < LOOPS; i++) start_loop(i);
	for (u64 i = 0; i < 2; i++) start(receive_on_sets, (void *)i);
	start(receive_on_ports, 0);
	start(change_members, 0);
	start(make_ports, 0);
	if (with_pauses) start(pause_threads, 0);
	if (with_signals) start(send_signals, 0);
	usleep(seconds * 1000000);
	stop = 1;

	// the senders first: one that waits for room is woken by the receivers, which go on until every queue is empty
	for (int i = 0; i < SENDERS; i++) pthread_join(thread[i], &result);
	for (int p = 0; p < PORTS; p++) for (int i = 0; queued(port[p]); i++) {
		if (i == 3000) BAD("port %d keeps %u messages", p, queued(port[p]));
		usleep(1000);
	}
	drained = 1;
	for (int i = SENDERS; i < threads; i++) pthread_join(thread[i], &result);
	check_order();
	printf("ok seed %u: %u messages (%u more to a full queue), received on sets %u, on ports %u, %u too large at first; "
		"%u changes of members, %u new ports, %u passes, %u pings, %u timers, %u signals, %u pauses\n", seed, count.sent,
		count.full, count.on_sets, count.on_ports, count.large, count.members, count.new_ports, count.passes, count.pings,
		count.timers, count.signals, count.pauses);
	fflush(0);
	_exit(0);
}
