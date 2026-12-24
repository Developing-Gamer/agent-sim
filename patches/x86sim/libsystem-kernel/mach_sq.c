/*
 * This file is part of Darling.
 *
 * Copyright (C) 2026 Lubos Dolezel
 *
 * Darling is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * Darling is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with Darling.  If not, see <http://www.gnu.org/licenses/>.
 */

// The task's side of shared message queues (darlingserver/mach-sq.h, darlingserver's duct-tape/src/mach_sq.c).
//
// This is x86Sim 0.8.1's src/libsystem_kernel/emulation/src/xnu_syscall/mach/impl/mach_sq.c (in darling-xnu), which
// sends and receives messages here. agent-sim added that a task keeps the members of its port sets and its timers
// itself, and that the file is built on its own: ../0053-libsystem-kernel-run-loops-without-calls.py puts it in the
// place the original has in x86Sim's libsystem_kernel.dylib.
//
// A send is done here when it is a simple message (no descriptors, no reply port, no voucher) of at most DSQ_MSG_MAX
// bytes with a COPY_SEND or MAKE_SEND destination right (on every architecture) to a port of this task that the server
// put in shared-queue mode. The message goes into a node of the port's queue; the receiver gets it from
// there. A receive is done here when the port is in the mode and its next message is such a node. Whatever
// else the queue holds (messages the server delivered) is received through the server, in queue order.
//
// Everything else, and anything that fails a check here, goes to the server unchanged, which answers as it
// always did: this code never produces an error the server would not.

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include <darlingserver/mach-sq.h>
#include <darlingserver/rpc-supplement.h>

// ---- what Darling's headers and the rest of the library give ---------------------------
//
// This file is built on its own (see block.lds): the functions and variables declared here are the library's, at
// their addresses in the libsystem_kernel.dylib of x86Sim 0.8.1.

typedef uint32_t mach_port_name_t;
typedef uint32_t mach_msg_size_t;
typedef uint32_t mach_msg_timeout_t;
typedef uint32_t mach_msg_type_name_t;
typedef int32_t mach_msg_option_t;
typedef int32_t mach_msg_return_t;

typedef struct
{
	uint32_t msgh_bits;
	mach_msg_size_t msgh_size;
	mach_port_name_t msgh_remote_port;
	mach_port_name_t msgh_local_port;
	mach_port_name_t msgh_voucher_port;
	int32_t msgh_id;
} mach_msg_header_t;

#define MACH_PORT_NULL 0

#define MACH_MSGH_BITS_LOCAL_MASK 0x00001f00u
#define MACH_MSGH_BITS_COMPLEX    0x80000000u
#define MACH_MSGH_BITS_USER       0x801f1f1fu
#define MACH_MSGH_BITS(remote, local) ((remote) | ((local) << 8))
#define MACH_MSGH_BITS_REMOTE(bits)   ((bits) & 0x1fu)
#define MACH_MSGH_BITS_VOUCHER(bits)  (((bits) & 0x001f0000u) >> 16)

#define MACH_MSG_TYPE_COPY_SEND 19
#define MACH_MSG_TYPE_MAKE_SEND 20

#define MACH_SEND_MSG                    0x00000001
#define MACH_RCV_MSG                     0x00000002
#define MACH_RCV_LARGE                   0x00000004
#define MACH_RCV_LARGE_IDENTITY          0x00000008
#define MACH_SEND_TIMEOUT                0x00000010
#define MACH_SEND_OVERRIDE               0x00000020
#define MACH_SEND_INTERRUPT              0x00000040
#define MACH_SEND_NOTIFY                 0x00000080
#define MACH_RCV_TIMEOUT                 0x00000100
#define MACH_MSG_STRICT_REPLY            0x00000200
#define MACH_RCV_INTERRUPT               0x00000400
#define MACH_RCV_VOUCHER                 0x00000800
#define MACH_RCV_GUARDED_DESC            0x00001000
#define MACH_RCV_SYNC_WAIT               0x00004000
#define MACH_RCV_SYNC_PEEK               0x00008000
#define MACH_SEND_TRAILER                0x00020000
#define MACH_SEND_NOIMPORTANCE           0x00040000
#define MACH_SEND_SYNC_OVERRIDE          0x00100000
#define MACH_SEND_PROPAGATE_QOS          0x00200000
#define MACH_SEND_SYNC_BOOTSTRAP_CHECKIN 0x00800000
#define MACH_RCV_TRAILER_MASK            0x0f000000

#define MACH_MSG_SUCCESS      0x00000000
#define MACH_SEND_TIMED_OUT   0x10000004
#define MACH_SEND_INTERRUPTED 0x10000007
#define MACH_RCV_TIMED_OUT    0x10004003
#define MACH_RCV_TOO_LARGE    0x10004004
#define MACH_RCV_INTERRUPTED  0x10004005
#define MACH_RCV_PORT_CHANGED 0x10004006
#define MACH_RCV_INVALID_DATA 0x10004008

#define LINUX_EINTR     4
#define LINUX_ETIMEDOUT 110

#define LINUX_NR_close              3
#define LINUX_NR_mmap               9
#define LINUX_NR_madvise            28
#define LINUX_NR_nanosleep          35
#define LINUX_NR_getpid             39
#define LINUX_NR_gettid             186
#define LINUX_NR_futex              202
#define LINUX_NR_clock_gettime      228
#define LINUX_NR_rt_tgsigqueueinfo  297
#define LINUX_NR_process_vm_readv   310
#define LINUX_NR_process_vm_writev  311

struct linux_siginfo;

static inline long linux_syscall(long nr, long a1, long a2, long a3, long a4, long a5, long a6)
{
	register long r10 __asm__("r10") = a4;
	register long r8 __asm__("r8") = a5;
	register long r9 __asm__("r9") = a6;
	long result;

	__asm__ volatile("syscall" : "=a"(result) : "a"(nr), "D"(a1), "S"(a2), "d"(a3), "r"(r10), "r"(r8), "r"(r9) :
		"rcx", "r11", "memory");
	return result;
}

// signals deferred by this file: the library's __PTK_DARLING_KEY1 (_pthread_setspecific_direct())
#define SQ_TSD "%%gs:0x648"

static inline void sq_tsd_set(void* value)
{
	__asm__ volatile("movq %0, " SQ_TSD : : "r"(value) : "memory");
}

static inline void* sq_tsd_get(void)
{
	void* value;
	__asm__ volatile("movq " SQ_TSD ", %0" : "=r"(value));
	return value;
}

// (hidden: reached with an address relative to the code, not through a table)
#pragma GCC visibility push(hidden)
extern int sq_state;
extern dsq_view_t sq_view;
extern int sq_pid;
extern mach_port_name_t mach_task_self_;

bool bsdthread_registered(void);
void __simple_printf(const char* format, ...);
_Noreturn void __simple_abort(void);
int __darling_vdso_clock_gettime(int clock, void* ts); // 0, or -1: make the system call
int dserver_rpc_mach_sq_attach(int* s_object, int* q_object);
int dserver_rpc_mach_msg_overwrite(void* msg, int32_t option, uint32_t send_size, uint32_t rcv_size, uint32_t rcv_name,
		uint32_t timeout, uint32_t priority, void* rcv_msg);
int dserver_rpc_mach_msg_sq_receive(void* msg, int32_t option, uint32_t rcv_size, uint32_t rcv_name, uint32_t timeout);
int dserver_rpc_mach_port_insert_member(uint32_t target, uint32_t name, uint32_t pset);
int dserver_rpc_mach_port_extract_member(uint32_t target, uint32_t name, uint32_t pset);
int dserver_rpc_mk_timer_arm(uint32_t name, uint64_t expire_time);
int dserver_rpc_mk_timer_cancel(uint32_t name, uint64_t* result_time);
#pragma GCC visibility pop

