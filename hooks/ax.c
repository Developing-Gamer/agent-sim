// The screen as an agent reads it: on SIGUSR2, a UIKit process (an app, or SpringBoard for the home screen, alerts
// and the status bar) writes its visible accessibility elements as JSON to <device data>/tmp/agent-sim/ax-<pid>.json
// (SpringBoard: ax-springboard.json).
// SpringBoard also writes front.json: the app in front and its pid. `agent-sim snapshot` sends the signals and reads
// the files; tmp/agent-sim/bell wakes it when one is there, or when an app did something.
//
// Each element: label, value, hint, identifier, traits, frame (screen points), and whether it is enabled. The walk
// follows UIKit's accessibility containers (accessibilityElements / accessibilityElementAtIndex:) and views'
// subviews, skipping hidden ones, as VoiceOver sees the screen.
//
// WebKit's WebContent processes answer too, with the elements of the web pages they draw (ax-<pid>.json, process
// "WebContent").
//
// Loaded into every phone process by scripts/phone.sh; inert until UIKit (or WebKit's page accessibility) is loaded
// and the signal arrives.
#include <objc/runtime.h>
#include <objc/message.h>
#include <mach-o/dyld.h>
#include <dispatch/dispatch.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <time.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <math.h>
#include <stdatomic.h>

typedef struct { double x, y, w, h; } Rect;
typedef struct { double x, y; } Pt;
// A selector and a class are looked up once per place that names them: in the phone, where code is translated, each
// lookup by name costs more than the message itself. (A class that is not loaded yet is looked up again.)
#define SEL_(s) ({ static SEL sel_; if (__builtin_expect(!sel_, 0)) sel_ = sel_registerName(s); sel_; })
#define CLS_(s) ({ static Class cls_; if (__builtin_expect(!cls_, 0)) cls_ = objc_getClass(s); cls_; })
#define SEND(r, o, s, ...) ((r (*)(id, SEL, ##__VA_ARGS__))objc_msgSend)

id objc_storeWeak(id *, id), objc_loadWeakRetained(id *);
void objc_release(id);
static bool responds_(id o, SEL s) { return o && SEND(bool, o, "respondsToSelector:", SEL)(o, SEL_("respondsToSelector:"), s); }
static id get_(id o, SEL s) { return responds_(o, s) ? SEND(id, o, s)(o, s) : nil; }
static bool getb_(id o, SEL s) { return responds_(o, s) ? SEND(bool, o, s)(o, s) : false; }
static int geti_(id o, SEL s) { return responds_(o, s) ? SEND(int, o, s)(o, s) : 0; }
static long getl_(id o, SEL s) { return responds_(o, s) ? SEND(long, o, s)(o, s) : 0; }
static double getd_(id o, SEL s) { return responds_(o, s) ? SEND(double, o, s)(o, s) : 0; }
static bool kind_(id o, Class c) { return o && c && SEND(bool, o, "isKindOfClass:", Class)(o, SEL_("isKindOfClass:"), c); }
#define responds(o, s) responds_(o, SEL_(s))
#define get(o, s) get_(o, SEL_(s))
#define getb(o, s) getb_(o, SEL_(s))
#define geti(o, s) geti_(o, SEL_(s))
#define getl(o, s) getl_(o, SEL_(s))
#define getd(o, s) getd_(o, SEL_(s))
#define kind(o, s) kind_(o, CLS_(s))
static const char *utf8(id s) {
	if (!s || !responds(s, "UTF8String")) return NULL;
	return SEND(const char *, s, "UTF8String")(s, SEL_("UTF8String"));
}
static unsigned long count(id a) { return a ? SEND(unsigned long, a, "count")(a, SEL_("count")) : 0; }
static id at(id a, unsigned long i) { return SEND(id, a, "objectAtIndex:", unsigned long)(a, SEL_("objectAtIndex:"), i); }
static Rect frame_of(id o) {
	if (!responds(o, "accessibilityFrame")) return (Rect){0};
	return SEND(Rect, o, "accessibilityFrame")(o, SEL_("accessibilityFrame"));
}

// a growing JSON buffer
static char *buf;
static size_t len, cap;
static void put(const char *s, size_t n) {
	if (len + n + 1 > cap) {
		cap = (len + n + 1) * 2;
		buf = realloc(buf, cap);
	}
	memcpy(buf + len, s, n);
	len += n;
	buf[len] = 0;
}
static void puts_(const char *s) { put(s, strlen(s)); }
static void putf(const char *fmt, double a, double b, double c, double d) {
	char t[160];
	int n = snprintf(t, sizeof t, fmt, a, b, c, d);
	put(t, n);
}
static void putstr(const char *s) {
	puts_("\"");
	for (const unsigned char *p = (const unsigned char *)(s ? s : ""); *p; p++) {
		char t[8];
		if (*p == '"' || *p == '\\') { t[0] = '\\'; t[1] = *p; put(t, 2); }
		else if (*p == '\n') puts_("\\n");
		else if (*p < 0x20) { snprintf(t, sizeof t, "\\u%04x", *p); puts_(t); }
		else put((const char *)p, 1);
	}
	puts_("\"");
}

// UIAccessibilityTraits bits, by name
static const struct { unsigned long bit; const char *name; } kTraits[] = {
	{1ul << 0, "button"}, {1ul << 1, "link"}, {1ul << 2, "image"}, {1ul << 3, "selected"}, {1ul << 4, "plays-sound"},
	{1ul << 5, "keyboard-key"}, {1ul << 6, "static-text"}, {1ul << 7, "summary"}, {1ul << 8, "not-enabled"},
	{1ul << 9, "updates-frequently"}, {1ul << 10, "search-field"}, {1ul << 12, "adjustable"},
	{1ul << 13, "allows-direct-interaction"}, {1ul << 14, "causes-page-turn"}, {1ul << 16, "header"},
	{1ul << 18, "text-field"},  // UIKit's private text entry trait: native and web text fields, search fields
	{1ul << 21, "editing"},     // another private one: a text field that has the cursor
};

// From one coordinate system into another: where its corner lies, and how large its points are.
typedef struct { double x, y, sx, sy; } Map;

static bool g_status_time_overridden;
static int emitted;
static void emit(id e, Rect f, const Map *page) {  // page: for an element of a web page whose frame is in its points
	if (f.w <= 0 || f.h <= 0) return;
	const char *label = utf8(get(e, "accessibilityLabel")), *value = utf8(get(e, "accessibilityValue"));
	const char *hint = utf8(get(e, "accessibilityHint")), *ident = utf8(get(e, "accessibilityIdentifier"));
	unsigned long traits = (unsigned long)getl(e, "accessibilityTraits");
	if (kind(e, "UITextField") || kind(e, "UITextView")) {  // the text itself, and what it is
		if (!value) value = utf8(get(e, "text"));
		if (!label) label = utf8(get(e, "placeholder"));
	}
	if ((kind(e, "STUIStatusBarStringView") || kind(e, "_UIStatusBarStringView")) && (traits & (1ul << 9))) {
		// Status-bar time overrides update the rendered label text while accessibilityLabel keeps wall time.
		const char *shown = utf8(get(e, "text"));
		if (!shown || !*shown) shown = utf8(get(e, "originalText"));
		if (shown && *shown && (g_status_time_overridden || !label || strncmp(label, shown, strlen(shown)) != 0))
			label = shown;
	}
	if (!label && !value && !ident && !(traits & ((1ul << 0) | (1ul << 1) | (1ul << 10) | (1ul << 18)))) return;
	puts_(emitted++ ? ",\n{" : "\n{");
	puts_("\"label\":"); putstr(label);
	if (value) { puts_(",\"value\":"); putstr(value); }
	if (hint) { puts_(",\"hint\":"); putstr(hint); }
	if (ident) { puts_(",\"id\":"); putstr(ident); }
	puts_(",\"class\":"); putstr(object_getClassName(e));
	puts_(",\"traits\":[");
	int k = 0;
	for (size_t i = 0; i < sizeof kTraits / sizeof *kTraits; i++)
		if (traits & kTraits[i].bit) { if (k++) puts_(","); putstr(kTraits[i].name); }
	if (kind(e, "UITextField") || kind(e, "UITextView")) { if (k++) puts_(","); putstr("text-field"); }
	putf("],\"frame\":[%.1f,%.1f,%.1f,%.1f]", f.x, f.y, f.w, f.h);
	// where VoiceOver (and a finger) activates it, when that is not the middle: a row's switch, a slider's thumb
	// (WebKit's own name for it is in the page's points; for the screen's it would ask the app)
	if (page ? responds(e, "accessibilityClickPoint") : responds(e, "accessibilityActivationPoint")) {
		Pt p = page ? SEND(Pt, e, "accessibilityClickPoint")(e, SEL_("accessibilityClickPoint"))
			: SEND(Pt, e, "accessibilityActivationPoint")(e, SEL_("accessibilityActivationPoint"));
		if (page) p = (Pt){page->x + p.x * page->sx, page->y + p.y * page->sy};
		double cx = f.x + f.w / 2, cy = f.y + f.h / 2;
		bool inside = p.x >= f.x && p.x <= f.x + f.w && p.y >= f.y && p.y <= f.y + f.h;
		if (inside && (fabs(p.x - cx) > 1 || fabs(p.y - cy) > 1)) putf(",\"point\":[%.1f,%.1f]", p.x, p.y, 0, 0);
	}
	puts_("}");
}

// The switches on screen (UISwitch, which SwiftUI's Toggle draws too), as screen frames: a row that holds one is
// toggled by its switch, not by its middle, which is its label.
static int g_nswitches;
static void switches(id v, int depth) {
	if (!v || depth > 60 || g_nswitches >= 64) return;
	if (getb(v, "isHidden") || getd(v, "alpha") < 0.01) return;
	if (kind(v, "UISwitch")) {
		Rect f = frame_of(v);
		if (f.w > 0 && f.h > 0) putf(g_nswitches++ ? ",[%.1f,%.1f,%.1f,%.1f]" : "[%.1f,%.1f,%.1f,%.1f]", f.x, f.y, f.w, f.h);
		return;
	}
	id subs = get(v, "subviews");
	for (unsigned long i = 0, m = count(subs); i < m; i++) switches(at(subs, i), depth + 1);
}

// The view VoiceOver keeps its focus in (accessibilityViewIsModal: a sheet, an alert, a menu), the topmost visible
// one: what is behind it cannot be reached, so it is not listed.
static bool g_modal_views;  // the window being read has a view that says it is modal
static id find_modal(id v, int depth) {
	if (!v || depth > 60) return nil;
	if (getb(v, "isHidden") || getd(v, "alpha") < 0.01) return nil;
	id found = depth > 0 && getb(v, "accessibilityViewIsModal") ? v : nil;
	if (found) g_modal_views = true;
	id subs = get(v, "subviews");
	for (unsigned long i = 0, m = count(subs); i < m; i++) {  // later subviews are drawn over earlier ones
		id inner = find_modal(at(subs, i), depth + 1);
		if (inner) found = inner;
	}
	// asked last, and only of the views a modal one is in: of a window it is the slowest question of a snapshot (1-6 ms)
	return found && !getb(v, "accessibilityElementsHidden") ? found : nil;
}

