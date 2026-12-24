// What the tests use of libSystem. They are compiled on Linux without Apple's SDK, so the few declarations they need
// are written out here, and libSystem.tbd names the symbols.
typedef unsigned char u8;
typedef unsigned int u32, port_t;
typedef unsigned long long u64;
typedef int kr_t;
typedef struct { u32 bits, size; port_t remote, local, voucher; int id; } header_t;
typedef struct {
	u32 pset, seqno, mscount, qlimit, msgcount, sorights;
	int srights, pdrequest, nsrequest;
	u32 flags;
} status_t;
typedef struct { u64 ident; short filter; unsigned short flags; u32 fflags; u64 data, udata, ext[2]; } event_t;

extern port_t mach_task_self_;
extern kr_t mach_port_allocate(port_t, u32, port_t *);
extern kr_t mach_port_insert_right(port_t, port_t, port_t, u32);
extern kr_t mach_port_mod_refs(port_t, port_t, u32, int);
extern kr_t mach_port_deallocate(port_t, port_t);
extern kr_t mach_port_destroy(port_t, port_t);
extern kr_t mach_port_insert_member(port_t, port_t, port_t);
extern kr_t mach_port_extract_member(port_t, port_t, port_t);
extern kr_t mach_port_move_member(port_t, port_t, port_t);
extern kr_t mach_port_get_set_status(port_t, port_t, port_t **, u32 *);
extern kr_t mach_port_get_attributes(port_t, port_t, int, void *, u32 *);
extern kr_t mach_port_set_attributes(port_t, port_t, int, void *, u32);
extern kr_t mach_port_request_notification(port_t, port_t, int, u32, port_t, u32, port_t *);
extern kr_t mach_msg(header_t *, int, u32, u32, port_t, u32, port_t);
extern kr_t vm_deallocate(port_t, unsigned long, unsigned long);
extern port_t mk_timer_create(void);
extern kr_t mk_timer_destroy(port_t), mk_timer_arm(port_t, u64), mk_timer_cancel(port_t, u64 *);
extern u64 mach_absolute_time(void);
extern int kqueue(void), close(int), kevent64(int, const event_t *, int, event_t *, int, u32, const void *);
extern int pthread_create(void **, const void *, void *(*)(void *), void *), pthread_join(void *, void **);
extern int pthread_kill(void *, int), fork(void), waitpid(int, int *, int), usleep(u32);
extern port_t pthread_mach_thread_np(void *);
extern kr_t thread_suspend(port_t), thread_resume(port_t);
extern void *signal(int, void (*)(int));
extern int printf(const char *, ...), fflush(void *), atoi(const char *);
extern void _exit(int);

enum { RIGHT_SEND = 0, RIGHT_RECEIVE = 1, RIGHT_SET = 3 };
enum { MOVE_RECEIVE = 16, MOVE_SEND_ONCE = 18, COPY_SEND = 19, MAKE_SEND = 20, MAKE_SEND_ONCE = 21 };
enum { SEND_MSG = 1, RCV_MSG = 2, RCV_LARGE = 4, RCV_LARGE_IDENTITY = 8, SEND_TIMEOUT = 0x10, RCV_TIMEOUT = 0x100 };
enum { STRICT_REPLY = 0x200, SEND_NOIMPORTANCE = 0x40000 };
enum { SEND_INVALID_DEST = 0x10000003, SEND_TIMED_OUT = 0x10000004, SEND_INVALID_RIGHT = 0x1000000a };
enum { RCV_INVALID_NAME = 0x10004002, RCV_TIMED_OUT = 0x10004003, RCV_TOO_LARGE = 0x10004004 };
enum { RCV_PORT_CHANGED = 0x10004006, RCV_PORT_DIED = 0x10004009 };
enum { ALREADY_IN_SET = 11, NOT_IN_SET = 12, INVALID_NAME = 15, INVALID_RIGHT = 17 };
enum { LIMITS_INFO = 1, RECEIVE_STATUS = 2, NOTIFY_NO_SENDERS = 70, NOTIFY_SEND_ONCE = 71 };
#define BITS(remote, local) ((remote) | (local) << 8)
#define COMPLEX 0x80000000u
#define TRAILER(elements) ((elements) << 24)
#define MS 24000ull // a millisecond of mach_absolute_time(): the phone's clock has 24 MHz

// Random numbers that are the same for the same seed
typedef struct { u64 state; } random_t;

static inline u32 rnd(random_t *r, u32 below) {
	r->state ^= r->state << 13;
	r->state ^= r->state >> 7;
	r->state ^= r->state << 17;
	return (u32)(r->state >> 11) % below;
}

static inline random_t random_from(u32 seed) {
	random_t r = { 88172645463325252ull ^ (seed * 0x9E3779B97F4A7C15ull) };
	for (int i = 0; i < 20; i++) rnd(&r, 2);
	return r;
}