// what the compiler calls for copies it does not write out (all of at most DSQ_NODE_SIZE bytes)
void* memcpy(void* restrict dst, const void* restrict src, size_t size)
{
	void* result = dst;
	__asm__ volatile("rep movsb" : "+D"(dst), "+S"(src), "+c"(size) : : "memory");
	return result;
}

void* memset(void* dst, int value, size_t size)
{
	void* result = dst;
	__asm__ volatile("rep stosb" : "+D"(dst), "+c"(size) : "a"(value) : "memory");
	return result;
}

// the shared operations are compiled in here, so that they are inlined
#include <mach-sq.c>

// ---- constants --------------------------------------------------------------------------

#define SQ_FUTEX_WAIT_BITSET      9
#define SQ_FUTEX_WAKE             1
#define SQ_FUTEX_BITSET_MATCH_ANY 0xffffffff
#define SQ_CLOCK_MONOTONIC        1
#define SQ_PROT_READ              1
#define SQ_PROT_WRITE             2
#define SQ_MAP_SHARED             1
#define SQ_MADV_DONTFORK          10

// CAS attempts on a contended queue word before the call goes to the server
#define SQ_ATTEMPTS 64
// how often a thread sleeps (sq_nap()) for the server to finish a change of the region: more than a second in all
#define SQ_NAPS 10000

// the option bits darlingserver's mach_msg_overwrite_trap() keeps (XNU's MACH_MSG_OPTION_USER, which the
// SDK only defines for the kernel); it ignores all others
#define SQ_OPTION_USER (MACH_SEND_MSG | MACH_SEND_TIMEOUT | MACH_SEND_NOTIFY | MACH_SEND_OVERRIDE | \
		MACH_SEND_TRAILER | MACH_SEND_NOIMPORTANCE | MACH_SEND_SYNC_OVERRIDE | MACH_SEND_PROPAGATE_QOS | \
		MACH_SEND_SYNC_BOOTSTRAP_CHECKIN | MACH_MSG_STRICT_REPLY | MACH_RCV_GUARDED_DESC | \
		MACH_RCV_MSG | MACH_RCV_TIMEOUT | MACH_RCV_LARGE | MACH_RCV_LARGE_IDENTITY | MACH_RCV_VOUCHER | \
		MACH_RCV_TRAILER_MASK | MACH_RCV_SYNC_WAIT | MACH_RCV_SYNC_PEEK)

// the option bits a shortcut covers (after the server's own MACH_MSG_OPTION_USER mask)
#define SQ_SEND_OPTIONS (MACH_SEND_MSG | MACH_SEND_TIMEOUT | MACH_SEND_NOIMPORTANCE)
#define SQ_RCV_OPTIONS  (MACH_RCV_MSG | MACH_RCV_TIMEOUT | MACH_RCV_LARGE | MACH_RCV_LARGE_IDENTITY | \
		MACH_RCV_VOUCHER | MACH_RCV_GUARDED_DESC | MACH_RCV_TRAILER_MASK)

enum
{
	SQ_STATE_NONE,      // not attached (yet)
	SQ_STATE_ATTACHING, // a thread is attaching
	SQ_STATE_READY,     // `sq_view` is usable
	SQ_STATE_OFF,       // kill switch, or attaching failed
};

struct sq_timespec
{
	long tv_sec;
	long tv_nsec;
};

struct sq_iovec
{
	void* base;
	unsigned long len;
};

// ---- kill switch and region ------------------------------------------------------

// DARLING_MACH_SERVER=1 in the environment of a program sends every Mach message to darlingserver, as
// before shared queues existed (for comparisons and debugging). Read once, at libsystem_kernel's
// initialization; the same parser as DARLING_PSYNCH_SERVER's.
void mach_sq_init(const char* envp[])
{
	static const char setting[] = "DARLING_MACH_SERVER=1";

	for (unsigned long i = 0; envp != NULL && envp[i] != NULL; i++)
	{
		unsigned long k = 0;
		while (setting[k] != '\0' && envp[i][k] == setting[k])
			k++;
		if (setting[k] == '\0' && envp[i][k] == '\0')
			sq_state = SQ_STATE_OFF;
	}
}

static inline bool sq_ready(void)
{
	return __atomic_load_n(&sq_state, __ATOMIC_ACQUIRE) == SQ_STATE_READY &&
		(__atomic_load_n(&sq_view.s->hdr.flags, __ATOMIC_ACQUIRE) & DSQ_FLAG_POISONED) == 0;
}

static void* sq_map(int fd, unsigned long size, int prot)
{
	long result;

	result = linux_syscall(LINUX_NR_mmap, 0, size, prot, SQ_MAP_SHARED, fd, 0);
	if (result < 0 && result > -4096)
		return NULL;

	// a forked child must not see (or keep) the parent's queues
	linux_syscall(LINUX_NR_madvise, result, size, SQ_MADV_DONTFORK, 0, 0, 0);
	return (void*) result;
}

static void sq_attach(void)
{
	int s_fd = -1, q_fd = -1;
	void* s_map = NULL;
	void* q_map = NULL;
	int code;

	code = dserver_rpc_mach_sq_attach(&s_fd, &q_fd);
	if (code == 0)
	{
		s_map = sq_map(s_fd, DSQ_S_SIZE, SQ_PROT_READ);
		q_map = sq_map(q_fd, DSQ_Q_SIZE, SQ_PROT_READ | SQ_PROT_WRITE);
	}
	if (s_fd >= 0)
		linux_syscall(LINUX_NR_close, s_fd, 0, 0, 0, 0, 0);
	if (q_fd >= 0)
		linux_syscall(LINUX_NR_close, q_fd, 0, 0, 0, 0, 0);

	if (s_map == NULL || q_map == NULL)
	{
		// the server may already put ports in the mode; with the state off, they are only used through it
		__atomic_store_n(&sq_state, SQ_STATE_OFF, __ATOMIC_RELEASE);
		return;
	}

	const dsq_s_header_t* hdr = &((const dsq_s_region_t*) s_map)->hdr;
	if (hdr->magic != DSQ_MAGIC || hdr->version != DSQ_VERSION || hdr->s_size != DSQ_S_SIZE ||
			hdr->q_size != DSQ_Q_SIZE)
	{
		__atomic_store_n(&sq_state, SQ_STATE_OFF, __ATOMIC_RELEASE);
		return;
	}

	sq_pid = (int) linux_syscall(LINUX_NR_getpid, 0, 0, 0, 0, 0, 0);
	sq_view.s = s_map;
	sq_view.q = q_map;
	__atomic_store_n(&sq_state, SQ_STATE_READY, __ATOMIC_RELEASE);
}

void mach_sq_prepare(void)
{
	int expected = SQ_STATE_NONE;

	// before libpthread has registered there is no TSD (needed for signal deferral)
	if (!bsdthread_registered())
		return;

	if (__atomic_load_n(&sq_state, __ATOMIC_ACQUIRE) != SQ_STATE_NONE)
		return;
	if (!__atomic_compare_exchange_n(&sq_state, &expected, SQ_STATE_ATTACHING, false, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE))
		return;

	sq_attach();
}

void mach_sq_postfork_child(void)
{
	// the mappings were not inherited (MADV_DONTFORK), and the child's ports are a new space in the server
	sq_view.s = NULL;
	sq_view.q = NULL;
	sq_pid = 0;
	// a child of a program that has the kill switch set (or could not attach) keeps it
	if (__atomic_load_n(&sq_state, __ATOMIC_RELAXED) != SQ_STATE_OFF)
		__atomic_store_n(&sq_state, SQ_STATE_NONE, __ATOMIC_RELEASE);
}