// Per-window painter-order buffers: solid opaque UIViews painted in a later UIView.subviews sibling
// occlude elements collected under earlier subviews siblings of the same UIView container (e.g.
// full-screen in-VC search overlays or opaque sheets). Occlusion is scoped strictly to UIView.subviews
// steps — never across accessibilityElements siblings, which follow VoiceOver reading order rather
// than back-to-front painter order (for example a SwiftUI ZStack overlay button placed ahead of a
// NavigationStack in _UIHostingView.accessibilityElements).
#define MAX_ELEMS 2048
#define MAX_OCCS  512
typedef struct { id obj; Rect frame; bool has_zpos; bool occluded; Map page; } Elem;
typedef struct { Rect frame; } Occluder;
static Elem g_elems[MAX_ELEMS];
static int g_nelems;
static Occluder g_occs[MAX_OCCS];
static int g_noccs;
static double g_win_ox, g_win_oy;
static bool g_prune_occluded;
static bool g_no_occlusion;

static double (*g_cg_color_get_alpha)(void *);
static bool g_cg_checked;
static double cg_color_alpha(void *cg) {
	if (!cg) return 0.0;
	if (!g_cg_checked) {
		g_cg_color_get_alpha = (double (*)(void *))dlsym(RTLD_DEFAULT, "CGColorGetAlpha");
		g_cg_checked = true;
	}
	return g_cg_color_get_alpha ? g_cg_color_get_alpha(cg) : 0.0;
}

static double view_bg_alpha(id v, id layer) {
	if (layer && responds(layer, "backgroundColor")) {
		void *cg = SEND(void *, layer, "backgroundColor")(layer, SEL_("backgroundColor"));
		double a = cg_color_alpha(cg);
		if (a > 0.0) return a;
	}
	id bg = get(v, "backgroundColor");
	if (bg && responds(bg, "CGColor")) {
		void *cg = SEND(void *, bg, "CGColor")(bg, SEL_("CGColor"));
		return cg_color_alpha(cg);
	}
	return 0.0;
}

static Rect rect_intersect(Rect a, Rect b) {
	double x1 = a.x > b.x ? a.x : b.x;
	double y1 = a.y > b.y ? a.y : b.y;
	double x2 = (a.x + a.w) < (b.x + b.w) ? (a.x + a.w) : (b.x + b.w);
	double y2 = (a.y + a.h) < (b.y + b.h) ? (a.y + a.h) : (b.y + b.h);
	if (x2 <= x1 || y2 <= y1) return (Rect){0};
	return (Rect){x1, y1, x2 - x1, y2 - y1};
}

static Rect view_screen_rect(id v) {
	Rect b = responds(v, "bounds") ? SEND(Rect, v, "bounds")(v, SEL_("bounds")) : (Rect){0};
	if (b.w <= 0 || b.h <= 0) return (Rect){0};
	if (responds(v, "convertRect:toView:")) {
		Rect r = SEND(Rect, v, "convertRect:toView:", Rect, id)(v, SEL_("convertRect:toView:"), b, nil);
		r.x += g_win_ox;
		r.y += g_win_oy;
		return r;
	}
	return frame_of(v);
}

static void mark_occluded(int e_start, int e_end, int o_start, int o_end, Rect wf) {
	for (int e = e_start; e < e_end; e++) {
		if (g_elems[e].occluded || g_elems[e].has_zpos) continue;
		Rect vis = rect_intersect(g_elems[e].frame, wf);
		double area = vis.w * vis.h;
		if (area <= 0) continue;
		double cx = vis.x + vis.w * 0.5;
		double cy = vis.y + vis.h * 0.5;
		for (int j = o_start; j < o_end; j++) {
			Rect o = g_occs[j].frame;
			if (cx < o.x || cx > o.x + o.w || cy < o.y || cy > o.y + o.h) continue;
			Rect inter = rect_intersect(vis, o);
			if (inter.w * inter.h >= area * 0.8) {
				g_elems[e].occluded = true;
				break;
			}
		}
	}
}

// the web views on screen (their content is in WebContent's answer), and where their pages' points lie: the corner of
// the page on the screen (x, y), how large one of its points is drawn (sx, sy) and how many there are (w, h); and the
// page's name
typedef struct { Rect frame; int pid; double x, y, sx, sy, w, h; char name[40]; } WebView;
static WebView g_webviews[16];
static int g_nwebviews;

// remote FBScenes hosted inside this app (such as UIActivityViewController's SharingUIService popover)
typedef struct {
	int pid;
	char bundle[128];
	Rect frame;
} HostedScene;
static HostedScene g_hosted[16];
static int g_nhosted;
static bool g_is_springboard;

static long g_visits;  // objects walked in the current dump (reported with its time)
static double g_sent;  // when the CLI asked (Unix ms, from req-<pid>), to report how long the request waited
static double unix_ms(void) {
	struct timespec t;
	clock_gettime(CLOCK_REALTIME, &t);
	return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}
