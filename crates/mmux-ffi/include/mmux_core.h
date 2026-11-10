/*
 * mmux_core.h — hand-written C ABI of mmux-core for the Swift app (docs/ffi-api.md).
 *
 * Why a hand-written C ABI and not UniFFI: UniFFI is MPL-2.0 (file copyleft), which
 * THIRD_PARTY.md does not allow. This header is the whole contract; the Swift package
 * `MmuxCore` (crates/mmux-ffi/swift) wraps it in a typed Swift API.
 *
 * Conventions
 *  - Every `char *` passed IN is NUL-terminated UTF-8, borrowed for the call only.
 *  - Every `char *` returned OUT (return value or `*_out`) is owned by the caller and
 *    must be freed with mmux_string_free(). NULL means "none".
 *  - MmuxBytes returned OUT must be freed with mmux_bytes_free().
 *  - Callback strings are borrowed for the duration of the callback only (copy them).
 *  - Callbacks run on Rust threads (never the main thread). They must not block for
 *    long; hop to the main queue. They MAY call back into the core (re-entrancy safe).
 *  - Functions are thread-safe unless noted.
 *  - Status codes: 0 = ok, negative = error (see MMUX_ERR_*).
 */
#ifndef MMUX_CORE_H
#define MMUX_CORE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define MMUX_FFI_VERSION 1

/* ---------------------------------------------------------------- status codes */
#define MMUX_OK 0
#define MMUX_ERR_INVALID_ARG -1 /* NULL pointer, bad UTF-8, bad JSON */
#define MMUX_ERR_SHUTDOWN -2    /* core already shut down */
#define MMUX_ERR_NOT_FOUND -3   /* unknown pane / window / request id */
#define MMUX_ERR_INTERNAL -4

/* ---------------------------------------------------------------- memory */
typedef struct MmuxBytes {
    uint8_t *ptr;
    size_t len;
    size_t cap; /* private; pass back unchanged to mmux_bytes_free */
} MmuxBytes;

void mmux_string_free(char *s);
void mmux_bytes_free(MmuxBytes b);

/* Static string, do not free. e.g. "0.1.0 (ffi 1)". */
const char *mmux_core_version(void);

/* ---------------------------------------------------------------- logging (docs/logging.md) */
/* Install the app's logger (call once, before mmux_core_new): JSON lines in <logs_dir>/app.jsonl
 * (NULL = ~/.local/state/mmux/logs), rotated 10 MB x 5, redacted; panic hook; filter $MMUX_LOG
 * (default info). 0 = ok, MMUX_ERR_INVALID_ARG = already installed. */
int32_t mmux_log_init(const char *logs_dir);
/* One record from Swift. level: 0 trace, 1 debug, 2 info, 3 warn, 4 error. category: "launch", "connect", ... */
void mmux_log(int32_t level, const char *category, const char *msg);
/* Change the log filter at runtime (EnvFilter syntax: "debug", "info,mmux_ffi=trace"). Returns the
 * previous filter (free it); NULL + *err_out on a bad filter. filter NULL/"" = return the current one. */
char *mmux_log_set_filter(const char *filter, char **err_out);

/* ---------------------------------------------------------------- observer */
/*
 * on_state(diff_json)            StateDiff JSON: {"seq":N,"full":bool,"changed":{"<section>":<json>,...}}
 *                                sections are ViewModel fields (windows, sidebar, status, which_key,
 *                                palette, inspector, toasts, driving, connect, theme, host_colors,
 *                                focus, mode). First call has full=true.
 * on_pane_frame(pane, frame)     pane = "<HOST_ULID>/<PANE_ULID>", frame = PaneFrame JSON (ffi-api.md §PaneFrame).
 *                                Coalesced: at most display rate (<=120 Hz) per pane.
 * on_ctl_request(id, req)        CtlUiRequest JSON; the app must answer with mmux_core_ctl_reply(id, ...).
 * on_toast(toast)                ToastView JSON {"id":N,"text":"...","level":"info|warn|error"} (also in state).
 * on_open_url(url)               open in the default browser (NSWorkspace).
 * release(ctx)                   called exactly once, after the last callback, from mmux_core_free().
 */
typedef struct MmuxObserver {
    void *ctx;
    void (*on_state)(void *ctx, const char *diff_json);
    void (*on_pane_frame)(void *ctx, const char *pane_ref, const char *frame_json);
    void (*on_ctl_request)(void *ctx, uint64_t request_id, const char *request_json);
    void (*on_toast)(void *ctx, const char *toast_json);
    void (*on_open_url)(void *ctx, const char *url);
    void (*release)(void *ctx);
} MmuxObserver;