// ---- signals -----------------------------------------------------------------------

// Between making a message visible (or taking one) and waking the thread that waits for that, this
// thread must not stop in a signal handler that blocks: Darling's thread suspension and the delivery of
// a signal as a Mach exception both do. Such signals are kept and raised again after the wake.

#define SQ_DEFER_MAX 4

struct sq_defer
{
	int count;
	int signum[SQ_DEFER_MAX];
	unsigned char info[SQ_DEFER_MAX][128];
};

static inline void sq_defer_begin(struct sq_defer* defer)
{
	defer->count = 0;
	sq_tsd_set(defer);
	__atomic_signal_fence(__ATOMIC_SEQ_CST);
}

static void sq_defer_end(struct sq_defer* defer)
{
	__atomic_signal_fence(__ATOMIC_SEQ_CST);
	sq_tsd_set(NULL);
	__atomic_signal_fence(__ATOMIC_SEQ_CST);

	if (defer->count == 0)
		return;

	int tid = (int) linux_syscall(LINUX_NR_gettid, 0, 0, 0, 0, 0, 0);
	for (int i = 0; i < defer->count; i++)
		linux_syscall(LINUX_NR_rt_tgsigqueueinfo, sq_pid, tid, defer->signum[i], (long) defer->info[i], 0, 0);
}

bool mach_sq_defer_signal(int linux_signum, const struct linux_siginfo* info)
{
	if (!bsdthread_registered())
		return false;

	struct sq_defer* defer = sq_tsd_get();
	if (defer == NULL || defer->count >= SQ_DEFER_MAX || info == NULL)
		return false;

	defer->signum[defer->count] = linux_signum;
	__builtin_memcpy(defer->info[defer->count], info, sizeof(defer->info[0]));
	defer->count++;
	return true;
}

// ---- helpers -----------------------------------------------------------------------

// the fault-checked copies: a bad user buffer gives an error, as it does in the server
static bool sq_copyin(void* dst, const void* src, unsigned long size)
{
	struct sq_iovec local = { dst, size };
	struct sq_iovec remote = { (void*) src, size };
	long ret = linux_syscall(LINUX_NR_process_vm_readv, sq_pid, (long) &local, 1, (long) &remote, 1, 0);
	return ret == (long) size;
}

static bool sq_copyout(void* dst, const void* src, unsigned long size)
{
	struct sq_iovec local = { (void*) src, size };
	struct sq_iovec remote = { dst, size };
	long ret = linux_syscall(LINUX_NR_process_vm_writev, sq_pid, (long) &local, 1, (long) &remote, 1, 0);
	return ret == (long) size;
}

static void sq_futex_wake(uint64_t* word, int count)
{
	// the low half of the queue word; shared with the server, so not a private futex
	linux_syscall(LINUX_NR_futex, (long) word, SQ_FUTEX_WAKE, count, 0, 0, 0);
}

static void sq_now(struct sq_timespec* ts)
{
	if (__darling_vdso_clock_gettime(SQ_CLOCK_MONOTONIC, ts) != 0)
		linux_syscall(LINUX_NR_clock_gettime, SQ_CLOCK_MONOTONIC, (long) ts, 0, 0, 0, 0);
}

static uint64_t sq_now_ns(void)
{
	struct sq_timespec now;

	sq_now(&now);
	return (uint64_t) now.tv_sec * 1000000000ull + (uint64_t) now.tv_nsec;
}

// `timeout` ms from now; no timeout is a deadline that never comes
static void sq_deadline(bool timed, mach_msg_timeout_t timeout, struct sq_timespec* deadline)
{
	if (!timed)
	{
		deadline->tv_sec = (long) (~0ul >> 2);
		deadline->tv_nsec = 0;
		return;
	}
	sq_now(deadline);
	deadline->tv_sec += timeout / 1000;
	deadline->tv_nsec += (long) (timeout % 1000) * 1000000;
	if (deadline->tv_nsec >= 1000000000)
	{
		deadline->tv_sec++;
		deadline->tv_nsec -= 1000000000;
	}
}

// the ms left until `deadline` (rounded up), for a call that goes to the server after a local wait
static mach_msg_timeout_t sq_remaining(const struct sq_timespec* deadline)
{
	struct sq_timespec now;
	long long ns;

	sq_now(&now);
	ns = (long long) (deadline->tv_sec - now.tv_sec) * 1000000000ll + (deadline->tv_nsec - now.tv_nsec);
	if (ns <= 0)
		return 0;
	ns = (ns + 999999) / 1000000;
	return (ns > 0xffffffffll) ? 0xffffffffu : (mach_msg_timeout_t) ns;
}

// waits until the low half of `word` is no longer `expected`. the absolute timeout also makes a signal
// handler end the wait with EINTR, even one installed with SA_RESTART
static long sq_futex_wait(uint64_t* word, uint32_t expected, const struct sq_timespec* deadline)
{
	return linux_syscall(LINUX_NR_futex, (long) word, SQ_FUTEX_WAIT_BITSET, expected, (long) deadline, 0,
		SQ_FUTEX_BITSET_MATCH_ANY);
}

// the same for a receive on ports with timers, the first of which expires at `at` (0: none does): the wait ends then,
// too, which is not the end of the receive (0)
static long sq_timer_wait(uint32_t* word, uint32_t expected, const struct sq_timespec* deadline, uint64_t at)
{
	struct sq_timespec first = { (long) (at / 1000000000), (long) (at % 1000000000) };
	long ret;

	if (at == 0 || first.tv_sec > deadline->tv_sec ||
			(first.tv_sec == deadline->tv_sec && first.tv_nsec >= deadline->tv_nsec))
		return sq_futex_wait((uint64_t*) word, expected, deadline);
	ret = sq_futex_wait((uint64_t*) word, expected, &first);
	return (ret == -LINUX_ETIMEDOUT) ? 0 : ret;
}

// A change of the region that takes the server less than a microsecond takes as long as the server is off its CPU if it
// loses that in the middle. A thread that needs the change to be over sleeps meanwhile, and does not go to the server
// instead: that would not be faster, and a receive that then has to wait there, or a timer that is armed there, takes
// its port out of the mode for good.
static void sq_nap(void)
{
	static const struct sq_timespec nap = { 0, 100000 };

	linux_syscall(LINUX_NR_nanosleep, (long) &nap, 0, 0, 0, 0, 0);
}

// the name table's entry of `name`; false: it has no port or set in the mode
static bool sq_lookup(mach_port_name_t name, dsq_name_entry_t* entry)
{
	for (unsigned int i = 0; i < SQ_NAPS; i++)
	{
		int r = dsq_name_lookup(&sq_view, name, entry);

		if (r != DSQ_CONTENDED)
			return r == DSQ_OK;
		sq_nap();
	}
	return false;
}

// the tokens of a message (see dsq_tokens_lookup())
static void sq_tokens(uint32_t gen, uint32_t sec_token[2], uint32_t audit_token[8])
{
	for (unsigned int i = 0; i < SQ_NAPS && !dsq_tokens_lookup(&sq_view, gen, sec_token, audit_token); i++)
		sq_nap();
}

// a receive-only call through the server, the same as the generic trap does it
static mach_msg_return_t sq_server_receive(void* rcv_addr, mach_msg_option_t option, mach_msg_size_t rcv_size,
		mach_port_name_t rcv_name, mach_msg_timeout_t timeout, bool may_wait_locally)
{
	int code;

	for (;;)
	{
		if (may_wait_locally)
			code = dserver_rpc_mach_msg_sq_receive(rcv_addr, option & ~MACH_SEND_MSG, rcv_size, rcv_name, timeout);
		else
			code = dserver_rpc_mach_msg_overwrite(rcv_addr, option & ~MACH_SEND_MSG, 0, rcv_size, rcv_name,
				timeout, MACH_PORT_NULL, NULL);

		if (code == -DSERVER_RPC_RESTART)
			continue;
		if (code == -LINUX_EINTR)
		{
			if (option & MACH_RCV_INTERRUPT)
				return MACH_RCV_INTERRUPTED;
			continue;
		}
		if (code < 0)
		{
			__simple_printf("mach_msg_overwrite failed (internally): %d\n", code);
			__simple_abort();
		}
		return code;
	}
}