// The pages a WebContent process is asked for: the name of each and how large it is, by which it is told from the
// process's others, the part of it to read (both in the page's points), and where the page lies on the screen.
typedef struct { double w, h; Rect area; Map on_screen; char name[40]; } View;
static View g_views[16], *g_view;  // g_view: the one being read
static int g_nviews;
static void read_sent(const char *path) {
	g_nviews = 0;
	g_no_occlusion = false;
	const char *env = getenv("AGENT_SIM_NO_OCCLUSION");
	if (env && *env && strcmp(env, "0") != 0) g_no_occlusion = true;
	FILE *f = fopen(path, "r");
	if (!f) return;
	char line[4096] = {0};
	if (fgets(line, sizeof line, f)) {
		double v = 0;
		if (sscanf(line, "%lf", &v) == 1) g_sent = v;
		if (strstr(line, "no-occlusion")) g_no_occlusion = true;
		for (char *at = line; g_nviews < 16 && (at = strstr(at, "view=")) != NULL;) {
			at += 5;
			View *n = &g_views[g_nviews];
			n->name[0] = 0;
			g_nviews += sscanf(at, "%lf,%lf,%lf,%lf,%lf,%lf,%lf,%lf,%lf,%lf,%39[^ \n]", &n->w, &n->h, &n->area.x, &n->area.y, &n->area.w,
				&n->area.h, &n->on_screen.x, &n->on_screen.y, &n->on_screen.sx, &n->on_screen.sy, n->name) >= 10;
		}
	}
	fclose(f);
}
static double ms_now(void) {
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static bool is_visible(id o) {
	if (!o) return false;
	if (kind(o, "UIView") && (getb(o, "isHidden") || getd(o, "alpha") < 0.01)) return false;
	return !getb(o, "accessibilityElementsHidden");
}

// Where elements are read: the screen and one more screen above and to the left of it. The CLI lists what is on the
// screen; a sheet's points start at the sheet, so some of those that are lie before its origin. A long page or list
// has a hundred times as many elements beyond, whose text took most of the time.
static Rect g_area;
static bool in_area(Rect f) {
	double cx = f.x + f.w / 2, cy = f.y + f.h / 2;
	return cx >= g_area.x && cx <= g_area.x + g_area.w && cy >= g_area.y && cy <= g_area.y + g_area.h;
}
static Rect screen_bounds(void) {
	id scr = get((id)CLS_("UIScreen"), "mainScreen");
	return responds(scr, "bounds") ? SEND(Rect, scr, "bounds")(scr, SEL_("bounds")) : (Rect){0};
}
static Rect screen_area(void) {
	Rect b = screen_bounds();
	double m = b.w > b.h ? b.w : b.h;  // whichever way the interface is turned
	return m > 0 ? (Rect){-m, -m, 2 * m, 2 * m} : (Rect){-1e5, -1e5, 2e5, 2e5};
}

// VoiceOver's accessibilityViewIsModal hides sibling elements behind the modal container while keeping
// siblings presented above it (for example a _UIPopoverView sitting above a modal _UIPopoverDimmingView).
static unsigned long modal_start(id arr, unsigned long n) {
	unsigned long start = 0;
	for (unsigned long i = 0; i < n; i++) {
		id c = at(arr, i);
		if (!g_modal_views && kind(c, "UIView")) continue;  // find_modal has asked it
		if (!getb(c, "accessibilityViewIsModal") || !is_visible(c)) continue;
		Rect f = frame_of(c);
		if (f.w > 0 && f.h > 0) start = i;
	}
	return start;
}

static void record_hosted_scene(id o) {
	if (g_nhosted >= 16) return;
	Rect f = frame_of(o);
	if (f.w <= 0 || f.h <= 0) return;
	id presenter = get(o, "presenter");
	id scene = presenter ? get(presenter, "scene") : nil;
	if (!scene) return;
	int pid = 0;
	const char *bundle = NULL;
	id cp = get(scene, "clientProcess");
	if (cp) {
		pid = geti(cp, "pid");
		bundle = utf8(get(cp, "bundleIdentifier"));
	}
	if (pid <= 0) {
		id ch = get(scene, "clientHandle");
		id ph = ch ? get(ch, "processHandle") : nil;
		if (ph) pid = geti(ph, "pid");
		if (!bundle && ch) bundle = utf8(get(ch, "bundleIdentifier"));
	}
	if (pid <= 0 || pid == getpid()) return;
	if (bundle && strstr(bundle, "InputUI")) return;
	for (int i = 0; i < g_nhosted; i++)
		if (g_hosted[i].pid == pid) return;
	g_hosted[g_nhosted].pid = pid;
	snprintf(g_hosted[g_nhosted].bundle, sizeof g_hosted[g_nhosted].bundle, "%s", bundle ? bundle : "");
	g_hosted[g_nhosted].frame = f;
	g_nhosted++;
}

// WebKit gives a page's object in its own process and the view that shows the page in the app the same UUID, by which
// UIKit's accessibility finds the one from the other. The view has it as an associated object; the key is the hash of
// "ax-uuid". Empty while the page is being made.
static id nsstring(const char *c);
static void copy_name(char out[40], id uuid) {
	const char *u = uuid ? utf8(responds(uuid, "UUIDString") ? get(uuid, "UUIDString") : uuid) : NULL;
	snprintf(out, 40, "%s", u ? u : "");
}
static id name_shown(id view) {
	id key = nsstring("ax-uuid");
	return objc_getAssociatedObject(view, (void *)SEND(unsigned long, key, "hash")(key, SEL_("hash")));
}
static id name_of(id page) {
	id token = get(page, "remoteTokenDictionary");
	return responds(token, "objectForKey:") ? SEND(id, token, "objectForKey:", id)(token, SEL_("objectForKey:"), nsstring("ax-uuid")) : nil;
}

// A page is laid out in the points of the web view's content view, which the scroll view moves and zooms.
static void record_web_view(id o) {
	Rect f = frame_of(o);
	if (g_nwebviews >= 16 || f.w <= 0 || f.h <= 0) return;
	WebView *v = &g_webviews[g_nwebviews++];
	*v = (WebView){ .frame = f, .pid = geti(o, "_webProcessIdentifier") };
	id page = get(o, "_currentContentView");
	if (!responds(page, "bounds") || !responds(page, "convertRect:toView:")) return;
	copy_name(v->name, name_shown(page));
	Rect b = SEND(Rect, page, "bounds")(page, SEL_("bounds"));
	Rect r = SEND(Rect, page, "convertRect:toView:", Rect, id)(page, SEL_("convertRect:toView:"), (Rect){0, 0, 1000, 1000}, nil);
	v->x = r.x + g_win_ox;
	v->y = r.y + g_win_oy;
	v->sx = r.w / 1000;
	v->sy = r.h / 1000;
	v->w = b.w;
	v->h = b.h;
}

static void walk(id o, int depth, double eff_alpha, Rect clip, bool has_zpos, Rect wf) {
	if (!o || depth > 60 || g_nelems >= MAX_ELEMS) return;
	g_visits++;
	if (!is_visible(o)) return;
	if (!g_is_springboard && g_nhosted < 16 && kind(o, "_UIScenePresentationView"))
		record_hosted_scene(o);
	double next_alpha = eff_alpha;
	Rect next_clip = clip;
	bool next_zpos = has_zpos;
	if (kind(o, "UIView")) {
		next_alpha *= getd(o, "alpha");
		id layer = get(o, "layer");
		double zp = layer ? getd(layer, "zPosition") : 0.0;
		if (zp > 0.001 || zp < -0.001) next_zpos = true;
		Rect vr = view_screen_rect(o);
		if (g_prune_occluded && depth > 0 && !next_zpos && next_alpha >= 0.99 && vr.w >= 40.0 && vr.h >= 40.0
		    && (!layer || !get(layer, "mask")) && view_bg_alpha(o, layer) >= 0.99) {
			Rect painted = rect_intersect(vr, clip);
			double cr = layer ? getd(layer, "cornerRadius") : 0.0;
			if (cr > 0.0) {
				if (painted.h > 2.0 * cr) { painted.y += cr; painted.h -= 2.0 * cr; }
				else painted.h = 0.0;
			}
			if (painted.w >= 40.0 && painted.h >= 40.0 && g_noccs < MAX_OCCS) {
				g_occs[g_noccs++] = (Occluder){ painted };
			}
		}
		if (getb(o, "clipsToBounds") || (layer && getb(layer, "masksToBounds")))
			next_clip = rect_intersect(next_clip, vr);
	}
	if (kind(o, "WKWebView")) record_web_view(o);
	if (getb(o, "isAccessibilityElement")) {
		Rect f = frame_of(o);
		if (f.w > 0 && f.h > 0 && in_area(f))
			g_elems[g_nelems++] = (Elem){ o, f, next_zpos, false };
		return;
	}
	id kids = get(o, "accessibilityElements");
	if (kids && count(kids)) {
		unsigned long n = count(kids);
		for (unsigned long i = modal_start(kids, n); i < n; i++)
			walk(at(kids, i), depth + 1, next_alpha, next_clip, next_zpos, wf);
		return;
	}
	long n = getl(o, "accessibilityElementCount");
	if (n > 0 && n < 100000) {
		for (long i = 0; i < n; i++)
			walk(SEND(id, o, "accessibilityElementAtIndex:", long)(o, SEL_("accessibilityElementAtIndex:"), i),
			     depth + 1, next_alpha, next_clip, next_zpos, wf);
		return;
	}
	if (kind(o, "UIView")) {
		id subs = get(o, "subviews");
		unsigned long m = count(subs);
		int sub_e0 = g_nelems;
		for (unsigned long i = modal_start(subs, m); i < m; i++) {
			int e_before = g_nelems, o_before = g_noccs;
			walk(at(subs, i), depth + 1, next_alpha, next_clip, next_zpos, wf);
			if (g_prune_occluded && g_noccs > o_before && e_before > sub_e0)
				mark_occluded(sub_e0, e_before, o_before, g_noccs, wf);
		}
	}
}

// What is drawn over the modal view, in its window: the views after it among its own siblings and its ancestors'
// (a popover over the modal dimming view behind it, which is all find_modal finds).
static void walk_above(id modal, id win, Rect wf) {
	for (id v = modal; v && v != win;) {
		id sup = get(v, "superview");
		if (!sup) break;
		id subs = get(sup, "subviews");
		unsigned long m = count(subs), i = 0;
		while (i < m && at(subs, i) != v) i++;
		for (i++; i < m; i++) walk(at(subs, i), 1, 1.0, wf, false, wf);
		v = sup;
	}
}

// The elements of a window, into g_elems. Returns the modal view they are in, if there is one.
static id read_window(id win) {
	g_nelems = 0;
	g_noccs = 0;
	g_prune_occluded = !g_is_springboard && !g_no_occlusion;
	Rect wf = frame_of(win);
	if (wf.w <= 0 || wf.h <= 0) wf = (Rect){0, 0, 10000, 10000};
	g_win_ox = wf.x;
	g_win_oy = wf.y;
	g_modal_views = false;
	id modal = find_modal(win, 0);
	walk(modal ? modal : win, 0, 1.0, wf, false, wf);
	if (modal) walk_above(modal, win, wf);
	return modal;
}

// With an app in front the CLI lists only what SpringBoard draws over it: alerts, the Cover Sheet, the status bar. The
// home screen and the rest count only while the App Switcher is open, which its window tells by the apps' cards in it.
static bool over_app(id win) {
	const char *cls = object_getClassName(win);
	return getd(win, "windowLevel") > 1000 || strstr(cls, "StatusBar") || strstr(cls, "CoverSheet");
}
static bool switcher_open(id wins) {
	for (unsigned long i = 0, n = count(wins); i < n; i++) {
		id win = at(wins, i);
		if (strcmp(object_getClassName(win), "SBMainSwitcherWindow") || getb(win, "isHidden")) continue;
		read_window(win);
		for (int e = 0; e < g_nelems; e++) {
			const char *ident = utf8(get(g_elems[e].obj, "accessibilityIdentifier"));
			if (ident && !strncmp(ident, "card:", 5)) return true;
		}
	}
	return false;
}

static char dir[1024];

// A page the CLI maps too (tmp/agent-sim/bell), so that it need not ask or look every few milliseconds. The phone's
// kernel wakes the waiters on a shared word with a shared futex, which is what the CLI waits on. (libSystem has no
// public name for this wake.)
extern int __ulock_wake(uint32_t operation, void *addr, uint64_t wake_value);
#define UL_COMPARE_AND_WAIT_SHARED 3
#define ULF_WAKE_ALL 0x100
#define ULF_NO_ERRNO 0x1000000
#define MAIN_SLOTS 504
#define MAIN_TRIES 16
// What a process's main thread did: even while it sleeps, odd while it works, and never the same again after it did
// something. While this is what it was, so is all the process shows.
typedef struct { _Atomic uint32_t pid, count; } Main;
typedef struct {
	_Atomic uint32_t answers;  // the bell: counted up for each answer
	_Atomic uint32_t passes;   // counted up as any process's `count` becomes even, while somebody watches:
	_Atomic uint64_t watched;  // until then (Unix ms)
	_Atomic uint32_t keys;     // counted up as this process is done with a key that was let go (0: no hook counts them):
	_Atomic uint32_t keys_of;
	_Atomic uint64_t let_go;   // no key is held, whatever a busy app still believes: until then (Unix ms)
	uint32_t unused[8];
	Main main[MAIN_SLOTS];  // a process's is one of the MAIN_TRIES from its pid modulo MAIN_SLOTS on
} Bell;
_Static_assert(sizeof(Bell) == 4096, "the CLI (hook.rs) knows this layout");
static Bell *g_bell;
static bool open_bell(void) {
	if (g_bell) return true;
	char path[1200];
	snprintf(path, sizeof path, "%s/bell", dir);
	int fd = open(path, O_RDWR | O_CREAT | O_CLOEXEC, 0644);
	if (fd < 0) return false;
	if (ftruncate(fd, sizeof(Bell)) == 0) {
		void *m = mmap(NULL, sizeof(Bell), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
		if (m != MAP_FAILED) g_bell = m;
	}
	close(fd);
	return g_bell != NULL;
}
static void count_up(_Atomic uint32_t *word) {
	atomic_fetch_add(word, 1);
	__ulock_wake(UL_COMPARE_AND_WAIT_SHARED | ULF_WAKE_ALL | ULF_NO_ERRNO, (void *)word, 0);
}
static Main *g_main;  // this process's
static Main *claim_main(void) {
	for (int i = 0; i < MAIN_TRIES; i++) {
		Main *m = &g_bell->main[(getpid() + i) % MAIN_SLOTS];
		uint32_t of = atomic_load(&m->pid);
		if (of && of != (uint32_t)getpid() && (kill((pid_t)of, 0) == 0 || errno != ESRCH)) continue;
		if (atomic_compare_exchange_strong(&m->pid, &of, (uint32_t)getpid())) return m;
	}
	return NULL;
}

static void write_file(const char *name, const char *data, size_t n) {
	char path[1200], tmp[1240];
	snprintf(path, sizeof path, "%s/%s", dir, name);
	snprintf(tmp, sizeof tmp, "%s.tmp", path);
	FILE *f = fopen(tmp, "w");
	if (!f) return;
	fwrite(data, 1, n, f);
	fclose(f);
	rename(tmp, path);
	if (open_bell()) count_up(&g_bell->answers);
}

// The scenes SpringBoard has (the apps', the search's, the keyboard's), shown or not; nil if it does not say.
static id springboards_scenes(id springboard) {
	id scenes = get(get(springboard, "sceneManager"), "allScenes");
	return !scenes || responds(scenes, "objectAtIndex:") ? scenes : get(scenes, "allObjects");
}
static bool scene_is_shown(id scenes, long pid) {
	for (unsigned long i = 0, n = count(scenes); i < n; i++) {
		id settings = get(at(scenes, i), "settings"), process = get(at(scenes, i), "clientProcess");
		if (settings && getb(settings, "isForeground") && process && geti(process, "pid") == pid) return true;
	}
	return false;
}

// SpringBoard: which app is in front (bundle id and pid), or none (the home screen). Foreground system UI services
// (the keyboard's InputUI) are not the app. A process marked as in the foreground is not enough: that of Safari's sheet
// (SafariViewService) can stay so after the app that showed the sheet has left, suspended (FBProcessTaskStateSuspended
// == 3) or not. So SpringBoard must show a scene of it, too; the sheet's is the app's own.
static bool pick_front_app(id app, id scenes, const char **bundle_out, long *pid_out) {
	id st = app ? get(app, "processState") : nil;
	const char *b = app ? utf8(get(app, "bundleIdentifier")) : NULL;
	if (!st || !getb(st, "isForeground") || getl(st, "taskState") == 3 || !b || strstr(b, "InputUI")) return false;
	if (scenes && !scene_is_shown(scenes, getl(st, "pid"))) return false;
	*bundle_out = b;
	*pid_out = getl(st, "pid");
	return true;
}

// Find a running-active hosted ExtensionKit modal (such as PhotosPicker.appex) whose RunningBoard
// frontboard.visibility endowment is attached to `host_pid`'s UISceneHosting environment. RunningBoard is asked once
// for the states of all the phone's UIKit processes: one or two requests for each took 100-300 ms with 50 of them.
static bool find_hosted_modal(long host_pid, long *out_pid, char *out_scene, size_t scenesz) {
	if (host_pid <= 0) return false;
	Class idc = CLS_("RBSProcessIdentifier"), pc = CLS_("RBSProcessPredicate"), sc = CLS_("RBSProcessState");
	if (!responds((id)idc, "identifierWithPid:") || !responds((id)pc, "predicateMatchingIdentifiers:")
	    || !responds((id)sc, "statesForPredicate:withDescriptor:error:"))
		return false;
	DIR *d = opendir(dir);
	if (!d) return false;
	long self_pid = (long)getpid();
	id ids = SEND(id, (id)CLS_("NSMutableArray"), "array")((id)CLS_("NSMutableArray"), SEL_("array"));
	struct dirent *ent;
	while ((ent = readdir(d)) != NULL) {
		if (strncmp(ent->d_name, "hooked-", 7) != 0) continue;
		long pid = atol(ent->d_name + 7);
		if (pid <= 0 || pid == host_pid || pid == self_pid) continue;
		// Prune dead processes so long-running simulators do not accumulate hundreds of stale hooked-<pid> files.
		if (kill((pid_t)pid, 0) != 0 && errno == ESRCH) {
			char stale[1200];
			snprintf(stale, sizeof stale, "%s/%s", dir, ent->d_name);
			unlink(stale);
			snprintf(stale, sizeof stale, "%s/ax-%ld.json", dir, pid);
			unlink(stale);
			continue;
		}
		id ident = SEND(id, (id)idc, "identifierWithPid:", int)((id)idc, SEL_("identifierWithPid:"), (int)pid);
		if (ident) SEND(void, ids, "addObject:", id)(ids, SEL_("addObject:"), ident);
	}
	closedir(d);
	if (!count(ids)) return false;
	id pred = SEND(id, (id)pc, "predicateMatchingIdentifiers:", id)((id)pc, SEL_("predicateMatchingIdentifiers:"), ids);
	id err = nil;
	id states = SEND(id, (id)sc, "statesForPredicate:withDescriptor:error:", id, id, id *)(
		(id)sc, SEL_("statesForPredicate:withDescriptor:error:"), pred, nil, &err);
	if (states && !responds(states, "objectAtIndex:")) states = get(states, "allObjects");
	char pfx_paren[48], pfx_slash[48];
	snprintf(pfx_paren, sizeof pfx_paren, "UIScene:%ld(", host_pid);
	snprintf(pfx_slash, sizeof pfx_slash, "UIScene:%ld/", host_pid);
	size_t lp = strlen(pfx_paren), ls = strlen(pfx_slash);
	for (unsigned long k = 0, m = count(states); k < m; k++) {
		id st = at(states, k), h = get(st, "process");
		if (!h || !responds(st, "taskState")) continue;
		unsigned char task = SEND(unsigned char, st, "taskState")(st, SEL_("taskState"));
		if (task != 4) continue;  // RBSTaskStateRunningActive
		id infos = get(st, "endowmentInfos");
		if (infos && !responds(infos, "objectAtIndex:") && responds(infos, "allObjects"))
			infos = get(infos, "allObjects");
		for (unsigned long i = 0, n = count(infos); i < n; i++) {
			id info = at(infos, i);
			const char *ns = utf8(get(info, "endowmentNamespace"));
			const char *env = utf8(get(info, "environment"));
			if (!ns || !env || strcmp(ns, "com.apple.frontboard.visibility") != 0) continue;
			if (strncmp(env, pfx_paren, lp) != 0 && strncmp(env, pfx_slash, ls) != 0) continue;
			if (!strstr(env, "UISceneHosting") || strstr(env, "InputUI")) continue;
			const char *pname = utf8(get(h, "name"));
			if (pname && strstr(pname, "InputUI")) break;
			const char *sc = strstr(env, "->/");
			sc = sc ? sc + 3 : env;
			*out_pid = geti(h, "pid");
			snprintf(out_scene, scenesz, "%s", sc);
			return *out_pid > 0;
		}
	}
	return false;
}

// The Lock Screen (Cover Sheet) is up: no app or hosted modal is in front, whatever the process states say.
static bool is_ui_locked(void) {
	Class cls = objc_getClass("SBLockScreenManager");
	if (!cls || !responds((id)cls, "sharedInstanceIfExists")) return false;
	id mgr = SEND(id, (id)cls, "sharedInstanceIfExists")((id)cls, SEL_("sharedInstanceIfExists"));
	return mgr && getb(mgr, "isUILocked");
}

// Writes front.json, before SpringBoard reads its own windows: the CLI asks the app it names while they are read.
// Returns whether an app is in front.
static bool write_front(void) {
	bool locked = is_ui_locked();
	id ctl = SEND(id, (id)CLS_("SBApplicationController"), "sharedInstanceIfExists")(
		(id)CLS_("SBApplicationController"), SEL_("sharedInstanceIfExists"));
	id sb = SEND(id, (id)CLS_("UIApplication"), "sharedApplication")((id)CLS_("UIApplication"), SEL_("sharedApplication"));
	id front = get(sb, "_accessibilityFrontMostApplication");
	id apps = get(ctl, "runningApplications");
	const char *bundle = NULL;
	long pid = 0;
	id scenes = springboards_scenes(sb);
	if (!locked && !pick_front_app(front, scenes, &bundle, &pid)) {
		for (unsigned long i = 0, n = count(apps); i < n; i++)
			if (pick_front_app(at(apps, i), scenes, &bundle, &pid)) break;
	}
	long hosted_pid = 0;
	char hosted_scene[256] = {0};
	if (pid > 0)
		find_hosted_modal(pid, &hosted_pid, hosted_scene, sizeof hosted_scene);
	len = 0;
	puts_("{\"bundle\":");
	if (bundle) putstr(bundle);
	else puts_("null");
	char num[128];
	snprintf(num, sizeof num, ",\"pid\":%ld,\"locked\":%s", pid, locked ? "true" : "false");
	puts_(num);
	if (hosted_pid > 0) {
		snprintf(num, sizeof num, ",\"hosted_pid\":%ld,\"hosted_scene\":", hosted_pid);
		puts_(num);
		putstr(hosted_scene);
	}
	puts_("}\n");
	write_file("front.json", buf, len);
	len = 0;
	return pid > 0 && bundle;
}

// SpringBoard: requests agent-sim leaves in cmd.txt before the signal; the answer goes to answer.txt.
//   pasteboard-get                      the general pasteboard's text (SpringBoard may read it at any time; a
//                                       background process may not)
//   pasteboard-set\n<text>
//   statusbar\ntime=9:41\nbattery=100\ncharging=1   override status bar items, as `simctl status_bar override`
//   statusbar-clear
static id g_status_publisher;
static id nsstring(const char *c) {
	return SEND(id, (id)objc_getClass("NSString"), "stringWithUTF8String:", const char *)(
		(id)objc_getClass("NSString"), SEL_("stringWithUTF8String:"), c);
}
static id alloc_init(const char *cls) {
	id o = SEND(id, (id)objc_getClass(cls), "alloc")((id)objc_getClass(cls), SEL_("alloc"));
	return o ? SEND(id, o, "init")(o, SEL_("init")) : nil;
}
static const char *status_bar(char *req) {
	Class pubc = objc_getClass("STStatusBarOverridesStatusDomainPublisher");
	if (!pubc) return "no StatusKit";
	if (!g_status_publisher) g_status_publisher = alloc_init("STStatusBarOverridesStatusDomainPublisher");
	// clearing publishes an empty set of overrides (the domain's emptyData crashed SpringBoard here)
	bool clear = !strncmp(req, "statusbar-clear", 15);
	if (clear) g_status_time_overridden = false;
	id data = alloc_init("STMutableStatusBarData");
	long battery = -1;
	int charging = 0;
	for (char *line = clear ? NULL : strtok(req, "\n"); line; line = strtok(NULL, "\n")) {
		char *eq = strchr(line, '=');
		if (!eq) continue;
		*eq = 0;
		const char *k = line, *v = eq + 1;
		if (!strcmp(k, "time")) {
			g_status_time_overridden = true;
			Class sc = objc_getClass("STStatusBarDataStringEntry");
			id e = SEND(id, (id)sc, "entryWithStringValue:", id)((id)sc, SEL_("entryWithStringValue:"), nsstring(v));
			SEND(void, data, "setTimeEntry:", id)(data, SEL_("setTimeEntry:"), e);
			SEND(void, data, "setShortTimeEntry:", id)(data, SEL_("setShortTimeEntry:"), e);
		} else if (!strcmp(k, "battery")) {
			battery = atol(v);
		} else if (!strcmp(k, "charging")) {
			charging = atoi(v);
		}
	}
	if (battery >= 0) {
		Class bc = objc_getClass("STStatusBarDataBatteryEntry");
		id e = SEND(id, (id)bc, "entryWithCapacity:state:saverMode:prominentlyShowsDetailString:detailString:", long, long, bool, bool, id)(
			(id)bc, SEL_("entryWithCapacity:state:saverMode:prominentlyShowsDetailString:detailString:"), battery, charging ? 1 : 0,
			false, false, nsstring(""));
		SEND(void, data, "setMainBatteryEntry:", id)(data, SEL_("setMainBatteryEntry:"), e);
	}
	id ov = SEND(id, (id)objc_getClass("STMutableStatusBarOverridesStatusDomainData"), "alloc")(
		(id)objc_getClass("STMutableStatusBarOverridesStatusDomainData"), SEL_("alloc"));
	ov = SEND(id, ov, "initWithCustomOverrides:suppressedBackgroundActivityIdentifierListData:", id, id)(
		ov, SEL_("initWithCustomOverrides:suppressedBackgroundActivityIdentifierListData:"), data, nil);
	SEND(void, g_status_publisher, "setData:", id)(g_status_publisher, SEL_("setData:"), ov);
	return "ok";
}
static bool request(void) {
	char path[1200];
	snprintf(path, sizeof path, "%s/cmd.txt", dir);
	FILE *f = fopen(path, "r");
	if (!f) return false;
	static char req[65536];
	size_t n = fread(req, 1, sizeof req - 1, f);
	fclose(f);
	unlink(path);
	req[n] = 0;
	if (!strncmp(req, "statusbar", 9)) {
		const char *r = status_bar(req);
		write_file("answer.txt", r, strlen(r));
		return true;
	}
	if (!strncmp(req, "front", 5)) {
		write_front();
		write_file("answer.txt", "ok", 2);
		return true;
	}
	if (!strncmp(req, "pasteboard-set\n", 15)) {
		id pb = SEND(id, (id)objc_getClass("UIPasteboard"), "generalPasteboard")((id)objc_getClass("UIPasteboard"), SEL_("generalPasteboard"));
		if (!pb) {
			write_file("answer.txt", "no-pasteboard", 13);
			return true;
		}
		SEND(void, pb, "setString:", id)(pb, SEL_("setString:"), nsstring(req + 15));
		write_file("answer.txt", "ok", 2);
	} else if (!strncmp(req, "pasteboard-get", 14)) {
		// Reading generalPasteboard.string synchronously on SpringBoard's main queue deadlocks SpringBoard
		// when another app owns the pasteboard (iOS paste-permission UI blocks on the same main queue).
		write_file("answer.txt", "unsupported", 11);
	} else {
		write_file("answer.txt", "unknown", 7);
	}
	return true;
}

// WebKit's WebContent process draws web views for the apps; its accessibility tree hangs off one page object per web
// page, recorded here as WebKit creates them (there is no way to look them up afterwards).
#define MAXPAGES 64
static id g_pages[MAXPAGES];
static IMP g_page_init;
static id page_init(id self, SEL s) {
	id r = ((id (*)(id, SEL))g_page_init)(self, s);
	if (r) {
		for (int i = 0; i < MAXPAGES; i++)
			if (!g_pages[i]) { g_pages[i] = r; break; }  // page objects live as long as their page
	}
	return r;
}
static IMP g_page_dealloc;
static void page_dealloc(id self, SEL s) {
	for (int i = 0; i < MAXPAGES; i++)
		if (g_pages[i] == self) g_pages[i] = nil;
	((void (*)(id, SEL))g_page_dealloc)(self, s);
}
static bool is_webcontent(void) { return strstr(getprogname(), "WebContent") != NULL; }

// WebKit gives an object's frame in the page's points by itself; for one on the screen it asks the app, which then
// answers once for every element of the page.
static bool g_page_points;
static Rect page_frame(id o) {
	if (!g_page_points || !responds(o, "_accessibilityRelativeFrame")) return frame_of(o);
	return SEND(Rect, o, "_accessibilityRelativeFrame")(o, SEL_("_accessibilityRelativeFrame"));
}

// What is in a frame of the page has its own points, which start at the corner of that frame's content (scrolled, and
// perhaps drawn larger): where they lie in the page's points.
static Rect mapped(Map m, Rect f) { return (Rect){m.x + f.x * m.sx, m.y + f.y * m.sy, f.w * m.sx, f.h * m.sy}; }
static double ratio(double a, double b) {  // screen frames are off by a point in a thousand: no reason to scale
	double r = b > 0 && a > 0 ? a / b : 1;
	return fabs(r - 1) < 0.01 ? 1 : r;
}
static Rect shown_of(id content) {  // the part of it that the frame shows, in its own points
	if (!responds(content, "_accessibilityScrollVisibleRect")) return page_frame(content);
	return SEND(Rect, content, "_accessibilityScrollVisibleRect")(content, SEL_("_accessibilityScrollVisibleRect"));
}
static Map frame_map(id content, Rect shown, const Rect *box) {  // box: the whole frame in the page, with its border
	Map page = g_view->on_screen;
	Rect c = page_frame(content), on = frame_of(content);
	Map m = {(on.x - page.x) / page.sx, (on.y - page.y) / page.sy, ratio(on.w / page.sx, c.w), ratio(on.h / page.sy, c.h)};
	// WebKit gives a corner left of the screen as 0; borders are mostly as wide on the left as on the right
	if (on.x <= 0 && box) m.x = box->x + (box->w - shown.w * m.sx) / 2 - shown.x * m.sx;
	return m;
}

// The elements of a page in g_area. Whether an object is an element is asked last, of those in the area and of what
// they are in: WebKit works out the text in it to tell, which took two thirds of the time on a long page.
typedef struct Web { id obj; struct Web *in; int element; Rect frame; } Web;
static bool web_element(Web *w) {
	if (w->element < 0) w->element = getb(w->obj, "isAccessibilityElement");
	return w->element;
}
static id g_web_area;  // the content of the page itself; every frame in it has its own
static void walk_web(id o, Web *in, Map map, int depth) {
	if (!o || depth > 200 || g_nelems >= MAX_ELEMS) return;
	g_visits++;
	Rect f = page_frame(o), area = g_area;
	const char *role = g_page_points && f.x == 0 && f.y == 0 ? utf8(get(o, "_accessibilityWebRoleAsString")) : NULL;
	if (role && strcmp(role, "WebArea") == 0) {
		if (!g_web_area) g_web_area = o;
		else {
			Rect shown = shown_of(o);
			map = frame_map(o, shown, in && in->in ? &in->in->frame : NULL);
			g_area = rect_intersect(g_area, mapped(map, shown));
		}
	}
	f = mapped(map, f);
	Web me = {o, in, -1, f};
	if (f.w > 0 && f.h > 0 && in_area(f) && web_element(&me)) {
		bool part = false;  // of another element
		for (Web *w = in; w && !part; w = w->in) part = web_element(w);
		if (!part) g_elems[g_nelems++] = (Elem){ o, f, false, false, map };
	} else if (g_area.w > 0) {
		id kids = get(o, "accessibilityElements");
		for (unsigned long i = 0, n = count(kids); i < n && me.element <= 0; i++)
			walk_web(at(kids, i), &me, map, depth + 1);
	}
	g_area = area;
}

// One page, as a window of the answer.
static void web_page(id root, int view, bool first) {
	puts_(first ? "{\"class\":\"WebPage\",\"level\":0," : ",{\"class\":\"WebPage\",\"level\":0,");
	if (view >= 0) {
		char t[32];
		snprintf(t, sizeof t, "\"view\":%d,", view);
		puts_(t);
	}
	puts_("\"elements\":[");
	emitted = 0;
	g_nelems = 0;
	g_web_area = nil;
	walk_web(root, NULL, (Map){0, 0, 1, 1}, 0);
	for (int e = 0; e < g_nelems; e++) emit(g_elems[e].obj, g_elems[e].frame, g_page_points ? &g_elems[e].page : NULL);
	puts_("]}");
}

static void dump_web(void) {
	char rq[1200];
	snprintf(rq, sizeof rq, "%s/req-%d", dir, getpid());
	read_sent(rq);
	unlink(rq);
	double t0 = ms_now(), waited = g_sent > 0 ? unix_ms() - g_sent : -1;
	g_sent = 0;
	g_visits = 0;
	len = 0;
	char head[256];
	snprintf(head, sizeof head, "{\"pid\":%d,\"process\":\"WebContent\",\"windows\":[", getpid());
	puts_(head);
	id roots[MAXPAGES];
	Rect size[MAXPAGES];
	char name[MAXPAGES][40];
	int n = 0, w = 0;
	g_page_points = g_nviews > 0;
	for (int i = 0; i < MAXPAGES; i++) {
		id root = g_pages[i] ? get(g_pages[i], "accessibilityRootObjectWrapper") : nil;
		if (!root) continue;
		size[n] = page_frame(root);
		copy_name(name[n], name_of(g_pages[i]));
		roots[n++] = root;
	}
	for (int v = 0; v < g_nviews && n > 0; v++) {
		int best = 0;
		double off = 1e18;
		for (int i = 0; i < n; i++) {
			double d = fabs(size[i].w - g_views[v].w) + fabs(size[i].h - g_views[v].h);
			// two short pages (a tab and the one it was opened from) are both as large as the web view
			if (name[i][0]) d += strcmp(name[i], g_views[v].name) ? 1e9 : -1e9;
			if (d < off) { off = d; best = i; }
		}
		g_view = &g_views[v];
		g_area = g_view->area;
		web_page(roots[best], v, w++ == 0);
	}
	if (!g_nviews) {  // asked by an app that does not tell where its pages are (it runs an older hook)
		g_area = screen_area();
		for (int i = 0; i < n; i++) web_page(roots[i], -1, w++ == 0);
	}
	g_page_points = false;
	putf("],\"count\":%.0f,\"ms\":%.0f,\"visits\":%.0f,\"waited\":%.0f}\n", g_main ? atomic_load(&g_main->count) : 0, ms_now() - t0, g_visits, waited);
	char file[64];
	snprintf(file, sizeof file, "ax-%d.json", getpid());
	write_file(file, buf, len);
}

// Visible windows in this process: UIApplication.windows can be empty or contain only a system
// UITextEffectsWindow in hosted remote view services such as SafariViewService (ASWebAuthenticationSession /
// SFSafariViewController), whose content lives in a connected scene window or _UIHostedWindow. Merge visible
// windows from app.windows and connectedScenes, and fall back to
// +[UIWindow allWindowsIncludingInternalWindows:onlyVisibleWindows:] when no non-system content window is present.
static bool is_aux_system_window(id w) {
	const char *cls = object_getClassName(w);
	return cls && (!strcmp(cls, "UITextEffectsWindow") || !strcmp(cls, "UIRemoteKeyboardWindow"));
}
static void add_visible_windows(id arr, id src, bool *has_content) {
	for (unsigned long i = 0, n = count(src); i < n; i++) {
		id w = at(src, i);
		if (getb(w, "isHidden") || getd(w, "alpha") < 0.01) continue;
		if (SEND(bool, arr, "containsObject:", id)(arr, SEL_("containsObject:"), w)) continue;
		SEND(void, arr, "addObject:", id)(arr, SEL_("addObject:"), w);
		if (has_content && !is_aux_system_window(w)) *has_content = true;
	}
}
static id app_windows(id app) {
	id arr = SEND(id, (id)objc_getClass("NSMutableArray"), "array")(
		(id)objc_getClass("NSMutableArray"), SEL_("array"));
	bool has_content = false;
	id wins = get(app, "windows");
	add_visible_windows(arr, wins, &has_content);
	id scenes = get(app, "connectedScenes");
	id all = scenes ? get(scenes, "allObjects") : nil;
	for (unsigned long i = 0, n = count(all); i < n; i++)
		add_visible_windows(arr, get(at(all, i), "windows"), &has_content);
	if (!has_content) {
		Class wc = objc_getClass("UIWindow");
		if (wc && responds((id)wc, "allWindowsIncludingInternalWindows:onlyVisibleWindows:")) {
			id iw = SEND(id, (id)wc, "allWindowsIncludingInternalWindows:onlyVisibleWindows:", bool, bool)(
				(id)wc, SEL_("allWindowsIncludingInternalWindows:onlyVisibleWindows:"), true, true);
			add_visible_windows(arr, iw, &has_content);
		}
	}
	return count(arr) ? arr : wins;
}

// An app: "fill\n<x> <y> <replace> <keys>\n<text>": the text field at x, y (the app's points) takes focus and the text,
// with no tap and no wait for focus to arrive: the view hit there, or the nearest view above it that takes text input, is
// made first responder, its text selected first with replace 1, and the text inserted as the keyboard inserts it. What a
// Return does in a field of one line, or at the end, only a key does: with keys 1, agent-sim presses it and types on from
// there. The answer: "ok <class> <x> <y> <w> <h> <bytes>" (the field's screen frame, to check it is the one meant, and how
// much of the text went in), "web" (a web page's field: WebKit's content view takes the focus, not the page's input) or
// "no-field".
static bool is_web(id field) { return field && strstr(object_getClassName(field), "WKContentView"); }
static id g_web;  // the content view "web" was answered for last (a weak reference)
static void fill(char *req, const char *answer) {
	double x = 0, y = 0;
	int replace = 0, keys = 0;
	char *text = strchr(req, '\n');
	if (!text || sscanf(req, "%lf %lf %d %d", &x, &y, &replace, &keys) < 2) {
		write_file(answer, "unknown", 7);
		return;
	}
	text++;
	id app = SEND(id, (id)objc_getClass("UIApplication"), "sharedApplication")((id)objc_getClass("UIApplication"), SEL_("sharedApplication"));
	id wins = app_windows(app), field = nil;
	typedef struct { double x, y; } P;
	// the topmost window first: later windows of app_windows are not ordered, so take the highest level that hits
	double best = -1e9;
	for (unsigned long i = 0, m = count(wins); i < m; i++) {
		id win = at(wins, i);
		if (getb(win, "isHidden") || getd(win, "alpha") < 0.01 || is_aux_system_window(win)) continue;
		double level = getd(win, "windowLevel");
		if (level < best) continue;
		P p = SEND(P, win, "convertPoint:fromWindow:", P, id)(win, SEL_("convertPoint:fromWindow:"), (P){x, y}, nil);
		id v = SEND(id, win, "hitTest:withEvent:", P, id)(win, SEL_("hitTest:withEvent:"), p, nil);
		for (id u = v; u; u = get(u, "superview")) {
			if (responds(u, "insertText:") && responds(u, "beginningOfDocument")) {
				field = u;
				best = level;
				break;
			}
		}
	}
	if (!field) {
		write_file(answer, "no-field", 8);
		return;
	}
	if (is_web(field)) {
		objc_storeWeak(&g_web, field);
		write_file(answer, "web", 3);
		return;
	}
	if (!getb(field, "isFirstResponder")) SEND(bool, field, "becomeFirstResponder")(field, SEL_("becomeFirstResponder"));
	if (replace && responds(field, "selectAll:")) SEND(void, field, "selectAll:", id)(field, SEL_("selectAll:"), nil);
	size_t bytes = strlen(text);
	if (keys && !kind(field, "UITextView")) bytes = strcspn(text, "\n");
	else while (keys && bytes && text[bytes - 1] == '\n') bytes--;
	text[bytes] = 0;
	if (bytes) SEND(void, field, "insertText:", id)(field, SEL_("insertText:"), nsstring(text));
	else if (replace && responds(field, "deleteBackward")) SEND(void, field, "deleteBackward")(field, SEL_("deleteBackward"));
	Rect f = frame_of(field);
	char out[256];
	int n = snprintf(out, sizeof out, "ok %s %.1f %.1f %.1f %.1f %zu", object_getClassName(field), f.x, f.y, f.w, f.h, bytes);
	write_file(answer, out, n);
}

// ---- what lies over an element

// Where the keyboard is, or will be in a moment: UIKit tells as it begins to move. No height: there is none.
static Rect g_keyboard;
static void keyboard_moves(id note) {
	id info = get(note, "userInfo");
	id end = info ? SEND(id, info, "objectForKey:", id)(info, SEL_("objectForKey:"), nsstring("UIKeyboardFrameEndUserInfoKey")) : nil;
	if (!responds(end, "CGRectValue")) return;
	g_keyboard = SEND(Rect, end, "CGRectValue")(end, SEL_("CGRectValue"));
	if (g_keyboard.y >= screen_bounds().h) g_keyboard.h = 0;
}

// A page goes on behind an app's bars, and behind the effect at the edge of the screen that comes with one. All of these
// take the touches there.
static bool is_bar(id view) {
	static const char *names[] = {"UINavigationBar", "UITabBar", "UIToolbar", "_UIFloatingBarContainerView", "UIKit.ScrollEdgeEffectView"};
	static Class bars[sizeof names / sizeof *names];
	for (size_t i = 0; i < sizeof names / sizeof *names; i++) {
		if (!bars[i]) bars[i] = objc_getClass(names[i]);
		if (kind_(view, bars[i])) return true;
	}
	return false;
}

// The view that gets a touch at p.
static id hit_at(id wins, Pt p) {
	id hit = nil;
	double top = -1e9;
	for (unsigned long i = 0, n = count(wins); i < n; i++) {
		id win = at(wins, i);
		double level = getd(win, "windowLevel");
		if (level < top || getb(win, "isHidden") || getd(win, "alpha") < 0.01 || is_aux_system_window(win)) continue;
		Pt q = SEND(Pt, win, "convertPoint:fromWindow:", Pt, id)(win, SEL_("convertPoint:fromWindow:"), p, nil);
		id v = SEND(id, win, "hitTest:withEvent:", Pt, id)(win, SEL_("hitTest:withEvent:"), q, nil);
		if (v) { hit = v; top = level; }
	}
	return hit;
}

// Whether the view that gets a touch at p (`hit`) has a list there that shows and is on, and so should get it. SwiftUI
// brings a list back before it lets touches through to it: in Settings that takes up to 0.6 s after its search. It never
// does at the edge of the screen that a list goes on behind. (A list that is only a picture on a button looks the same.)
static bool asleep(id v, Pt p, bool hit) {
	if (!v || (!hit && (!is_visible(v) || !getb(v, "isUserInteractionEnabled")))) return false;
	if (!hit && kind(v, "UIScrollView")) {
		Rect f = frame_of(v);
		return p.x >= f.x && p.x <= f.x + f.w && p.y >= f.y && p.y <= f.y + f.h;
	}
	id subs = get(v, "subviews");
	for (unsigned long i = count(subs); i-- > 0;) if (asleep(at(subs, i), p, false)) return true;
	return false;
}

// What gets a touch at p that is meant for something on a page of the app (or on a web page): "keyboard", "bar" (*bar is
// which one), "asleep" when the list there takes none, or NULL when it gets where it is meant to.
static const char *covers(id wins, Pt p, bool web, bool keyboard, id *bar) {
	Rect k = g_keyboard;
	if (keyboard && k.h > 0 && p.x >= k.x && p.x <= k.x + k.w && p.y >= k.y && p.y <= k.y + k.h) return "keyboard";
	id hit = hit_at(wins, p);
	for (id v = hit; v; v = get(v, "superview")) {
		if (web && kind(v, "WKWebView")) return NULL;
		if (web || !is_bar(v)) continue;
		*bar = v;
		return "bar";
	}
	if (web) return hit ? "bar" : NULL;  // (a browser's own bar need be none of UIKit's)
	return asleep(hit, p, true) ? "asleep" : NULL;
}

// The view that the element with this frame is in, of those read last.
static id view_read(Rect f) {
	id found = nil;
	for (int e = 0; e < g_nelems; e++) {
		Rect g = g_elems[e].frame;
		if (fabs(g.x - f.x) + fabs(g.y - f.y) + fabs(g.w - f.w) + fabs(g.h - f.h) > 2) continue;
		id v = g_elems[e].obj;
		for (int up = 0; v && !kind(v, "UIView"); up++) v = up < 30 ? get(v, "accessibilityContainer") : nil;
		if (v) found = v;
	}
	return found;
}
static id web_view_at(id v, Pt p) {
	id subs = get(v, "subviews"), found = nil;
	if (kind(v, "WKWebView")) {
		Rect f = frame_of(v);
		if (p.x >= f.x && p.x <= f.x + f.w && p.y >= f.y && p.y <= f.y + f.h) return v;
	}
	for (unsigned long i = count(subs); i-- > 0 && !found;) if (is_visible(at(subs, i))) found = web_view_at(at(subs, i), p);
	return found;
}

// Scrolls what `view` is in by `by` points, or as far as it goes: whether it did.
static bool scroll_around(id view, double by) {
	for (id v = view; v; v = get(v, "superview")) {
		if (!kind(v, "UIScrollView") || !getb(v, "isScrollEnabled")) continue;
		Rect b = SEND(Rect, v, "bounds")(v, SEL_("bounds")), in = SEND(Rect, v, "adjustedContentInset")(v, SEL_("adjustedContentInset"));
		Pt size = SEND(Pt, v, "contentSize")(v, SEL_("contentSize"));
		double y = b.y + by, last = size.y + in.w - b.h;  // the insets: top, left, bottom, right
		if (y > last) y = last;
		if (y < -in.x) y = -in.x;
		if (fabs(y - b.y) < 1 || (y > b.y) != (by > 0)) continue;
		SEND(void, v, "setContentOffset:animated:", Pt, bool)(v, SEL_("setContentOffset:animated:"), (Pt){b.x, y}, false);
		return true;
	}
	return false;
}

// An app: "reach\n<x> <y> <left> <top> <width> <height> <web> <keyboard>": does a touch at x, y (the app's points) get to
// the element with this frame (<web>: of a web page)? A snapshot has what lies behind the bars and the keyboard, too; and
// the bar at the bottom of a page stays for up to a second after that page has made way for another. The answer: "ok <x>
// <y>", where a touch does get to it: there, or at another place of the element. "moved": nowhere, so what it is in was
// scrolled. "asleep": the list that it is in takes no touches at all, yet. Else what lies over it: "bar" or "keyboard"
// (with <keyboard> 0 that does not count: text gets into a field behind it).
static void reach(const char *req, const char *answer) {
	Pt p;
	Rect f;
	int web = 0, keyboard = 0;
	char out[64];
	if (sscanf(req, "%lf %lf %lf %lf %lf %lf %d %d", &p.x, &p.y, &f.x, &f.y, &f.w, &f.h, &web, &keyboard) < 8) {
		write_file(answer, "unknown", 7);
		return;
	}
	id wins = app_windows(get((id)CLS_("UIApplication"), "sharedApplication")), bar = nil, view = nil;
	const char *by = covers(wins, p, web, keyboard, &bar);
	g_is_springboard = g_modal_views = g_prune_occluded = false;
	g_nwebviews = g_nhosted = g_nelems = g_noccs = 0;
	g_area = screen_area();
	if (bar && !web) {
		walk(bar, 1, 1.0, g_area, false, g_area);
		if (view_read(f)) by = NULL;  // it is one of the bar's own
	}
	for (unsigned long i = 0, n = count(wins); by && i < n; i++) {
		id win = at(wins, i), v = nil;
		if (web) v = web_view_at(win, p);
		else read_window(win), v = view_read(f);
		if (!v) continue;
		view = v;
		if (is_aux_system_window(win)) by = NULL;  // it came with the keyboard
		for (; by && v && !strcmp(by, "bar"); v = get(v, "superview")) if (is_bar(v)) by = NULL;
	}
	if (web && !view) by = NULL;  // the page is shown by another process
	if (by && view) {
		// the nearest place that is free: up from the bottom of the screen, down from its top
		double height = screen_bounds().h, half = f.h / 2 < 22 ? f.h / 2 : 22;
		bool key = !strcmp(by, "keyboard"), middle = fabs(p.x - f.x - f.w / 2) < 1 && fabs(p.y - f.y - f.h / 2) < 1;
		double step = key || p.y > height / 2 ? -6 : 6;
		Pt q = {p.x, key ? g_keyboard.y - 1 : p.y};
		while (q.y > 0 && q.y < height && covers(wins, q, web, keyboard, &bar)) q.y += step;
		double edge = q.y, top = step < 0 ? f.y : edge, bottom = step < 0 ? edge : f.y + f.h;
		q.y = (top + bottom) / 2;
		if (edge <= 0 || edge >= height) {
			// none is
		} else if (middle && bottom - top >= 12 && !covers(wins, q, web, keyboard, &bar)) {
			p = q;
			by = NULL;
		} else {
			// (a text view scrolls what is written in it)
			id from = web ? get(view, "scrollView") : kind(view, "UITextView") ? get(view, "superview") : view;
			if (scroll_around(from, step < 0 ? p.y + half - edge : p.y - half - edge)) by = "moved";
		}
	}
	int n = by ? snprintf(out, sizeof out, "%s", by) : snprintf(out, sizeof out, "ok %.1f %.1f", p.x, p.y);
	write_file(answer, out, n);
}

// An app: "web <replace> <a key follows>\n<text>": text for the field that has the cursor in the page `fill` answered
// "web" for, after that field was tapped: in place of what it holds, or at its end, as in a field of UIKit's. WebKit
// hands the page what it is given in this order, so the text can follow at once, and needs no keyboard on the screen yet.
// "ok" is answered once the page is done with it (it is when it is done with one more command, which means nothing to
// WebKit), or after WEB_TEXT ms: an app that brings up its first keyboard does nothing else for seconds. Before a key,
// which comes after the text in any case, it is answered once the page would get one. "no-field": the page is gone.
#define WEB_TEXT 500
struct Reply { _Atomic int users; _Atomic bool said; char to[64]; };
static void reply(struct Reply *r, const char *what) {
	if (!atomic_exchange(&r->said, true)) write_file(r->to, what, strlen(what));
	if (atomic_fetch_sub(&r->users, 1) == 1) free(r);
}
// Whether a key would come to `field` now. It comes through iOS's keyboard, which a busy app connects to the field some
// time after the field has the cursor: a key in between is lost.
static bool hears_keys(id field) {
	id keyboard = get((id)CLS_("UIKeyboardImpl"), "activeInstance");
	return getb(field, "isFirstResponder") && (!keyboard || get(keyboard, "delegate") == field);
}
static void reply_when_first(struct Reply *r, int looks) {
	id field = objc_loadWeakRetained(&g_web);
	bool waits = looks && field && !hears_keys(field);
	objc_release(field);
	if (!waits) return reply(r, "ok");
	dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
		reply_when_first(r, looks - 1);
	});
}
static void web_text(char *req, const char *answer) {
	const char *edit = "_executeEditCommand:argument:completion:";
	int replace = 0, key = 0;
	id field = objc_loadWeakRetained(&g_web), page = field ? get(field, "webView") : nil;
	char *text = strchr(req, '\n');
	struct Reply *r = calloc(1, sizeof *r);
	if (!r || !text || sscanf(req, "%d %d", &replace, &key) < 1 || !page || !responds(page, edit)) {
		write_file(answer, "no-field", 8);
		objc_release(field);
		free(r);
		return;
	}
	text++;
	snprintf(r->to, sizeof r->to, "%s", answer);
	SEL s = SEL_(edit);
	const char *place = replace ? "SelectAll" : "MoveToEndOfDocument";
	SEND(void, page, edit, id, id, void (^)(bool))(page, s, nsstring(place), nil, ^(bool done) {});
	if (*text) SEND(void, field, "insertText:", id)(field, SEL_("insertText:"), nsstring(text));
	else if (replace) SEND(void, field, "deleteBackward")(field, SEL_("deleteBackward"));
	if (key) {
		r->users = 1;
		reply_when_first(r, 200);
	} else {
		r->users = 2;
		SEND(void, page, edit, id, id, void (^)(bool))(page, s, nsstring("AgentSimDone"), nil, ^(bool done) { reply(r, "ok"); });
		dispatch_after(dispatch_time(DISPATCH_TIME_NOW, WEB_TEXT * NSEC_PER_MSEC),
			dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{ reply(r, "ok"); });
	}
	objc_release(field);
}

