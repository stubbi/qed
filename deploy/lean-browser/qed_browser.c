// QED's C entry points into Lean in the browser (docs/decisions/0060-lean-in-the-browser.md).
//
// `build.sh` copies this file into Lean's source tree; the patched `stdlib.make` compiles it into
// `qedlean.js`. JavaScript calls `qed_init` once and then `qed_check` per check, with UTF-8
// strings in and out; each answer is freed with `qed_free`. `QedBrowser.lean` does the work.
#include <lean/lean.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef __EMSCRIPTEN__
#include <emscripten.h>
#endif

// src/initialize/init.cpp
extern void lean_initialize(void);
// the library `QedBrowser`, compiled from QedBrowser.lean
extern lean_object * initialize_QedBrowser(uint8_t builtin);
extern lean_object * qed_browser_boot(lean_object * search_path);
extern lean_object * qed_browser_check(lean_object * env, lean_object * request);
// the sequential task manager of the build without threads (patches/0004), if linked
extern unsigned lean_qed_task_stats(unsigned * run) __attribute__((weak));

static lean_object * g_env = NULL;

static char * copy(char const * s) {
    size_t n = strlen(s) + 1;
    char * out = malloc(n);
    if (out) memcpy(out, s, n);
    return out;
}

// The string an `IO String` returned, or a JSON error naming the exception.
static char * answer(lean_object * res) {
    char * out;
    if (lean_io_result_is_ok(res)) {
        out = copy(lean_string_cstr(lean_io_result_get_value(res)));
    } else {
        lean_io_result_show_error(res);
        out = copy("{\"error\":\"exception\",\"text\":\"Lean stopped with an error; see the console.\"}");
    }
    lean_dec_ref(res);
    return out;
}

static double now_ms(void) {
#ifdef __EMSCRIPTEN__
    return emscripten_get_now();
#else
    return 0;
#endif
}

// Start the runtime, then import what a file without a header imports from the `.olean` files
// on `search_path`. `workers` is the size of the task manager's pool; the build without threads
// ignores it. Under Node.js the real file system is mounted at /home and /tmp, as `lean.js`
// does, so that a bench can read the library where the build left it.
char * qed_init(char const * search_path, unsigned workers) {
#ifdef __EMSCRIPTEN__
    EM_ASM(
        if (typeof process !== "undefined" && process.release && process.release.name === "node") {
            FS.mkdirTree("/home"); FS.mkdirTree("/tmp");
            FS.mount(NODEFS, { root: "/home" }, "/home");
            FS.mount(NODEFS, { root: "/tmp" }, "/tmp");
        }
    );
#endif
    if (g_env) return copy("{\"error\":\"booted\"}");
    double t0 = now_ms();
    lean_initialize();
    lean_set_panic_messages(false);
    lean_object * res = initialize_QedBrowser(1);
    lean_set_panic_messages(true);
    lean_io_mark_end_initialization();
    if (!lean_io_result_is_ok(res)) return answer(res);
    lean_dec_ref(res);
    lean_init_task_manager_using(workers);
    double t1 = now_ms();
    res = qed_browser_boot(lean_mk_string(search_path));
    if (!lean_io_result_is_ok(res)) return answer(res);
    g_env = lean_io_result_get_value(res);
    lean_inc(g_env);
    lean_dec_ref(res);
    double t2 = now_ms();
    char buf[200];
    snprintf(buf, sizeof buf, "{\"initMs\":%.1f,\"importMs\":%.1f}", t1 - t0, t2 - t1);
    return copy(buf);
}

// Check one course file: `request` is the JSON `QedBrowser.Request`.
char * qed_check(char const * request) {
    if (!g_env) return copy("{\"error\":\"not booted\"}");
    lean_inc(g_env);
    return answer(qed_browser_check(g_env, lean_mk_string(request)));
}

// What the task manager has queued and run so far, as JSON.
char * qed_tasks(void) {
    char buf[100];
    unsigned run = 0, queued = 0;
    if (lean_qed_task_stats) queued = lean_qed_task_stats(&run);
    snprintf(buf, sizeof buf, "{\"queued\":%u,\"run\":%u}", queued, run);
    return copy(buf);
}

void qed_free(char * s) {
    free(s);
}