// receivers waiting on set slot `set` (or a timer's slot): its word has changed
static void sq_wake_set(uint32_t set, int count)
{
	if (__atomic_load_n(&sq_view.q->slots[set].rcv_waiters, __ATOMIC_SEQ_CST) != 0)
		sq_futex_wake((uint64_t*) &sq_view.q->slots[set].setword, count);
}

// receivers of the sets the port of `slot` is in; `set` is what dsq_publish() or dsq_timer_changed() said about them
static void sq_wake_sets(uint32_t slot, uint32_t set, int count)
{
	if (set < DSQ_SLOTS)
		sq_wake_set(set, count);
	else if (set == DSQ_MANY)
	{
		for (uint32_t w = 0; w < DSQ_SET_WORDS; w++)
		{
			uint32_t bits = __atomic_load_n(&sq_view.s->members[slot][w], __ATOMIC_SEQ_CST);
			for (; bits != 0; bits &= bits - 1)
				sq_wake_set(w * 32 + (uint32_t) __builtin_ctz(bits), count);
		}
	}
}

// ---- send ---------------------------------------------------------------------------

enum
{
	SQ_SEND_DONE,   // sent here
	SQ_SEND_SERVER, // not a shortcut: the send goes to the server as it is
	SQ_SEND_FULL,   // the queue was full until the deadline (or a signal): the server finishes the send
};

static int sq_send(const mach_msg_header_t* msg, mach_msg_option_t option, mach_msg_size_t send_size,
		mach_msg_timeout_t timeout, bool* interrupted)
{
	uint8_t buffer[DSQ_MSG_MAX];
	mach_msg_header_t header;
	dsq_name_entry_t entry;
	mach_msg_type_name_t remote;
	bool make_send;
	uint32_t index;
	int result;

	if ((option & MACH_SEND_MSG) == 0 || (option & ~(SQ_SEND_OPTIONS | SQ_RCV_OPTIONS)) != 0)
		return SQ_SEND_SERVER;
	if (send_size < DSQ_MSG_MIN || send_size > DSQ_MSG_MAX || (send_size & 3) != 0)
		return SQ_SEND_SERVER;

	// one copy: what is checked is what is queued
	if (!sq_copyin(buffer, msg, send_size))
		return SQ_SEND_SERVER;
	__builtin_memcpy(&header, buffer, sizeof(header));

	// a simple message with only a destination: no descriptors, no reply port, no voucher
	if ((header.msgh_bits & ~MACH_MSGH_BITS_USER) != 0 ||
			(header.msgh_bits & (MACH_MSGH_BITS_COMPLEX | MACH_MSGH_BITS_LOCAL_MASK)) != 0 ||
			header.msgh_local_port != MACH_PORT_NULL ||
			(MACH_MSGH_BITS_VOUCHER(header.msgh_bits) != 0 && header.msgh_voucher_port != MACH_PORT_NULL))
		return SQ_SEND_SERVER;

	remote = MACH_MSGH_BITS_REMOTE(header.msgh_bits);
	if (remote != MACH_MSG_TYPE_COPY_SEND && remote != MACH_MSG_TYPE_MAKE_SEND)
		return SQ_SEND_SERVER;
	make_send = remote == MACH_MSG_TYPE_MAKE_SEND;

	if (!sq_lookup(header.msgh_remote_port, &entry))
		return SQ_SEND_SERVER;
	if ((entry.rights & (make_send ? DSQ_RIGHT_RECEIVE : DSQ_RIGHT_SEND)) == 0)
		return SQ_SEND_SERVER;
	// a port set has no queue, and a mk_timer port is not a destination for the task's messages
	if ((entry.rights & (DSQ_RIGHT_SET | DSQ_RIGHT_NOSEND)) != 0)
		return SQ_SEND_SERVER;

	index = dsq_task_node_alloc(&sq_view);
	if (index == DSQ_NONE)
		return SQ_SEND_SERVER;

	// the message as the server sees it: only the destination disposition, and the size that was sent
	dsq_node_t* node = dsq_node(&sq_view, index);
	header.msgh_bits = MACH_MSGH_BITS(remote, 0);
	header.msgh_size = send_size;
	header.msgh_voucher_port = MACH_PORT_NULL;
	__builtin_memcpy(buffer, &header, sizeof(header));
	__builtin_memcpy(node->msg, buffer, send_size);
	node->flags = DSQ_NODE_INLINE | (make_send ? DSQ_NODE_MADE_SEND : 0);
	node->size = (uint16_t) send_size;
	node->aux = dsq_tokens_current(&sq_view);

	dsq_q_slot_t* qslot = &sq_view.q->slots[entry.slot];
	const dsq_s_slot_t* sslot = &sq_view.s->slots[entry.slot];
	struct sq_timespec deadline;
	bool have_deadline = false;

	for (;;)
	{
		struct sq_defer defer;
		uint32_t qlimit = __atomic_load_n(&sslot->qlimit, __ATOMIC_ACQUIRE);

		sq_defer_begin(&defer);
		uint32_t set;
		result = dsq_publish(&sq_view, entry.slot, index, entry.epoch, qlimit, SQ_ATTEMPTS, NULL, &set);
		if (result == DSQ_OK)
		{
			if (__atomic_load_n(&qslot->rcv_waiters, __ATOMIC_ACQUIRE) != 0)
				sq_futex_wake(&qslot->head, 1);
			// a port in a set: the set's receivers wait on the set's word
			sq_wake_sets(entry.slot, set, 1);
			sq_defer_end(&defer);
			return SQ_SEND_DONE;
		}
		sq_defer_end(&defer);

		if (result != DSQ_FULL)
			break;

		// a full queue: wait for room, then the server finishes the send (3.1 of the design: a send that
		// fails returns its rights to the sender, which only the server does)
		if ((option & MACH_SEND_TIMEOUT) && timeout == 0)
			break;
		if (!have_deadline)
		{
			sq_deadline((option & MACH_SEND_TIMEOUT) != 0, timeout, &deadline);
			have_deadline = true;
		}

		__atomic_add_fetch(&qslot->snd_waiters, 1, __ATOMIC_ACQ_REL);
		uint64_t d = dsq_load(&qslot->deq);
		uint64_t h = dsq_load(&qslot->head);
		long ret = 0;
		// the wait is only for the queue of this send's port: a head with another epoch is looked at from the top
		if (!DSQ_IS_CLOSED(h) && DSQ_H_EPOCH(h) == entry.epoch &&
				DSQ_LEN(h, d) >= __atomic_load_n(&sslot->qlimit, __ATOMIC_ACQUIRE))
			ret = sq_futex_wait(&qslot->deq, (uint32_t) d, &deadline);
		__atomic_sub_fetch(&qslot->snd_waiters, 1, __ATOMIC_ACQ_REL);

		if (ret == -LINUX_ETIMEDOUT)
		{
			dsq_task_node_free(&sq_view, index);
			return SQ_SEND_FULL;
		}
		if (ret == -LINUX_EINTR)
		{
			*interrupted = true;
			dsq_task_node_free(&sq_view, index);
			return SQ_SEND_FULL;
		}
		// room (or a close, or a qlimit change): try again
	}

	dsq_task_node_free(&sq_view, index);
	return SQ_SEND_SERVER;
}