// What text goes into: the field that has focus, or nil.
static id typed_into(void) {
	id app = SEND(id, (id)objc_getClass("UIApplication"), "sharedApplication")((id)objc_getClass("UIApplication"), SEL_("sharedApplication"));
	id wins = app_windows(app);
	for (unsigned long i = 0, m = count(wins); i < m; i++) {
		id r = get(at(wins, i), "firstResponder");
		if (r && responds(r, "insertText:")) return r;
	}
	return nil;
}

// An app: text for the field that has focus, in cmd-<pid>.txt ("insert\n<text>"), inserted as the software
// keyboard inserts it (UIKeyInput insertText:). Key events from the hardware keyboard reached native fields but
// lost most characters in web fields. The answer (ok, or no-field) goes to answer-<pid>.txt.
static bool app_request(void) {
	char path[1200], name[64];
	snprintf(path, sizeof path, "%s/cmd-%d.txt", dir, getpid());
	FILE *f = fopen(path, "r");
	if (!f) return false;
	static char *req; // kept until the next one: as long as the text in it
	struct stat st = {0};
	fstat(fileno(f), &st);
	free(req);
	if ((req = calloc(1, (size_t)st.st_size + 1))) fread(req, 1, (size_t)st.st_size, f);
	fclose(f);
	if (!req) return false;
	if (unlink(path)) return false; // agent-sim took it back, and types the text another way
	snprintf(name, sizeof name, "answer-%d.txt", getpid());
	if (!strncmp(req, "fill\n", 5)) {
		fill(req + 5, name);
		return true;
	}
	if (!strncmp(req, "web ", 4)) {
		web_text(req + 4, name);
		return true;
	}
	if (!strncmp(req, "reach\n", 6)) {
		reach(req + 6, name);
		return true;
	}
	if (strncmp(req, "insert\n", 7)) {
		write_file(name, "unknown", 7);
		return true;
	}
	id responder = typed_into();
	if (!responder) {
		write_file(name, "no-field", 8);
		return true;
	}
	SEND(void, responder, "insertText:", id)(responder, SEL_("insertText:"), nsstring(req + 7));
	write_file(name, "ok", 2);
	return true;
}