/* ---------------------------------------------------------------- lifecycle */
typedef struct MmuxCore MmuxCore;

/*
 * config_dir: dir holding config.toml (MMUX_CONFIG env overrides the file path).
 * data_dir:   ~/Library/Application Support/mmux (journal, ctl.sock, ctl.log).
 * mode_json:  {"mode":"live"} | {"mode":"fixture","path":"/abs/fixtures/three-hosts.json"}
 *             optional extra keys: "ctl_socket": "/path" (override), "ctl": false (disable socket).
 * Returns NULL on error and sets *error_out (may be NULL) to a message.
 * Emits the first on_state (full) before returning.
 */
MmuxCore *mmux_core_new(const char *config_dir, const char *data_dir, const char *mode_json,
                        MmuxObserver observer, char **error_out);

/* Stop the runtime, flush the app journal, close the ctl socket. Idempotent. No callbacks after it returns. */
void mmux_core_shutdown(MmuxCore *core);

/* Shutdown (if needed), call observer.release, free. `core` is invalid afterwards. */
void mmux_core_free(MmuxCore *core);

/* ---------------------------------------------------------------- intents */
/* Intent JSON (mmux_model::Intent, tag "intent"): {"intent":"command","text":"split right"}, ... */
int32_t mmux_core_dispatch(MmuxCore *core, const char *intent_json, char **error_out);
/* Shortcut for {"intent":"command","text":...}. */
int32_t mmux_core_command(MmuxCore *core, const char *command_text);

/* ---------------------------------------------------------------- keyboard */
#define MMUX_MOD_CTRL 1u
#define MMUX_MOD_ALT 2u
#define MMUX_MOD_SHIFT 4u
#define MMUX_MOD_CMD 8u

typedef struct MmuxKeyEvent {
    uint16_t keycode;    /* macOS virtual keycode (kVK_*) */
    const char *chars;   /* charactersIgnoringModifiers (may be "" or NULL) */
    const char *text;    /* characters (with modifiers / IME result), may be NULL */
    uint8_t mods;        /* MMUX_MOD_* */
    bool is_repeat;
    bool is_release;     /* key up (only sent to panes with kitty release reporting) */
    bool synthetic;      /* true for ctl-synthesized events (does not stop a driving agent) */
} MmuxKeyEvent;

#define MMUX_KEY_CONSUMED 0    /* mmux ran a binding (or cancelled a sequence) */
#define MMUX_KEY_PASSTHROUGH 1 /* encoded in Rust (libghostty-vt) and sent to the focused pane */
#define MMUX_KEY_PENDING 2     /* prefix pending; which-key shows after the delay */
#define MMUX_KEY_IGNORED 3     /* nothing to do (e.g. no focused pane) */

/* Returns MMUX_KEY_* (>= 0) or MMUX_ERR_* (< 0). */
int32_t mmux_core_key_event(MmuxCore *core, const MmuxKeyEvent *ev);

/* Paste text into a pane (bracketed if the pane enabled it). pane_ref NULL = focused pane. */
int32_t mmux_core_paste(MmuxCore *core, const char *pane_ref, const char *text);

/* ---------------------------------------------------------------- mouse */
#define MMUX_MOUSE_DOWN 0
#define MMUX_MOUSE_UP 1
#define MMUX_MOUSE_MOVE 2
#define MMUX_MOUSE_DRAG 3
#define MMUX_MOUSE_SCROLL 4

#define MMUX_BUTTON_NONE 0
#define MMUX_BUTTON_LEFT 1
#define MMUX_BUTTON_RIGHT 2
#define MMUX_BUTTON_MIDDLE 3

typedef struct MmuxMouseEvent {
    uint64_t window;
    double x, y;          /* points from the window's top-left */
    int32_t kind;         /* MMUX_MOUSE_* */
    int32_t button;       /* MMUX_BUTTON_* */
    uint8_t mods;         /* MMUX_MOD_* */
    uint8_t click_count;  /* 1, 2 (double), 3 */
    double dx, dy;        /* scroll deltas (points if precise, else lines) */
    bool precise;         /* trackpad / precise scrolling */
    bool synthetic;       /* ctl-synthesized (does not stop a driving agent) */
    const char *element;  /* optional element id hint from Swift (NULL = core hit-tests) */
} MmuxMouseEvent;

/* Core hit-tests (element tree), focuses / drags splits / encodes mouse reports for the pane. */
int32_t mmux_core_mouse_event(MmuxCore *core, const MmuxMouseEvent *ev);