// ---- timers ---------------------------------------------------------------------------

// CF's run loops arm the timer of their set (a mk_timer port) again and again, mostly for later than it ever
// expires, and wait for it together with their other ports. Its deadline is in the region (see mach-sq.h), so that
// costs no call.

// Puts the message of the timer's expiry into the queue of the port in `slot`. It has one at most: if one is there,
// nothing is missing. False: the server has to do it.
static bool sq_timer_expire(uint32_t slot, uint32_t epoch)
{
	uint32_t index = dsq_task_node_alloc(&sq_view);
	uint32_t set;
	int result;

	if (index == DSQ_NONE)
		return false;

	// (the header is the receive's; the message's own words are 0)
	dsq_node_t* node = dsq_node(&sq_view, index);
	__builtin_memset(node->msg, 0, DSQ_TIMER_MSG_SIZE);
	node->flags = DSQ_NODE_INLINE;
	node->size = DSQ_TIMER_MSG_SIZE;
	node->aux = 0;

	result = dsq_publish(&sq_view, slot, index, epoch, 1, SQ_ATTEMPTS, NULL, &set);
	if (result != DSQ_OK)
	{
		dsq_task_node_free(&sq_view, index);
		return result == DSQ_FULL;
	}
	// the port's own receivers wait on its `setword`
	__atomic_add_fetch(&sq_view.q->slots[slot].setword, 1, __ATOMIC_SEQ_CST);
	sq_wake_set(slot, 1);
	sq_wake_sets(slot, set, 1);
	return true;
}

// The timer in `slot` has expired: its deadline `at` has passed.
static void sq_timer_fire(uint32_t slot, uint64_t at)
{
	// (all of the port whose deadline this is, if that is still there to be taken)
	const dsq_s_slot_t* sslot = &sq_view.s->slots[slot];
	uint32_t gen = __atomic_load_n(&sslot->gen, __ATOMIC_ACQUIRE);
	mach_port_name_t name = __atomic_load_n(&sslot->name, __ATOMIC_ACQUIRE);
	uint32_t epoch = DSQ_H_EPOCH(dsq_load(&sq_view.q->slots[slot].head));
	struct sq_defer defer;
	bool lost;

	// between the two steps nothing shows the expiry
	sq_defer_begin(&defer);
	lost = dsq_timer_swap(&sq_view, slot, at, DSQ_TIMER_IDLE(gen)) && !sq_timer_expire(slot, epoch);
	sq_defer_end(&defer);

	// the port has just left the mode, without the deadline: the server queues the message. (0 stands for that alone:
	// another thread may have armed the timer again since)
	if (lost)
		(void) dserver_rpc_mk_timer_arm(name, 0);
}

// Arms the timer `name` for `deadline`, or cancels it (0); `*was` is the deadline it had until then, or 0. False: the
// server does it.
static bool sq_timer_set(mach_port_name_t name, uint64_t deadline, uint64_t* was)
{
	dsq_name_entry_t entry;

	for (unsigned int round = 0; round < SQ_ATTEMPTS; round++)
	{
		struct sq_defer defer;
		bool done, queued = true;

		if (!sq_ready() || !sq_lookup(name, &entry) || (entry.rights & DSQ_RIGHT_NOSEND) == 0)
			return false;

		uint32_t gen = __atomic_load_n(&sq_view.s->slots[entry.slot].gen, __ATOMIC_ACQUIRE);
		uint64_t from = dsq_timer_get(&sq_view, entry.slot);

		if (from == DSQ_TIMER_OFF)
			return false;
		// the slot is still the port's, so both were read for it
		if (!dsq_is_at(&sq_view, entry.slot, entry.epoch))
		{
			// the server is in the middle of something with it
			if (round > 3)
				sq_nap();
			continue;
		}

		uint64_t now = sq_now_ns();
		// one that is late already expires at once
		bool late = deadline != 0 && deadline <= now;
		uint64_t to = (deadline == 0 || late) ? DSQ_TIMER_IDLE(gen) :
			(deadline >= DSQ_TIMER_FAR) ? DSQ_TIMER_NEVER(gen) : deadline;

		if (DSQ_TIMER_ARMED(from) && from <= now)
		{
			// it has expired, and no one has looked since
			sq_timer_fire(entry.slot, from);
			continue;
		}

		sq_defer_begin(&defer);
		done = dsq_timer_swap(&sq_view, entry.slot, from, to);
		if (done && late)
			queued = sq_timer_expire(entry.slot, entry.epoch);
		else if (done && DSQ_TIMER_ARMED(to) && (!DSQ_TIMER_ARMED(from) || to < from))
		{
			// who waits for the port does so until `from` at most
			uint32_t set = dsq_timer_changed(&sq_view, entry.slot);
			sq_wake_set(entry.slot, INT32_MAX);
			sq_wake_sets(entry.slot, set, INT32_MAX);
		}
		sq_defer_end(&defer);

		if (done)
		{
			*was = DSQ_TIMER_ARMED(from) ? from : 0;
			return queued;
		}
	}
	return false;
}

// in place of the calls in Darling's mk_timer_arm_impl(), mk_timer_arm_leeway_impl() and mk_timer_cancel_impl()
int mach_sq_timer_arm(mach_port_name_t name, uint64_t expire_time)
{
	uint64_t was;

	if (sq_timer_set(name, expire_time != 0 ? expire_time : 1, &was))
		return 0; // KERN_SUCCESS
	// (0 stands for something else: see sq_timer_fire())
	return dserver_rpc_mk_timer_arm(name, expire_time != 0 ? expire_time : 1);
}

int mach_sq_timer_cancel(mach_port_name_t name, uint64_t* result_time)
{
	uint64_t was;

	if (!sq_timer_set(name, 0, &was))
		return dserver_rpc_mk_timer_cancel(name, result_time);
	if (result_time != NULL && !sq_copyout(result_time, &was, sizeof(was)))
		return 5; // KERN_FAILURE
	return 0;
}

// ---- receive --------------------------------------------------------------------------

// A publish wakes one waiting receiver. One that returns without taking the message (MACH_RCV_TOO_LARGE with
// MACH_RCV_LARGE leaves it queued) passes the wake on, so that another waiting receiver gets it, as XNU's
// ipc_mqueue_post() goes on to the next receiver after giving one the too-large indication.
static void sq_pass_wake(uint32_t* waiters, uint64_t* word)
{
	if (__atomic_load_n(waiters, __ATOMIC_ACQUIRE) != 0)
		sq_futex_wake(word, 1);
}

// The slot a receive uses is not the one its name table entry described any more: a right of the name
// changed (the receive goes on with the entry as it is now), or the slot was closed and given to another
// port (the receive is for the port that was). Only the first is for the receive to continue. `stale` counts the turns.
static bool sq_receive_refresh(mach_port_name_t rcv_name, dsq_name_entry_t* entry, uint32_t gen, unsigned int* stale)
{
	dsq_name_entry_t now;

	if (!sq_lookup(rcv_name, &now) || (now.rights & DSQ_RIGHT_RECEIVE) == 0 || now.slot != entry->slot)
		return false;
	if (__atomic_load_n(&sq_view.s->slots[now.slot].gen, __ATOMIC_ACQUIRE) != gen)
		return false;
	// the server has changed the table, but not the slot yet
	if (++*stale > 100)
		sq_nap();
	*entry = now;
	return *stale < SQ_NAPS;
}

static bool sq_set_receive(dsq_name_entry_t entry, void* rcv_addr, mach_msg_option_t option, mach_msg_size_t rcv_size,
		mach_port_name_t rcv_name, mach_msg_timeout_t timeout, mach_msg_return_t* result);