// Maps UIWindowScene.interfaceOrientation to x86Sim's orientation names.
// UIKit defines UIInterfaceOrientationLandscapeRight == UIDeviceOrientationLandscapeLeft (3) and
// UIInterfaceOrientationLandscapeLeft == UIDeviceOrientationLandscapeRight (4), so the numeric
// values 1..4 correspond 1:1 with portrait, portraitUpsideDown, landscapeLeft, landscapeRight.
static const char *window_orientation(id win) {
	id scene = get(win, "windowScene");
	long o = scene ? getl(scene, "interfaceOrientation") : 0;
	switch (o) {
	case 1: return "portrait";
	case 2: return "portraitUpsideDown";
	case 3: return "landscapeLeft";
	case 4: return "landscapeRight";
	default: return NULL;
	}
}

// Whether something was asked of this process that may have changed the screen (it reads it, too, when asked to).
static bool dump(void) {
	char rq[1200];
	snprintf(rq, sizeof rq, "%s/req-%d", dir, getpid());
	// two signals in a row arrive as one: after a request of another kind, the elements when they were asked for too
	bool other = !strcmp(getprogname(), "SpringBoard") ? request() : app_request();
	if (other && access(rq, F_OK) != 0) return true;
	len = 0;
	emitted = 0;
	read_sent(rq);
	unlink(rq);
	double t0 = ms_now(), waited = g_sent > 0 ? unix_ms() - g_sent : -1;
	g_sent = 0;
	g_visits = 0;
	bool sb = !strcmp(getprogname(), "SpringBoard");
	bool behind_app = sb && write_front();
	id app = SEND(id, (id)objc_getClass("UIApplication"), "sharedApplication")((id)objc_getClass("UIApplication"), SEL_("sharedApplication"));
	char head[256];
	snprintf(head, sizeof head, "{\"pid\":%d,\"process\":\"%s\",\"windows\":[", getpid(), getprogname());
	puts_(head);
	id wins = app_windows(app);
	int w = 0;
	const char *orient = NULL;
	g_is_springboard = sb;
	g_nwebviews = 0;
	g_nhosted = 0;
	g_area = screen_area();
	bool app_only = behind_app && !switcher_open(wins);
	for (unsigned long i = 0, n = count(wins); i < n; i++) {
		id win = at(wins, i);
		if (getb(win, "isHidden") || getd(win, "alpha") < 0.01) continue;
		double level = getd(win, "windowLevel");
		const char *wo = window_orientation(win);
		if (wo && (!orient || (level >= 0 && level < 1000))) orient = wo;
		if (app_only && !over_app(win)) continue;
		if (w++) puts_(",");
		puts_("{\"class\":"); putstr(object_getClassName(win));
		putf(",\"level\":%.0f,\"elements\":[", level, 0, 0, 0);
		emitted = 0;
		id modal = read_window(win);
		for (int e = 0; e < g_nelems; e++) {
			if (g_elems[e].occluded) continue;
			emit(g_elems[e].obj, g_elems[e].frame, NULL);
		}
		puts_("],\"switches\":[");
		g_nswitches = 0;
		switches(modal ? modal : win, 0);
		puts_("]");
		if (modal) puts_(",\"modal\":true");
		puts_("}");
	}
	putf("],\"count\":%.0f,\"ms\":%.0f,\"visits\":%.0f,\"waited\":%.0f,\"webviews\":[", g_main ? atomic_load(&g_main->count) : 0, ms_now() - t0, g_visits, waited);
	for (int i = 0; i < g_nwebviews; i++) {
		if (i) puts_(",");
		putf("[%.1f,%.1f,%.1f,%.1f]", g_webviews[i].frame.x, g_webviews[i].frame.y, g_webviews[i].frame.w, g_webviews[i].frame.h);
	}
	puts_("],\"webview_pids\":[");
	int wp = 0;
	for (int i = 0; i < g_nwebviews; i++) {
		int wpid = g_webviews[i].pid;
		if (wpid <= 0) continue;
		bool dup = false;
		for (int j = 0; j < i; j++) if (g_webviews[j].pid == wpid) { dup = true; break; }
		if (dup) continue;
		char t[32];
		int n = snprintf(t, sizeof t, "%s%d", wp++ ? "," : "", wpid);
		put(t, n);
	}
	puts_("],\"pages\":[");
	for (int i = 0; i < g_nwebviews; i++) {
		WebView *v = &g_webviews[i];
		char t[256];
		int n = snprintf(t, sizeof t, "%s{\"pid\":%d,\"name\":\"%s\",\"origin\":[%.2f,%.2f],\"scale\":[%.6f,%.6f],\"size\":[%.1f,%.1f]}",
			i ? "," : "", v->pid, v->name, v->x, v->y, v->sx, v->sy, v->w, v->h);
		put(t, n);
	}
	puts_("],\"hosted_scenes\":[");
	for (int i = 0; i < g_nhosted; i++) {
		char t[64];
		int n = snprintf(t, sizeof t, "%s{\"pid\":%d,\"bundle\":", i ? "," : "", g_hosted[i].pid);
		put(t, n);
		putstr(g_hosted[i].bundle);
		putf(",\"frame\":[%.1f,%.1f,%.1f,%.1f]}", g_hosted[i].frame.x, g_hosted[i].frame.y,
			g_hosted[i].frame.w, g_hosted[i].frame.h);
	}
	puts_("]");
	if (orient) {
		puts_(",\"orientation\":");
		putstr(orient);
	}
	// the screen as this process sees it: an app built for an older iOS runs at an older phone's size, zoomed up
	// to the screen (393 x 852 points drawn on a 402 x 874 one), and nativeScale / scale is the zoom
	if (!sb) {
		Class sc = objc_getClass("UIScreen");
		id scr = sc && responds((id)sc, "mainScreen") ? SEND(id, (id)sc, "mainScreen")((id)sc, SEL_("mainScreen")) : nil;
		if (scr && responds(scr, "bounds") && responds(scr, "nativeScale")) {
			Rect b = SEND(Rect, scr, "bounds")(scr, SEL_("bounds"));
			char t[160];
			int n = snprintf(t, sizeof t, ",\"screen\":[%.1f,%.1f,%.4f,%.4f]", b.w, b.h, getd(scr, "scale"),
				getd(scr, "nativeScale"));
			put(t, n);
		}
	}
	puts_("}\n");
	char name[64];
	if (sb) snprintf(name, sizeof name, "ax-springboard.json");
	else snprintf(name, sizeof name, "ax-%d.json", getpid());
	write_file(name, buf, len);
	return other;
}

