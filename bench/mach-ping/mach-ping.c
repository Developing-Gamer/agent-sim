// Mach call timings, measured inside a phone: how long one call to darlingserver takes, from an arm64 process.
// Built and run by bench/mach-ping/run, which describes the tests. It is compiled on Linux without Apple's SDK, so the
// few declarations it needs of libSystem are written out here and libSystem.tbd names its symbols.
//
//   mach-ping TEST SECONDS [PROCESSES [MAPPINGS, BLOCKS or THREADS]]
//       each process prints "TEST start 0" when it is warm, then "TEST calls seconds" once a second
typedef unsigned int port_t;
typedef int kr_t;
typedef unsigned long long u64;
typedef struct { unsigned bits, size; port_t remote, local, voucher; int id; } header_t;
typedef struct { header_t h; u64 body[4]; unsigned trailer[20]; } message_t;
typedef struct { u64 ident; short filter; unsigned short flags; unsigned fflags; u64 data, udata, ext[2]; } event_t;

extern port_t mach_task_self_;
extern port_t mach_host_self(void);
extern port_t mach_reply_port(void);
extern kr_t mach_port_allocate(port_t, unsigned, port_t *);
extern kr_t mach_port_mod_refs(port_t, port_t, unsigned, int);
extern kr_t mach_port_deallocate(port_t, port_t);
extern kr_t mach_port_extract_right(port_t, port_t, unsigned, port_t *, unsigned *);
extern kr_t mach_msg(header_t *, int, unsigned, unsigned, port_t, unsigned, port_t);
extern kr_t task_for_pid(port_t, int, port_t *);
extern kr_t mach_make_memory_entry_64(port_t, u64 *, u64, int, port_t *, port_t);
extern kr_t mach_vm_allocate(port_t, u64 *, u64, int);
extern kr_t mach_vm_deallocate(port_t, u64, u64);
extern kr_t mach_vm_read_overwrite(port_t, u64, u64, u64, u64 *);
extern kr_t mach_vm_map(port_t, u64 *, u64, u64, int, port_t, u64, int, int, int, unsigned);
extern u64 clock_gettime_nsec_np(int);
extern int fork(void), waitpid(int, int *, int), kill(int, int), usleep(unsigned), printf(const char *, ...);
extern int strcmp(const char *, const char *), atoi(const char *), fflush(void *), mprotect(void *, unsigned long, int);
extern void *mmap(void *, unsigned long, int, int, int, long long);
extern void _exit(int);
extern int kqueue(void), kevent64(int, const event_t *, int, event_t *, int, unsigned, const void *);
extern int pthread_create(void **, const void *, void *(*)(void *), void *);
typedef void *queue_t;
extern queue_t dispatch_queue_create(const char *, void *);
extern void dispatch_async_f(queue_t, void *, void (*)(void *));