static bool sq_receive(void* rcv_addr, mach_msg_option_t option, mach_msg_size_t rcv_size,
		mach_port_name_t rcv_name, mach_msg_timeout_t timeout, mach_msg_return_t* result)
{
	dsq_name_entry_t entry;
	struct sq_timespec deadline;
	bool have_deadline = false;
	uint32_t trailer_size = dsq_trailer_size(option);

	if ((option & ~(SQ_RCV_OPTIONS | MACH_SEND_MSG | SQ_SEND_OPTIONS)) != 0 || rcv_addr == NULL)
		return false;
	if (!sq_lookup(rcv_name, &entry) || (entry.rights & DSQ_RIGHT_RECEIVE) == 0)
		return false;
	if (entry.rights & DSQ_RIGHT_SET)
		return sq_set_receive(entry, rcv_addr, option, rcv_size, rcv_name, timeout, result);

	dsq_q_slot_t* qslot = &sq_view.q->slots[entry.slot];
	const dsq_s_slot_t* sslot = &sq_view.s->slots[entry.slot];
	// the port this call is for; the slot's number goes to another port whenever this one leaves the mode
	const uint32_t gen = __atomic_load_n(&sslot->gen, __ATOMIC_ACQUIRE);
	const bool timer = (entry.rights & DSQ_RIGHT_NOSEND) != 0;
	// the word this port's receivers wait on
	uint64_t* const wait_word = timer ? (uint64_t*) &qslot->setword : &qslot->head;
	unsigned int stale = 0;

	for (unsigned int round = 0;; round++)
	{
		uint64_t d;
		uint32_t index;
		uint32_t word = 0;
		uint64_t at = 0;
		int r;

		if (round > 1000000)
			return false;
		if (timer)
		{
			// the word first: a deadline that comes forward after this, or an expiry, changes it
			word = __atomic_load_n(&qslot->setword, __ATOMIC_SEQ_CST);
			at = dsq_timer_get(&sq_view, entry.slot);
			if (!DSQ_TIMER_ARMED(at))
				at = 0;
			else if (at <= sq_now_ns())
			{
				sq_timer_fire(entry.slot, at);
				continue;
			}
		}
		r = dsq_head(&sq_view, entry.slot, entry.epoch, &d, &index);
		if (r == DSQ_RETRY)
			continue;
		if (r == DSQ_STALE)
		{
			if (sq_receive_refresh(rcv_name, &entry, gen, &stale))
				continue;
			// the port is gone from the slot (or the epoch change is not finished): what the server says
			// about the name now is the answer
			*result = sq_server_receive(rcv_addr, option, rcv_size, rcv_name,
				(option & MACH_RCV_TIMEOUT) && have_deadline ? sq_remaining(&deadline) : timeout, false);
			return true;
		}
		if (r == DSQ_CLOSED_Q || r == DSQ_CORRUPT || !sq_ready())
			return false;

		if (r == DSQ_EMPTY)
		{
			long ret = 0;
			uint64_t h;

			if ((option & MACH_RCV_TIMEOUT) && timeout == 0)
			{
				*result = MACH_RCV_TIMED_OUT;
				return true;
			}
			if (!have_deadline)
			{
				sq_deadline((option & MACH_RCV_TIMEOUT) != 0, timeout, &deadline);
				have_deadline = true;
			}

			__atomic_add_fetch(&qslot->rcv_waiters, 1, __ATOMIC_ACQ_REL);
			// deq before head, as everywhere: an open head means `d` is the queue's
			d = dsq_load(&qslot->deq);
			h = dsq_load(&qslot->head);
			// the wait is only for the queue of this call's port: a head with another epoch is looked at
			// from the top
			if (!DSQ_IS_CLOSED(h) && DSQ_H_EPOCH(h) == entry.epoch && DSQ_LEN(h, d) == 0)
				ret = sq_timer_wait((uint32_t*) wait_word, timer ? word : (uint32_t) h, &deadline, at);
			__atomic_sub_fetch(&qslot->rcv_waiters, 1, __ATOMIC_ACQ_REL);

			h = dsq_load(&qslot->head);
			if (DSQ_IS_CLOSED(h))
			{
				uint32_t reason = __atomic_load_n(&sslot->close_reason, __ATOMIC_ACQUIRE);
				// what XNU's blocked receivers get when the receive right moves or is destroyed, if the close
				// was this call's port's: the slot may have been given to another port since, and closed again
				// with that port's reason (the server changes gen before it writes a new port's reason)
				if ((reason == DSQ_CLOSE_MOVED || reason == DSQ_CLOSE_DESTROYED) &&
						__atomic_load_n(&sslot->gen, __ATOMIC_ACQUIRE) == gen)
				{
					*result = MACH_RCV_PORT_CHANGED;
					return true;
				}
				*result = sq_server_receive(rcv_addr, option, rcv_size, rcv_name,
					(option & MACH_RCV_TIMEOUT) ? sq_remaining(&deadline) : timeout, false);
				return true;
			}
			if (ret == -LINUX_ETIMEDOUT && DSQ_LEN(h, dsq_load(&qslot->deq)) == 0)
			{
				*result = MACH_RCV_TIMED_OUT;
				return true;
			}
			if (ret == -LINUX_EINTR && (option & MACH_RCV_INTERRUPT))
			{
				*result = MACH_RCV_INTERRUPTED;
				return true;
			}
			continue;
		}

		dsq_node_t* node = dsq_node(&sq_view, index);
		uint32_t flags = __atomic_load_n(&node->flags, __ATOMIC_RELAXED);
		uint32_t size = __atomic_load_n(&node->size, __ATOMIC_RELAXED);
		bool inline_node = index < DSQ_TNODES && (flags & DSQ_NODE_INLINE) != 0 &&
			size >= DSQ_MSG_MIN && size <= DSQ_MSG_MAX;

		// the fields are valid only if the node was still the head after they were read
		if (dsq_load(&qslot->deq) != d)
			continue;

		if (inline_node && size + trailer_size > rcv_size)
		{
			if ((option & MACH_RCV_LARGE) == 0)
				inline_node = false; // the server destroys it, as XNU does
			else
			{
				// left queued; the caller learns the size it needs (as mach_msg_receive_results())
				mach_msg_return_t mr = MACH_RCV_TOO_LARGE;
				if (rcv_size >= 16)
				{
					if ((option & MACH_RCV_LARGE_IDENTITY) &&
							!sq_copyout((char*) rcv_addr + 12, &rcv_name, sizeof(rcv_name)))
						mr = MACH_RCV_INVALID_DATA;
					if (!sq_copyout((char*) rcv_addr + 4, &size, sizeof(size)))
						mr = MACH_RCV_INVALID_DATA;
				}
				sq_pass_wake(&qslot->rcv_waiters, wait_word);
				*result = mr;
				return true;
			}
		}

		if (!inline_node)
		{
			// a message the server delivered, or one only the server handles: received through it, in order.
			// it answers DSQ_RCV_WAIT_LOCALLY if the queue is empty by then
			mach_msg_return_t mr = sq_server_receive(rcv_addr, option, rcv_size, rcv_name,
				(option & MACH_RCV_TIMEOUT) && have_deadline ? sq_remaining(&deadline) : timeout, true);
			if (mr == DSQ_RCV_WAIT_LOCALLY)
				continue;
			// the server leaves a message too large for a MACH_RCV_LARGE receive queued, too
			if (mr == MACH_RCV_TOO_LARGE && (option & MACH_RCV_LARGE))
				sq_pass_wake(&qslot->rcv_waiters, wait_word);
			*result = mr;
			return true;
		}

		struct sq_defer defer;
		uint32_t seqno;
		sq_defer_begin(&defer);
		// a MAKE_SEND message is counted in the same CAS that takes it (the port's make-send count)
		if (!dsq_take(&sq_view, entry.slot, d, (flags & DSQ_NODE_MADE_SEND) != 0, &seqno))
		{
			sq_defer_end(&defer);
			continue;
		}
		if (__atomic_load_n(&qslot->snd_waiters, __ATOMIC_ACQUIRE) != 0)
			sq_futex_wake(&qslot->deq, 1);
		sq_defer_end(&defer);

		// the node is ours now
		uint8_t out[DSQ_MSG_MAX + DSQ_TRAILER_MAX];
		uint32_t sec_token[2], audit_token[8];
		uint64_t context = __atomic_load_n(&sslot->context, __ATOMIC_ACQUIRE);
		uint32_t length;

		sq_tokens(node->aux, sec_token, audit_token);
		node->size = (uint16_t) size;
		length = dsq_build_received(node, rcv_name, option, seqno, context, sec_token, audit_token, out);
		dsq_task_node_free(&sq_view, index);

		// a bad buffer loses the message, as in XNU
		*result = sq_copyout(rcv_addr, out, length) ? MACH_MSG_SUCCESS : MACH_RCV_INVALID_DATA;
		return true;
	}
}