// A page that slides in (or a sheet, an alert). As the move begins, UIKit lays the new page out where it will be, beside
// the one it covers, and gives touches to neither until it is over: what an answer from meanwhile names cannot be tapped
// yet, or is about to go. So an app answers when its pages are in their places. SpringBoard does so when an app has
// opened or is left: until then it names the one that was in front before. They wait for that ARRIVES ms at most (a move
// takes about half a second), and never again for a move that was not over by then.
#define ARRIVES 2000
static bool wait_for(id move, bool too_late) {
	static char given_up;
	if (!move || objc_getAssociatedObject(move, &given_up)) return false;
	if (too_late) objc_setAssociatedObject(move, &given_up, (id)CLS_("NSObject"), OBJC_ASSOCIATION_ASSIGN);
	return !too_late;
}
static id transition(id vc, int depth) {
	if (!vc || depth > 16) return nil;
	id in = get(vc, "childViewControllers"), over = get(vc, "presentedViewController"), found = nil;
	if (over && get(over, "presentingViewController") != vc) over = nil;  // a page around this one presents it
	unsigned long n = count(in);
	if (!n && !over) return get(vc, "transitionCoordinator");  // (it asks those around it, too)
	for (unsigned long i = 0; i < n && !found; i++) found = transition(at(in, i), depth + 1);
	return found ? found : transition(over, depth + 1);
}
static bool on_its_way(bool too_late) {
	if (is_webcontent()) return false;
	id app = get((id)CLS_("UIApplication"), "sharedApplication");
	if (!strcmp(getprogname(), "SpringBoard")) {
		id screen = get(get(app, "windowSceneManager"), "activeDisplayWindowScene");
		id coordinator = get(screen, "layoutStateTransitionCoordinator");
		return getb(coordinator, "isTransitioning") && wait_for(get(coordinator, "transitionContext"), too_late);
	}
	id wins = app_windows(app);
	for (unsigned long i = 0, n = count(wins); i < n; i++) {
		if (is_aux_system_window(at(wins, i))) continue;
		id move = transition(get(at(wins, i), "rootViewController"), 0);
		// (a page that a finger holds is where it is until the finger moves on)
		if (!getb(move, "isInteractive") && wait_for(move, too_late)) return true;
	}
	return false;
}

