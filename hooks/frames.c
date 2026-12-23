// backboardd: a screen that never stops moving is drawn twice a second while nobody looks at it.
//
// Core Animation draws the phone in backboardd whether or not anyone sees it: a spinner, a blinking cursor or a page
// with something moving on it keeps cores busy for as long as it is on screen, on a phone an agent has left alone or
// is thinking about. simfb, x86Sim's framebuffer library, already copies frames into the frame ring only while a
// reader wants them (want_ns), but every one is drawn.
//
// Here the thread that draws rests for `pause_ns` after a frame, once the screen has moved for AFTER_NS and nobody has
// looked for as long. The apps do not wait with it: another thread takes their changes, and a web page still gets its
// animation frames. Whatever is over sooner is drawn as before, for one who looks every few seconds too, and so is
// everything once a reader comes, within POLL_NS. The newest frame is up to a pause old then: `stale_ns` tells the
// reader to wait for the next one, which is drawn from what the phone shows by now. Whoever looks without reading
// frames (a snapshot of the screen's elements, a test run) says so in `draw_ns`. Both are agent-sim's own words at the
// end of the ring's header (crates/agent-sim/src/ring.rs); the rest of it is described in x86Sim's
// docs/protocols/SIMFB.md.
//
// Loaded into backboardd by scripts/phone.sh (AGENT_SIM_UNWATCHED_FPS=0: not), with SFBSwapchainSwapSubmit, which Core
// Animation calls when it has drawn a frame, interposed.
#include <fcntl.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

extern bool SFBSwapchainSwapSubmit(void *swapchain, void *error);
extern uint32_t SFBSwapchainGetDisplayID(void *swapchain);

#define MS 1000000ull
#define AFTER_NS (10000 * MS)
#define STILL_NS (500 * MS)   // frames less apart than this are one movement: a cursor blinks twice a second
#define POLL_NS (10 * MS)
static uint64_t pause_ns = 500 * MS;   // AGENT_SIM_UNWATCHED_MS

struct ring {
	uint32_t magic, version;
	uint64_t unused[5];
	_Atomic uint64_t want_ns;   // CLOCK_REALTIME until which a reader wants frames
	uint64_t unused2[26], pid, unused3[476];
	_Atomic uint64_t stale_ns;   // frames made until then are from before the last pause; all ones during one
	_Atomic uint64_t draw_ns;    // until then somebody looks who reads no frames
};
_Static_assert(__builtin_offsetof(struct ring, want_ns) == 48 && __builtin_offsetof(struct ring, pid) == 264 &&
               __builtin_offsetof(struct ring, stale_ns) == 4080 && sizeof(struct ring) == 4096, "layout");

static uint64_t ns(clockid_t c) {
	struct timespec t;
	clock_gettime(c, &t);
	return (uint64_t)t.tv_sec * 1000000000ull + (uint64_t)t.tv_nsec;
}

// This process's ring, once simfb has made it with the first frame; one of an earlier backboardd has another pid
static struct ring *ring(void) {
	static struct ring *mine;
	if (mine) return mine;
	const char *path = getenv("SIMFB_RING");
	int fd = path ? open(path, O_RDWR) : -1;
	if (fd < 0) return NULL;
	struct ring *r = mmap(NULL, sizeof *r, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	close(fd);
	if (r == MAP_FAILED) return NULL;
	if (r->version >= 3 && r->pid == (uint64_t)getpid()) return mine = r;
	munmap(r, sizeof *r);
	return NULL;
}

// Whether somebody looks at the phone, or did until `ago` before now
static bool looked(struct ring *r, uint64_t ago) {
	uint64_t now = ns(CLOCK_REALTIME);
	return atomic_load(&r->want_ns) + ago > now || atomic_load(&r->draw_ns) + ago > now;
}

__attribute__((constructor)) static void start(void) {
	const char *ms = getenv("AGENT_SIM_UNWATCHED_MS");
	if (ms) pause_ns = strtoull(ms, NULL, 10) * MS;
}

static bool submit(void *swapchain, void *error) {
	bool done = SFBSwapchainSwapSubmit(swapchain, error);
	struct ring *r = pause_ns && SFBSwapchainGetDisplayID(swapchain) == 1 ? ring() : NULL;
	if (!r) return done;
	// only the main display's thread comes here: when it last drew or rested, and for how long the screen has moved
	static uint64_t last, moves;
	uint64_t now = ns(CLOCK_MONOTONIC), since = now - last;
	if (since < STILL_NS) moves = moves + since < AFTER_NS ? moves + since : AFTER_NS;
	else moves = moves > since ? moves - since : 0;
	last = now;
	if (moves < AFTER_NS || looked(r, AFTER_NS)) return done;
	atomic_store(&r->stale_ns, UINT64_MAX);
	do {
		nanosleep(&(struct timespec){ .tv_nsec = POLL_NS }, NULL);
		last = ns(CLOCK_MONOTONIC);
	} while (last - now < pause_ns && !looked(r, 0));
	atomic_store(&r->stale_ns, ns(CLOCK_REALTIME));
	return done;
}

__attribute__((used, section("__DATA,__interpose"))) static const void *const interpose[2] = {
	(const void *)submit, (const void *)SFBSwapchainSwapSubmit
};