// A receive on a port set: the head of the member that has been ready longest (dsq_set_select()). The message is the
// member's, with the member's name, seqno and context. One of a member that is not in the mode is received through the
// server, like a message the server delivered.
static bool sq_set_receive(dsq_name_entry_t entry, void* rcv_addr, mach_msg_option_t option, mach_msg_size_t rcv_size,
		mach_port_name_t rcv_name, mach_msg_timeout_t timeout, mach_msg_return_t* result)
{
	struct sq_timespec deadline;
	bool have_deadline = false;
	bool expired = false;
	uint32_t trailer_size = dsq_trailer_size(option);

	dsq_q_slot_t* qslot = &sq_view.q->slots[entry.slot];
	const dsq_s_slot_t* sslot = &sq_view.s->slots[entry.slot];
	const uint32_t gen = __atomic_load_n(&sslot->gen, __ATOMIC_ACQUIRE);
	unsigned int stale = 0, looks = 0;

	for (unsigned int round = 0;; round++)
	{
		dsq_set_pick_t pick;
		int r;
		// before looking: a publish after this changes what the wait below compares with
		uint32_t word = __atomic_load_n(&qslot->setword, __ATOMIC_SEQ_CST);

		if (round > 1000000)
			return false;

		// from here to the take, the server's removal of a member sees this receive (dsq_set_member_remove())
		dsq_set_enter(&sq_view, entry.slot);
		r = dsq_set_select(&sq_view, entry.slot, entry.epoch, &pick);

		if (pick.timer_at != 0 && pick.timer_at <= sq_now_ns())
		{
			// a member's timer has expired: its message is queued now, behind those the set has already
			dsq_set_exit(&sq_view, entry.slot);
			sq_timer_fire(pick.timer, pick.timer_at);
			continue;
		}
		if (r == DSQ_RETRY)
		{
			dsq_set_exit(&sq_view, entry.slot);
			continue;
		}
		if (r == DSQ_STALE)
		{
			dsq_set_exit(&sq_view, entry.slot);
			if (sq_receive_refresh(rcv_name, &entry, gen, &stale))
				continue;
			*result = sq_server_receive(rcv_addr, option, rcv_size, rcv_name,
				(option & MACH_RCV_TIMEOUT) && have_deadline ? sq_remaining(&deadline) : timeout, false);
			return true;
		}
		if (r == DSQ_CLOSED_Q)
		{
			dsq_set_exit(&sq_view, entry.slot);
			uint32_t reason = __atomic_load_n(&sslot->close_reason, __ATOMIC_ACQUIRE);
			// what XNU's blocked receivers get when the set is destroyed, if the close was this call's set's:
			// the slot may have been given to another set or port since, and closed again with its reason
			// (the server changes gen before it writes a new reason)
			if ((reason == DSQ_CLOSE_MOVED || reason == DSQ_CLOSE_DESTROYED) &&
					__atomic_load_n(&sslot->gen, __ATOMIC_ACQUIRE) == gen)
			{
				*result = MACH_RCV_PORT_CHANGED;
				return true;
			}
			*result = sq_server_receive(rcv_addr, option, rcv_size, rcv_name,
				(option & MACH_RCV_TIMEOUT) && have_deadline ? sq_remaining(&deadline) : timeout, false);
			return true;
		}
		if (r == DSQ_CORRUPT || !sq_ready())
		{
			dsq_set_exit(&sq_view, entry.slot);
			return false;
		}

		if (r == DSQ_EMPTY)
		{
			long ret = 0;
			uint64_t h;

			dsq_set_exit(&sq_view, entry.slot);
			// a receive that is about to report an empty set looks again if the set has changed meanwhile: a message may
			// have gone from the member's queue, where it has not looked in time, to the server, where it had looked
			if ((((option & MACH_RCV_TIMEOUT) && timeout == 0) || expired) && looks < SQ_ATTEMPTS &&
					__atomic_load_n(&qslot->setword, __ATOMIC_SEQ_CST) != word)
			{
				looks++;
				continue;
			}
			if (((option & MACH_RCV_TIMEOUT) && timeout == 0) || expired)
			{
				*result = MACH_RCV_TIMED_OUT;
				return true;
			}
			if (!have_deadline)
			{
				sq_deadline((option & MACH_RCV_TIMEOUT) != 0, timeout, &deadline);
				have_deadline = true;
			}

			__atomic_add_fetch(&qslot->rcv_waiters, 1, __ATOMIC_SEQ_CST);
			h = dsq_load(&qslot->head);
			// the wait is only for this call's set: a head that is closed or has another epoch is looked at from the top
			if (!DSQ_IS_CLOSED(h) && DSQ_H_EPOCH(h) == entry.epoch)
				ret = sq_timer_wait(&qslot->setword, word, &deadline, pick.timer_at);
			__atomic_sub_fetch(&qslot->rcv_waiters, 1, __ATOMIC_SEQ_CST);

			if (ret == -LINUX_ETIMEDOUT)
				expired = true; // one more look before giving up
			else if (ret == -LINUX_EINTR && (option & MACH_RCV_INTERRUPT))
			{
				*result = MACH_RCV_INTERRUPTED;
				return true;
			}
			continue;
		}

		// the head of the member that was picked
		const dsq_node_t* node = dsq_node(&sq_view, pick.index);
		const uint32_t flags = pick.flags;
		const uint32_t size = pick.size;
		bool inline_node = pick.index < DSQ_TNODES && (flags & DSQ_NODE_INLINE) != 0 &&
			size >= DSQ_MSG_MIN && size <= DSQ_MSG_MAX;
		uint32_t member_name = MACH_PORT_NULL;
		uint64_t context = 0;

		// (no member: the message is of a port that is not in the mode, and only the server has it)
		if (pick.member != DSQ_NONE)
		{
			const dsq_s_slot_t* msslot = &sq_view.s->slots[pick.member];
			member_name = __atomic_load_n(&msslot->name, __ATOMIC_ACQUIRE);
			context = __atomic_load_n(&msslot->context, __ATOMIC_ACQUIRE);
		}

		if (inline_node && size + trailer_size > rcv_size)
		{
			if ((option & MACH_RCV_LARGE) == 0)
				inline_node = false; // the server destroys it, as XNU does
			else
			{
				// left queued; the caller learns the size it needs, and with LARGE_IDENTITY the member's name
				mach_msg_return_t mr = MACH_RCV_TOO_LARGE;
				dsq_set_exit(&sq_view, entry.slot);
				if (rcv_size >= 16)
				{
					if ((option & MACH_RCV_LARGE_IDENTITY) &&
							!sq_copyout((char*) rcv_addr + 12, &member_name, sizeof(member_name)))
						mr = MACH_RCV_INVALID_DATA;
					if (!sq_copyout((char*) rcv_addr + 4, &size, sizeof(size)))
						mr = MACH_RCV_INVALID_DATA;
				}
				sq_pass_wake(&qslot->rcv_waiters, (uint64_t*) &qslot->setword);
				*result = mr;
				return true;
			}
		}

		if (!inline_node)
		{
			// a message the server delivered, or one only the server handles: received through it, in order.
			// it answers DSQ_RCV_WAIT_LOCALLY if there is nothing left by then
			dsq_set_exit(&sq_view, entry.slot);
			mach_msg_return_t mr = sq_server_receive(rcv_addr, option, rcv_size, rcv_name,
				(option & MACH_RCV_TIMEOUT) && have_deadline ? sq_remaining(&deadline) : timeout, true);
			if (mr == DSQ_RCV_WAIT_LOCALLY)
				continue;
			if (mr == MACH_RCV_TOO_LARGE && (option & MACH_RCV_LARGE))
				sq_pass_wake(&qslot->rcv_waiters, (uint64_t*) &qslot->setword);
			*result = mr;
			return true;
		}

		struct sq_defer defer;
		uint32_t seqno;
		bool taken;
		sq_defer_begin(&defer);
		taken = dsq_set_take(&sq_view, entry.slot, &pick, (flags & DSQ_NODE_MADE_SEND) != 0, &seqno);
		dsq_set_exit(&sq_view, entry.slot);
		if (!taken)
		{
			sq_defer_end(&defer);
			continue;
		}
		if (__atomic_load_n(&sq_view.q->slots[pick.member].snd_waiters, __ATOMIC_ACQUIRE) != 0)
			sq_futex_wake(&sq_view.q->slots[pick.member].deq, 1);
		sq_defer_end(&defer);

		// the node is ours now
		uint8_t out[DSQ_MSG_MAX + DSQ_TRAILER_MAX];
		uint32_t sec_token[2], audit_token[8];
		uint32_t length;

		sq_tokens(pick.aux, sec_token, audit_token);
		((dsq_node_t*) node)->size = (uint16_t) size;
		length = dsq_build_received(node, member_name, option, seqno, context, sec_token, audit_token, out);
		dsq_task_node_free(&sq_view, pick.index);

		// a bad buffer loses the message, as in XNU
		*result = sq_copyout(rcv_addr, out, length) ? MACH_MSG_SUCCESS : MACH_RCV_INVALID_DATA;
		return true;
	}
}