static void (*g_wake)(void *);
static void *_Atomic g_main_loop;  // once it runs
static _Atomic bool g_asked;
static void answer_after(int64_t ms);
static void answer(void) {
	static double since;  // when this answer began to wait for a page
	if (!atomic_load(&g_asked)) return;
	if (on_its_way(since && ms_now() - since >= ARRIVES)) {
		if (!since) {
			since = ms_now();
			answer_after(ARRIVES + 10);
		}
		return;  // the pass that ends the move comes here again
	}
	since = 0;
	atomic_store(&g_asked, false);
	if (is_webcontent()) dump_web();
	// at the end of a pass Core Animation has drawn: what changes now is drawn at the end of the next one
	else if (dump()) g_wake(atomic_load(&g_main_loop));
}

// With accessibility on, and here it always is, WebKit does not leave a page alone that nobody sees: that of a tab behind
// another one, or of an app in the background. After every commit of a page's layers the app asks the page where it lies
// on the screen. WebKit puts the processes of pages like that to sleep, and the question wakes one; it draws what it had
// put off, commits its layers, and is asked again. With three tabs in Safari this took 2.3 to 2.9 cores for as long as
// the phone ran. Nobody reads where a page is that nobody sees, so it is not asked. (It is when it shows again: that
// starts with a commit.)
//
// Such a page often owes a commit when it goes to sleep, too, and the app then waits for it at 60 frames a second. Its
// display link stops after a few of them; the commit, when it comes, starts it again as every commit does.
static bool is_unseen(id view) {  // a web view whose page nobody sees: its process is not in the foreground
	if (!get(view, "window")) return true;
	return responds(view, "_webProcessState") && getl(view, "_webProcessState") != 1;
}
static id g_committed;  // the web view whose page has committed its layers in this pass; its display link is next
static struct Link { id link, view; int fired; } g_links[32];  // `view` is a weak reference
static struct Link *link_of(id link, bool add) {
	static unsigned next;
	for (size_t i = 0; i < sizeof g_links / sizeof *g_links; i++)
		if (g_links[i].link == link) return &g_links[i];
	if (!add) return NULL;
	struct Link *l = &g_links[next++ % (sizeof g_links / sizeof *g_links)];
	l->link = link;
	return l;
}
static void (*g_commit_complete)(id, SEL), (*g_link_schedule)(id, SEL), (*g_link_fired)(id, SEL, id);
static void commit_complete(id view, SEL s) {
	g_committed = view;
	if (!is_unseen(view)) g_commit_complete(view, s);
}
static void link_schedule(id link, SEL s) {
	struct Link *l = link_of(link, g_committed != nil);
	if (l) l->fired = 0;
	if (g_committed) objc_storeWeak(&l->view, g_committed);
	g_committed = nil;
	g_link_schedule(link, s);
}
static void link_fired(id link, SEL s, id sender) {
	g_link_fired(link, s, sender);
	struct Link *l = link_of(link, false);
	if (!l || ++l->fired < 4) return;  // the first one after a commit lets the page draw, the second marks it as late
	id view = objc_loadWeakRetained(&l->view);
	if (!view) return;
	if (is_unseen(view)) SEND(void, link, "pause")(link, SEL_("pause"));
	objc_release(view);
}
static bool take_over(Class c, SEL s, void *with, void *was) {
	Method m = c ? class_getInstanceMethod(c, s) : NULL;
	if (m) *(IMP *)was = method_setImplementation(m, (IMP)with);
	return m != NULL;
}