enum { RECEIVE = 1, MOVE_SEND_ONCE = 18, COPY_SEND = 19, MAKE_SEND = 20, MAKE_SEND_ONCE = 21 };
enum { EVENT_ADD = 1, EVENT_DELETE = 2, EVENT_ENABLE = 4, EVENT_DISPATCH = 0x80, EVENT_UDATA = 0x100 };
enum { EVENT_MACHPORT = -8, IMMEDIATE = 1 };
enum { SEND_MSG = 1, RCV_MSG = 2, RCV_TIMEOUT = 0x100, ANYWHERE = 1, READ = 1, WRITE = 2, PAGE = 16384 };
enum { VM_COPY = 0x200000, VM_SHARE = 0x400000 };
#define SHARED_ANON 0x1001
#define PRIVATE_ANON 0x1002
#define BITS(remote, local) ((remote) | (local) << 8)
#define CHECK(call) do { \
	kr_t kr_ = (call); \
	if (kr_) { printf("mach-ping: %s: %d\n", #call, kr_); fflush(0); _exit(1); } \
} while (0)

static port_t me;

static double now(void) { return clock_gettime_nsec_np(8) / 1e9; }

static port_t new_port(void) {
	port_t p;
	CHECK(mach_port_allocate(me, RECEIVE, &p));
	return p;
}

static void null_call(void *arg) { mach_host_self(); }

static void ports_call(void *arg) {
	port_t p = mach_reply_port();
	CHECK(mach_port_mod_refs(me, p, RECEIVE, -1));
}

static void self_call(void *arg) {
	message_t m = { .h = { BITS(MAKE_SEND_ONCE, 0), sizeof m.h + sizeof m.body, *(port_t *)arg, 0, 0, 1 } };
	CHECK(mach_msg(&m.h, SEND_MSG | RCV_MSG, m.h.size, sizeof m, *(port_t *)arg, 0, 0));
}

typedef struct { port_t to, reply; } client_t;

static void rpc_call(void *arg) {
	client_t *c = arg;
	message_t m = { .h = { BITS(COPY_SEND, MAKE_SEND_ONCE), sizeof m.h + sizeof m.body, c->to, c->reply, 0, 1 } };
	CHECK(mach_msg(&m.h, SEND_MSG | RCV_MSG, m.h.size, sizeof m, c->reply, 0, 0));
	if (m.h.id != 101) { printf("mach-ping: wrong reply %d\n", m.h.id); fflush(0); _exit(1); }
}

static void rpc_server(volatile port_t *name) {
	message_t m;
	port_t p = new_port();
	*name = p;
	CHECK(mach_msg(&m.h, RCV_MSG, 0, sizeof m, p, 0, 0));
	for (;;) {
		m.h.bits = BITS(MOVE_SEND_ONCE, 0);
		m.h.size = sizeof m.h + sizeof m.body;
		m.h.local = 0;
		m.h.id += 100;
		CHECK(mach_msg(&m.h, SEND_MSG | RCV_MSG, m.h.size, sizeof m, p, 0, 0));
	}
}

// Event sources on two ports, as libdispatch makes them: an event brings its message along, and its port gives the next
// one when a thread has turned the source on again.
typedef struct { int queue; port_t port[2], reply; } events_t;

static int change(events_t *e, port_t port, int flags) {
	event_t to = { port, EVENT_MACHPORT, flags | EVENT_DISPATCH | EVENT_UDATA, RCV_MSG, 0, 1 };
	return kevent64(e->queue, &to, 1, 0, 0, 0, 0);
}

static void post(port_t port, int id) {
	message_t m = { .h = { BITS(MAKE_SEND, 0), sizeof m.h + sizeof m.body, port, 0, 0, id } };
	CHECK(mach_msg(&m.h, SEND_MSG, m.h.size, 0, 0, 0, 0));
}

// The next message of a port, 0 when none comes in 5 seconds
static int take(port_t port) {
	message_t m;
	return mach_msg(&m.h, RCV_MSG | RCV_TIMEOUT, 0, sizeof m, port, 5000, 0) ? 0 : m.h.id;
}

// Two messages at once for the threads that wait. Each is sent on, so one that is lost or comes twice shows.
static void *event_worker(void *arg) {
	events_t *e = arg;
	for (;;) {
		event_t got;
		if (kevent64(e->queue, 0, 0, &got, 1, 0, 0) != 1) continue;
		int id = ((header_t *)got.ext[0])->id;
		CHECK(change(e, e->port[0], EVENT_ENABLE));
		post(e->reply, id);
	}
}

static void events_call(void *arg) {
	events_t *e = arg;
	for (int id = 1; id < 3; id++) post(e->port[0], id);
	int one = take(e->reply), two = take(e->reply);
	if (one + two == 3) return;
	printf("mach-ping: sent messages 1 and 2, got %d and %d\n", one, two);
	fflush(0);
	_exit(1);
}

// A message to each port. The thread that waits takes one and cancels the other's source: the other message is then
// still on its port or, if it was taken off it already, comes as an event all the same and is readable.
static void *cancel_worker(void *arg) {
	events_t *e = arg;
	for (;;) {
		event_t got;
		header_t h = { 0 };
		u64 size;
		if (kevent64(e->queue, 0, 0, &got, 1, 0, 0) != 1) continue;
		port_t one = got.ident, other = e->port[one == e->port[0]];
		change(e, other, EVENT_DELETE);
		int event = kevent64(e->queue, 0, 0, &got, 1, IMMEDIATE, 0) == 1;
		if (event) mach_vm_read_overwrite(me, got.ext[0], sizeof h, (u64)&h, &size);
		else h.id = take(other);
		CHECK(change(e, other, EVENT_ADD | EVENT_ENABLE));
		CHECK(change(e, one, EVENT_ENABLE));
		post(e->reply, h.id == 1 ? 1 : 2 + event);
	}
}

static void cancel_call(void *arg) {
	events_t *e = arg;
	for (int i = 0; i < 2; i++) post(e->port[i], 1);
	int id = take(e->reply);
	if (id == 1) return;
	printf("mach-ping: the message of a cancelled source is %s\n", id == 3 ? "in memory that was freed" : "lost");
	fflush(0);
	_exit(1);
}

// An entry of 64 KB of the process's memory, mapped once more: the same pages, or a copy of them
static void map_entry(u64 from, int how, int copy) {
	u64 size = 4 * PAGE, at = 0;
	port_t entry = 0;
	CHECK(mach_make_memory_entry_64(me, &size, from, how | READ | WRITE, &entry, 0));
	CHECK(mach_vm_map(me, &at, size, 0, ANYWHERE, entry, 0, copy, READ | WRITE, READ | WRITE, 1));
	*(volatile int *)at += 1;
	CHECK(mach_vm_deallocate(me, at, size));
	CHECK(mach_port_deallocate(me, entry));
}

static void share_call(void *arg) { map_entry(*(u64 *)arg, VM_SHARE, 0); }

static void copy_call(void *arg) { map_entry(*(u64 *)arg, VM_COPY, 1); }

// Blocks on queues of their own that all run at once. Each then hands a block to another queue and is done: every
// worker asks for one more while it is one itself.
enum { BLOCKS = 128 };
static queue_t first[BLOCKS], second[BLOCKS];
static _Atomic int running, go, handed;

static void second_block(void *arg) { handed++; }

static void first_block(void *arg) {
	running++;
	while (!go) usleep(100);
	dispatch_async_f(arg, 0, second_block);
}

static void pool_call(void *arg) {
	int n = *(int *)arg;
	double end = now() + 20;
	running = go = handed = 0;
	for (int i = 0; i < n; i++) dispatch_async_f(first[i], second[i], first_block);
	while (running < n && now() < end) usleep(100);
	go = 1;
	while (handed < n && now() < end) usleep(100);
	if (handed == n) return;
	printf("mach-ping: %d of %d blocks ran at once, and %d of the ones they handed on\n", running, n, handed);
	fflush(0);
	_exit(1);
}

static void run(const char *name, void (*call)(void *), void *arg, int seconds) {
	double end = now() + 0.3;
	while (now() < end) call(arg);
	printf("%s start 0\n", name);
	fflush(0);
	for (int i = 0; i < seconds; i++) {
		u64 n = 0;
		double start = now(), t;
		do { for (int k = 0; k < 16; k++) call(arg); n += 16; } while ((t = now() - start) < 1);
		printf("%s %llu %.4f\n", name, n, t);
		fflush(0);
	}
}

// The calling side of a test. `server` is the process that answers it (rpc) and `name` its port's name there
static void caller(const char *test, int seconds, int count, int server, volatile port_t *name) {
	me = mach_task_self_;
	if (!strcmp(test, "null")) run(test, null_call, 0, seconds);
	else if (!strcmp(test, "ports")) run(test, ports_call, 0, seconds);
	else if (!strcmp(test, "self")) {
		port_t p = new_port();
		run(test, self_call, &p, seconds);
	} else if (!strcmp(test, "events") || !strcmp(test, "cancel")) {
		events_t e = { kqueue(), { new_port(), new_port() }, new_port() };
		int cancel = *test == 'c', threads = cancel ? 1 : count ? count : 2;
		void *thread;
		for (int i = 0; i < 2; i++) CHECK(change(&e, e.port[i], EVENT_ADD | EVENT_ENABLE));
		while (threads--) pthread_create(&thread, 0, cancel ? cancel_worker : event_worker, &e);
		run(test, cancel ? cancel_call : events_call, &e, seconds);
	} else if (!strcmp(test, "rpc")) {
		client_t c = { 0, mach_reply_port() };
		port_t task;
		unsigned type;
		while (!*name) usleep(1000);
		CHECK(task_for_pid(me, server, &task));
		CHECK(mach_port_extract_right(task, *name, MAKE_SEND, &c.to, &type));
		run(test, rpc_call, &c, seconds);
	} else if (!strcmp(test, "share") || !strcmp(test, "copy")) {
		u64 at = 0;
		for (int i = 0; i < count / 2; i++) {
			// two mappings each: neighbours with different protections do not merge
			char *p = mmap(0, 2 * PAGE, READ | WRITE, PRIVATE_ANON, -1, 0);
			mprotect(p, PAGE, READ);
		}
		CHECK(mach_vm_allocate(me, &at, 4 * PAGE, ANYWHERE));
		run(test, *test == 's' ? share_call : copy_call, &at, seconds);
	} else {
		printf("mach-ping: unknown test %s\n", test);
		_exit(2);
	}
}

int main(int argc, char **argv) {
	const char *test = argc > 1 ? argv[1] : "null";
	int seconds = argc > 2 ? atoi(argv[2]) : 1, n = argc > 3 ? atoi(argv[3]) : 1, count = argc > 4 ? atoi(argv[4]) : 0;
	int callers[64], servers[64] = { 0 }, status, failed = 0;
	// Darling's fork hands no ports to the child, so a server's port gets to its caller as a name in shared memory
	volatile port_t *names = mmap(0, PAGE, READ | WRITE, SHARED_ANON, -1, 0);
	if (n < 1 || n > 64) return 2;
	if (!strcmp(test, "pool")) {
		int blocks = count ? count : 100;
		if (blocks < 1 || blocks > BLOCKS) return 2;
		for (int i = 0; i < blocks; i++) {
			first[i] = dispatch_queue_create("first", 0);
			second[i] = dispatch_queue_create("second", 0);
		}
		run(test, pool_call, &blocks, seconds);
		return 0;
	}
	for (int i = 0; i < n; i++) {
		if (!strcmp(test, "rpc") && !(servers[i] = fork())) { me = mach_task_self_; rpc_server(names + i); }
		if (!(callers[i] = fork())) { caller(test, seconds, count, servers[i], names + i); _exit(0); }
	}
	for (int i = 0; i < n; i++) { waitpid(callers[i], &status, 0); failed |= status; }
	for (int i = 0; i < n; i++) if (servers[i]) { kill(servers[i], 9); waitpid(servers[i], 0, 0); }
	return failed != 0;
}