// ---- mach_msg ------------------------------------------------------------------------

bool mach_sq_msg(mach_msg_header_t* msg, mach_msg_option_t option, mach_msg_size_t send_size,
		mach_msg_size_t rcv_size, mach_port_name_t rcv_name, mach_msg_timeout_t timeout,
		mach_msg_header_t* rcv_msg, mach_msg_return_t* result)
{
	mach_msg_option_t lib_options = option & (MACH_SEND_INTERRUPT | MACH_RCV_INTERRUPT);
	void* rcv_addr = (rcv_msg != NULL) ? (void*) rcv_msg : (void*) msg;

	if (!sq_ready())
		return false;

	// the server ignores everything else
	option = (option & SQ_OPTION_USER) | lib_options;

	if (option & MACH_SEND_MSG)
	{
		bool interrupted = false;
		int sent = sq_send(msg, option, send_size, timeout, &interrupted);

		if (sent == SQ_SEND_SERVER)
			return false;

		if (sent == SQ_SEND_FULL)
		{
			// the server finishes the send without waiting: it sends the message if there is room by now,
			// and otherwise times out and gives the rights back to the sender
			mach_msg_return_t mr;
			int code;

			do
				code = dserver_rpc_mach_msg_overwrite(msg, (option & ~(MACH_RCV_MSG | MACH_RCV_INTERRUPT)) | MACH_SEND_TIMEOUT,
					send_size, 0, MACH_PORT_NULL, 0, MACH_PORT_NULL, NULL);
			while (code == -DSERVER_RPC_RESTART || code == -LINUX_EINTR);
			if (code < 0)
			{
				__simple_printf("mach_msg_overwrite failed (internally): %d\n", code);
				__simple_abort();
			}
			mr = code;
			if (mr == MACH_SEND_TIMED_OUT && interrupted)
				mr = MACH_SEND_INTERRUPTED;
			if (mr != MACH_MSG_SUCCESS || (option & MACH_RCV_MSG) == 0)
			{
				*result = mr;
				return true;
			}
		}
		else if ((option & MACH_RCV_MSG) == 0)
		{
			*result = MACH_MSG_SUCCESS;
			return true;
		}

		// the send is done; the receive follows on its own
		option &= ~(MACH_SEND_MSG | MACH_SEND_TIMEOUT | MACH_SEND_NOIMPORTANCE | MACH_SEND_INTERRUPT);
		if (!sq_receive(rcv_addr, option, rcv_size, rcv_name, timeout, result))
			*result = sq_server_receive(rcv_addr, option, rcv_size, rcv_name, timeout, false);
		return true;
	}

	if (option & MACH_RCV_MSG)
		return sq_receive(rcv_addr, option, rcv_size, rcv_name, timeout, result);

	return false;
}

// ---- members of port sets --------------------------------------------------------------

// CF's run loops take a port into their set before every wait and out of it after the wait. Here that costs no call:
// the port stays a member for the server, and the set's receives leave it out in between (dsq_set_hide()).

static bool sq_member(mach_port_name_t task, mach_port_name_t name, mach_port_name_t pset, bool insert)
{
	dsq_name_entry_t member, set;
	struct sq_defer defer;
	uint32_t gen;
	int r;

	if (!sq_ready() || task != mach_task_self_)
		return false;
	if (!sq_lookup(name, &member) ||
			(member.rights & (DSQ_RIGHT_RECEIVE | DSQ_RIGHT_SET)) != DSQ_RIGHT_RECEIVE)
		return false;
	// the slot's generation goes with the name table entry if the entry's epoch is still the slot's afterwards, which
	// both operations check
	gen = __atomic_load_n(&sq_view.s->slots[member.slot].gen, __ATOMIC_ACQUIRE);
	if (!sq_lookup(pset, &set) || (set.rights & DSQ_RIGHT_SET) == 0)
		return false;

	sq_defer_begin(&defer);
	if (insert)
	{
		r = dsq_set_unhide(&sq_view, set.slot, set.epoch, member.slot, member.epoch, gen);
		// (any number of messages may have come for the port meanwhile)
		if (r == DSQ_OK)
			sq_wake_set(set.slot, INT32_MAX);
	}
	else
	{
		r = dsq_set_hide(&sq_view, set.slot, set.epoch, member.slot, member.epoch, gen);
		if (r == DSQ_RETRY)
			sq_wake_set(set.slot, INT32_MAX);
	}
	sq_defer_end(&defer);
	return r == DSQ_OK;
}

// in place of the calls in Darling's _kernelrpc_mach_port_insert_member_trap_impl() and
// _kernelrpc_mach_port_extract_member_trap_impl()
int mach_sq_insert_member(mach_port_name_t task, mach_port_name_t name, mach_port_name_t pset)
{
	if (sq_member(task, name, pset, true))
		return 0; // KERN_SUCCESS
	return dserver_rpc_mach_port_insert_member(task, name, pset);
}

int mach_sq_extract_member(mach_port_name_t task, mach_port_name_t name, mach_port_name_t pset)
{
	if (sq_member(task, name, pset, false))
		return 0;
	return dserver_rpc_mach_port_extract_member(task, name, pset);
}