/* ---------------------------------------------------------------- geometry */
/* Window content size in points, cell size in points, backing scale. Creates the window if new. */
void mmux_core_viewport(MmuxCore *core, uint64_t window, double w, double h, double cell_w, double cell_h,
                        double scale);
/* After a layout pass: [{"id":"insp.tab:diff","rect":{"x":0,"y":0,"w":10,"h":10}},...] */
int32_t mmux_core_frames(MmuxCore *core, uint64_t window, const char *frames_json);
/* Ask for a full (all rows) PaneFrame for a pane, e.g. after its view was recreated. NULL = all panes. */
void mmux_core_request_full_frame(MmuxCore *core, const char *pane_ref);

/* ---------------------------------------------------------------- reads */
/* Full ViewModel JSON. */
char *mmux_core_view_json(MmuxCore *core);
/* readstate JSON, optionally narrowed by a dotted path ("workspaces.1.tabs"); NULL path = all. */
char *mmux_core_state_json(MmuxCore *core, const char *path);
/* Text of a pane's core-owned mouse selection (PaneFrame.selection), for copy; NULL = no selection. */
char *mmux_core_selection_text(MmuxCore *core, const char *pane_ref);
/* Element tree JSON for a window. */
char *mmux_core_tree_json(MmuxCore *core, uint64_t window);
/* Path of the ctl socket ("" when disabled). */
char *mmux_core_ctl_socket_path(MmuxCore *core);

/* ---------------------------------------------------------------- mmux:// scheme */
/*
 * Blocking (call from the WKURLSchemeHandler's thread, not main). url = "mmux://<host>/<path>".
 * Returns an HTTP-like status (200, 404, 502, ...); fills *body_out and *mime_out (free both).
 */
int32_t mmux_core_scheme_fetch(MmuxCore *core, const char *url, MmuxBytes *body_out, char **mime_out);

/* ---------------------------------------------------------------- ctl */
/* Answer an on_ctl_request. result_json: {"ok":true,...} or {"ok":false,"error":"..."} (ffi-api.md §ctl). */
int32_t mmux_core_ctl_reply(MmuxCore *core, uint64_t request_id, const char *result_json);

/* ---------------------------------------------------------------- herdr (docs/ffi-api.md §8) */
/*
 * herdr-app themes / layouts / JS mods, drawn by the app from a display list. One engine per core, on its own
 * "herdr" thread. Return codes: MMUX_OK, MMUX_ERR_INVALID_ARG (bad argument or engine error, *err_out set),
 * MMUX_ERR_SHUTDOWN, MMUX_ERR_NOT_FOUND (engine not running), MMUX_ERR_INTERNAL. Strings out: mmux_string_free.
 */
/* Text measurement (CoreText in the app), called on the herdr thread. max_w < 0 = no wrap width. */
typedef void (*MmuxHerdrMeasureFn)(void *ctx, const char *text, const char *family, float size, uint16_t weight,
                                   bool italic, float max_w, float *out_w, float *out_h);
/* options_json (NULL = {}): {"home": dir, "layout": name|"off", "theme": name, "clock_ms": fixed host time for
 * UI tests, "seed": write shipped defaults first (default true)}. measure NULL = fixed-advance measurer. */
int32_t mmux_herdr_start(MmuxCore *core, const char *options_json, MmuxHerdrMeasureFn measure, void *measure_ctx,
                         char **err_out);
int32_t mmux_herdr_stop(MmuxCore *core);
/* name NULL or "off" = mmux's own UI. */
int32_t mmux_herdr_set_layout(MmuxCore *core, const char *name, char **err_out);
int32_t mmux_herdr_set_theme(MmuxCore *core, const char *name, char **err_out);
int32_t mmux_herdr_reload(MmuxCore *core, char **err_out);
/* One Input ({"t":"mouse_down","v":{...}}) → effects JSON array ([{"t":"clipboard","v":"text"}, ...]). Blocks until
 * the engine ran it. NULL = bad JSON / not running. */
char *mmux_herdr_input(MmuxCore *core, const char *input_json);
/* One frame: {layout, items, svgs, drag_regions, cursor, traffic_lights, next_wake_ms, effects, diags, focus}.
 * Waits ≤ 50 ms; NULL = not running or no frame in time (the late frame's effects/diags come with the next call). */
char *mmux_herdr_frame(MmuxCore *core, uint64_t now_ms);
/* {running, home, layout, theme, diags} */
char *mmux_herdr_state(MmuxCore *core);
/* The next frame re-sends every svg's paths (the app dropped its svg table). */
void mmux_herdr_resend_svgs(MmuxCore *core);

#ifdef __cplusplus
}
#endif
#endif /* MMUX_CORE_H */