// When an app is done with a key. Text comes to it by a shorter way (`insert`) than a key that was pressed before it, and
// must not overtake that. A key for a web page goes to the page's process, and the app hears back when what the key does
// is done. Any other is done with when the app's call returns. (More processes than the one with the field get a key.)
static void (*g_key_event)(id, SEL, id), (*g_page_key)(id, SEL, id, bool);
static bool counts_keys(void) { return atomic_load(&g_bell->keys_of) == (uint32_t)getpid(); }
static void key_event(id app, SEL s, id event) {
	static bool pressed;  // (an app is also told that keys were let go which nobody had pressed)
	bool down = getb(event, "_isKeyDown"), done = pressed && !down && counts_keys() && !is_web(typed_into());
	pressed = down;
	g_key_event(app, s, event);
	if (done) count_up(&g_bell->keys);
}
// A key that is held repeats, and an app that is busy hears late that one was let go: a single Return went on through three
// fields. agent-sim knows, and says so (`let_go`). Phase 1 is the press itself.
static bool (*g_may_repeat)(id, SEL, id, unsigned long);
static bool may_repeat(id app, SEL s, id action, unsigned long phase) {
	return (phase < 2 || unix_ms() >= atomic_load(&g_bell->let_go)) && g_may_repeat(app, s, action, phase);
}
static void page_key(id view, SEL s, id event, bool handled) {
	g_page_key(view, s, event, handled);
	if (counts_keys() && (int)getl(event, "type") == 5) count_up(&g_bell->keys);  // let go (WebEventKeyUp)
}

static void look_after_web_views(void) {  // once WebKit is loaded
	static bool on;
	if (on || !CLS_("WKWebView")) return;
	on = true;
	if (open_bell()) take_over(CLS_("WKContentView"), SEL_("_didHandleKeyEvent:eventWasHandled:"), page_key, &g_page_key);
	take_over(CLS_("WKWebView"), SEL_("_layerTreeCommitComplete"), commit_complete, &g_commit_complete);
	Class link = CLS_("WKDisplayLinkHandler");
	if (link && class_getInstanceMethod(link, SEL_("pause")) &&
		take_over(link, SEL_("schedule"), link_schedule, &g_link_schedule))
		take_over(link, SEL_("displayLinkFired:"), link_fired, &g_link_fired);
}

// The main thread's run loop calls this at the end of each pass, after all else it does there (Core Animation's commit
// too), and as it wakes for the next one. Answers are written at the end of a pass, so they hold all it changed.
#define BEFORE_WAITING (1ul << 5)
#define AFTER_WAITING (1ul << 6)
static void main_thread(void *observer, unsigned long activity, void *info) {
	if (activity == AFTER_WAITING) {
		if (g_main) atomic_fetch_or(&g_main->count, 1);
		return;
	}
	if (g_main) atomic_store(&g_main->count, (atomic_load(&g_main->count) + 2) & ~1u);
	g_committed = nil;
	answer();
	if (g_main && atomic_load(&g_bell->watched) > (uint64_t)unix_ms()) count_up(&g_bell->passes);
}

// The signal is taken on another thread, which wakes the main run loop itself: an idle WebContent process took seconds
// to run work queued for its main thread (its run loop did not wake for the main dispatch queue).
static void (*g_perform)(void *, const void *, void (^)(void));
static const void *g_common_modes;
static void answer_after(int64_t ms) {  // unless it has answered by then
	dispatch_after(dispatch_time(DISPATCH_TIME_NOW, ms * NSEC_PER_MSEC), dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
		if (!atomic_load(&g_asked)) return;
		g_perform(atomic_load(&g_main_loop), g_common_modes, ^{ answer(); });
		g_wake(atomic_load(&g_main_loop));
	});
}
static void asked(void *ctx) {
	atomic_store(&g_asked, true);
	void *loop = atomic_load(&g_main_loop);
	if (!loop) return;  // answered at the end of its first pass
	g_perform(loop, g_common_modes, ^{});
	g_wake(loop);
	answer_after(50);  // a run loop that always has work does not come to the end of a pass
}
static void main_loop_runs(void *ctx) {
	void *(*get_main)(void) = dlsym(RTLD_DEFAULT, "CFRunLoopGetMain");
	void *(*observer)(void *, unsigned long, bool, long, void (*)(void *, unsigned long, void *), void *) =
		dlsym(RTLD_DEFAULT, "CFRunLoopObserverCreate");
	void (*add)(void *, void *, const void *) = dlsym(RTLD_DEFAULT, "CFRunLoopAddObserver");
	const void **common = dlsym(RTLD_DEFAULT, "kCFRunLoopCommonModes");
	g_perform = dlsym(RTLD_DEFAULT, "CFRunLoopPerformBlock");
	g_wake = dlsym(RTLD_DEFAULT, "CFRunLoopWakeUp");
	if (!get_main || !observer || !add || !common || !g_perform || !g_wake) return;
	if (open_bell()) {
		g_main = claim_main();
		uint32_t none = 0;
		Class app = objc_getClass("UIApplication");
		if (take_over(app, SEL_("handleKeyUIEvent:"), key_event, &g_key_event))
			atomic_compare_exchange_strong(&g_bell->keys, &none, 1);
		take_over(app, SEL_("shouldBeginCurrentRepetitionOfRepeatedAction:forPhase:"), may_repeat, &g_may_repeat);
	}
	id center = is_webcontent() ? nil : get((id)CLS_("NSNotificationCenter"), "defaultCenter");
	if (center) SEND(id, center, "addObserverForName:object:queue:usingBlock:", id, id, id, void (^)(id))(center,
		SEL_("addObserverForName:object:queue:usingBlock:"), nsstring("UIKeyboardWillChangeFrameNotification"), nil, nil,
		^(id note) { keyboard_moves(note); });
	g_common_modes = *common;
	add(get_main(), observer(NULL, BEFORE_WAITING | AFTER_WAITING, true, 0x7fffffff, main_thread, NULL), g_common_modes);
	atomic_store(&g_main_loop, get_main());
}

// SIGUSR2's default action ends the process, and until the source is registered (another thread does it) the signal is
// ignored: the CLI signals only processes that have this file.
static void ready(void *ctx) {
	char name[32];
	snprintf(name, sizeof name, "hooked-%d", getpid());
	write_file(name, "1", 1);
}
static void start(void) {
	const char *h = getenv("CFFIXED_USER_HOME");
	if (!h || !*h) h = getenv("HOME");
	if (!h) return;
	snprintf(dir, sizeof dir, "%s", h);
	char *c = strstr(dir, "/Containers/");  // an app's home is its container below the device's data directory
	if (c) *c = 0;
	strncat(dir, "/tmp/agent-sim", sizeof dir - strlen(dir) - 1);
	mkdir(dir, 0755);
	signal(SIGUSR2, SIG_IGN);
	dispatch_source_t s = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGUSR2, 0,
		dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0));
	dispatch_source_set_event_handler_f(s, asked);
	dispatch_source_set_registration_handler_f(s, ready);
	dispatch_resume(s);
	// not before: this runs while the process is being loaded, before CoreFoundation is set up
	dispatch_async_f(dispatch_get_main_queue(), NULL, main_loop_runs);
}

static bool g_all_added;  // the libraries the process started with
static void added(const struct mach_header *mh, intptr_t slide) {
	static bool on;
	if (g_all_added) look_after_web_views();
	if (on) return;
	if (is_webcontent()) {
		Class c = objc_getClass("WKAccessibilityWebPageObject");
		Method m = c ? class_getInstanceMethod(c, SEL_("init")) : NULL;
		if (!m) return;
		Method d = class_getInstanceMethod(c, SEL_("dealloc"));
		if (!d) return;
		g_page_init = method_setImplementation(m, (IMP)page_init);
		g_page_dealloc = method_setImplementation(d, (IMP)page_dealloc);
		on = true;
		start();
	} else if (objc_getClass("UIApplication")) {
		on = true;
		start();
	}
}
__attribute__((constructor)) static void init(void) {
	// a process that is not an app or WebContent never answers; one that is answers once start() has run
	signal(SIGUSR2, SIG_IGN);
	_dyld_register_func_for_add_image(added);
	g_all_added = true;
	look_after_web_views();
}
