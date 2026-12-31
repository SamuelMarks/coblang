/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
/**
 * @file c_ffi_coverage_harness.c
 * @brief Deterministic C17 `llvm-cov` harness exercising 100% of functions, lines, and branches
 * in `crates/coblang-rt-abi/include/libcob.h` and `tools/scaffold-driver/src/sigterm_shim_core.c`.
 */

#ifndef _WIN32
#define _DARWIN_C_SOURCE
#define _GNU_SOURCE
#include <unistd.h>
#else
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#endif

#define COBLANG_RT_STATIC 1
#include "libcob.h"

#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/** @brief Count of `cob_runtime_hint_msg` invocations observed by the harness. */
static int g_hint_calls = 0;

/** @brief Saved non-local jump environment pointer passed to `cob_enter_exception_check`. */
static void *g_saved_jmp_env = NULL;

/** @brief Saved non-local jump callback passed to `cob_enter_exception_check`. */
static void (*g_saved_jmp_fn)(void *, int) = NULL;

/** @brief Non-zero when `cob_call_checked_inner` should trigger the non-local exception jump. */
static int g_trigger_jmp = 0;

/** @brief Last argument count observed by `cob_call_c_host`. */
static int g_last_host_argc = -1;

/** @brief Last argument count observed by `cob_call_entry_vec`. */
static int g_last_entry_argc = -1;

/** @brief Last exit status intercepted from `_exit(...)` inside `__coblang_sigterm_handler`. */
static int g_trapped_exit_code = 0;

/** @brief Total byte count written through `__COB_STDERR_WRITE` by `__coblang_sigterm_handler`. */
static size_t g_captured_stderr_bytes = 0;

/** @brief Mock value returned by `harness_getenv` for `"COB_STACKTRACE"`. */
static const char *g_mock_cob_stacktrace = NULL;

/** @brief Mock value returned by `harness_getenv` for `"COB_SIGNAL_REGIME"`. */
static const char *g_mock_cob_signal_regime = NULL;

/** @brief Count of `signal(SIGTERM, ...)` registrations intercepted by `harness_signal`. */
static int g_signal_installs = 0;

/** @brief Non-zero when `coblang_rt_m13_debug_prepare` symbol resolution should succeed. */
static int g_resolve_real_dbg_fn = 0;

/** @brief Count of delegated `harness_real_dbg_prep` calls. */
static int g_real_dbg_calls = 0;

/**
 * @brief Stub for `cob_runtime_hint_msg` recording formatted hint delivery.
 * @param msg NUL-terminated formatted hint message.
 */
void cob_runtime_hint_msg(const char *msg) {
    g_hint_calls += (msg[0] != '\0');
}

/**
 * @brief Stub for `cob_enter_exception_check` saving `jmp_env` and `jmp_fn`.
 * @param jmp_env Opaque `jmp_buf` / `sigjmp_buf` pointer.
 * @param jmp_fn Non-local jump bridge function pointer.
 */
void cob_enter_exception_check(void *jmp_env, void (*jmp_fn)(void *, int)) {
    g_saved_jmp_env = jmp_env;
    g_saved_jmp_fn = jmp_fn;
}

/**
 * @brief Stub for `cob_call_checked_inner` either returning `7` or invoking `g_saved_jmp_fn`.
 * @param name Target entry name.
 * @param argc Argument count.
 * @param argv Argument pointer array.
 * @return `7` when `g_trigger_jmp == 0` (does not return when `g_trigger_jmp != 0`).
 */
int cob_call_checked_inner(const char *name, int argc, void *const *argv) {
    (void)name;
    (void)argc;
    (void)argv;
    if (g_trigger_jmp) {
        g_saved_jmp_fn(g_saved_jmp_env, 99);
    }
    return 7;
}

/**
 * @brief Stub for `cob_finish_exception_check` forwarding `call_rc + 10`.
 * @param call_rc Inner call status code.
 * @return `call_rc + 10`.
 */
int cob_finish_exception_check(int call_rc) {
    return call_rc + 10;
}

/**
 * @brief Stub for `cob_leave_exception_check` forwarding `jmp_code + 100`.
 * @param jmp_code Non-zero non-local jump status code.
 * @return `jmp_code + 100`.
 */
int cob_leave_exception_check(int jmp_code) {
    return jmp_code + 100;
}

#if defined(_WIN32)
/**
 * @brief Windows stub for `cob_call_with_exception_check_win32`.
 * @param name Target entry name.
 * @param argc Argument count.
 * @param argv Argument pointer array.
 * @return `argc + 17`.
 */
int cob_call_with_exception_check_win32(const char *name, int argc, void *const *argv) {
    (void)name;
    (void)argv;
    return argc + 17;
}
#endif

/**
 * @brief Stub for `cob_call_c_host` recording the clamped `argc`.
 * @param name Target entry name.
 * @param argc Clamped argument count (`0..64`).
 * @param argv Packed argument vector.
 * @return Clamped `argc`.
 */
int cob_call_c_host(const char *name, int argc, void *const *argv) {
    (void)name;
    (void)argv;
    g_last_host_argc = argc;
    return argc;
}

/**
 * @brief Stub for `cob_call_entry_vec` recording the clamped `argc`.
 * @param func Target entry pointer.
 * @param argc Clamped argument count (`0..64`).
 * @param argv Packed `uintptr_t` argument vector.
 * @return Clamped `argc`.
 */
int cob_call_entry_vec(const void *func, int argc, const uintptr_t *argv) {
    (void)func;
    (void)argv;
    g_last_entry_argc = argc;
    return argc;
}

/**
 * @brief Captures stderr bytes emitted by `__coblang_sigterm_handler` without writing to fd 2.
 * @param buf Output buffer pointer.
 * @param len Number of bytes emitted.
 */
static void harness_capture_stderr(const char *buf, size_t len) {
    (void)buf;
    g_captured_stderr_bytes += len;
}

/**
 * @brief Records the `_exit(code)` status requested by `__coblang_sigterm_handler` without terminating.
 * @param code Process exit code (`128 + sig`).
 */
static void harness_record_exit(int code) {
    g_trapped_exit_code = code;
}

/**
 * @brief Deterministic environment lookup mock for `COB_STACKTRACE` and `COB_SIGNAL_REGIME`.
 * @param name Environment variable name queried by `sigterm_shim_core.c`.
 * @return Configured mock value string or `NULL`.
 */
static const char *harness_getenv(const char *name) {
    return name[5] == 'T' ? g_mock_cob_stacktrace : g_mock_cob_signal_regime;
}

/**
 * @brief Intercepts `signal(sig, fn)` calls inside `__coblang_sigterm_init`.
 * @param sig Signal number (`SIGTERM`).
 * @param handler Signal callback pointer.
 */
static void harness_signal(int sig, void (*handler)(int)) {
    (void)sig;
    (void)handler;
    g_signal_installs += 1;
}

/**
 * @brief Delegated runtime target resolved by `coblang_rt_m13_debug_prepare`.
 * @param di `DEBUG-ITEM` buffer pointer.
 * @param dil Byte length of `di`.
 * @param ln 1-based COBOL source line number.
 * @param nm `<module>\t<file>` metadata bytes.
 * @param nml Byte length of `nm`.
 * @param op Debug opcode.
 * @param s1 First subscript index.
 * @param s2 Second subscript index.
 * @param s3 Third subscript index.
 * @param ct `<proc>\t<verb>` metadata bytes.
 * @param ctl Byte length of `ct`.
 * @return Constant sentinel `77`.
 */
static int32_t harness_real_dbg_prep(
    uint8_t *di,
    size_t dil,
    int32_t ln,
    const uint8_t *nm,
    size_t nml,
    int32_t op,
    int64_t s1,
    int64_t s2,
    int64_t s3,
    const uint8_t *ct,
    size_t ctl
) {
    (void)di;
    (void)dil;
    (void)ln;
    (void)nm;
    (void)nml;
    (void)op;
    (void)s1;
    (void)s2;
    (void)s3;
    (void)ct;
    (void)ctl;
    g_real_dbg_calls += 1;
    return 77;
}

#if defined(_WIN32)
/** @brief Mock `__argc` value read by `__coblang_sigterm_init` on Windows. */
static int g_win_mock_argc = 0;
/** @brief Mock `__argv` pointer read by `__coblang_sigterm_init` on Windows. */
static char **g_win_mock_argv = NULL;
/** @brief Poll counter controlling when `harness_win_delete_file` reports `_coblang_sigterm.req` deleted. */
static int g_win_delete_countdown = 0;
/** @brief Toggle controlling whether `harness_win_create_thread` returns a non-null `HANDLE`. */
static int g_win_thread_nonnull = 0;

/**
 * @brief Stub for Win32 `Sleep` avoiding wall-clock delay in `__coblang_sigterm_watch_thread`.
 * @param ms Sleep duration in milliseconds.
 */
static void harness_win_sleep(DWORD ms) {
    (void)ms;
}

/**
 * @brief Stub for Win32 `DeleteFileA` returning `TRUE` once `g_win_delete_countdown` reaches zero.
 * @param path File path to delete.
 * @return `TRUE` when countdown expires, `FALSE` otherwise.
 */
static BOOL harness_win_delete_file(LPCSTR path) {
    (void)path;
    if (g_win_delete_countdown > 0) {
        g_win_delete_countdown -= 1;
        return FALSE;
    }
    return TRUE;
}

/**
 * @brief Stub for Win32 `SetConsoleCtrlHandler`.
 * @param routine Console control callback.
 * @param add Registration flag.
 * @return `TRUE`.
 */
static BOOL harness_win_set_ctrl(PHANDLER_ROUTINE routine, BOOL add) {
    (void)routine;
    (void)add;
    return TRUE;
}

/**
 * @brief Stub for Win32 `CreateThread` returning either `NULL` or a synthetic handle.
 * @param attrs Security attributes.
 * @param stack Stack size.
 * @param start Thread start routine.
 * @param param Thread argument.
 * @param flags Creation flags.
 * @param tid Thread ID output pointer.
 * @return Synthetic `HANDLE` or `NULL`.
 */
static HANDLE harness_win_create_thread(
    LPSECURITY_ATTRIBUTES attrs,
    SIZE_T stack,
    LPTHREAD_START_ROUTINE start,
    LPVOID param,
    DWORD flags,
    LPDWORD tid
) {
    (void)attrs;
    (void)stack;
    (void)start;
    (void)param;
    (void)flags;
    (void)tid;
    return g_win_thread_nonnull ? (HANDLE)(uintptr_t)1 : NULL;
}

/**
 * @brief Stub for Win32 `CloseHandle`.
 * @param h Handle to close.
 * @return `TRUE`.
 */
static BOOL harness_win_close_handle(HANDLE h) {
    (void)h;
    return TRUE;
}

/**
 * @brief Stub for Win32 `GetModuleHandleA` controlled by `g_resolve_real_dbg_fn`.
 * @param mod_name Module DLL name.
 * @return Non-null synthetic `HMODULE` when `g_resolve_real_dbg_fn != 0`, else `NULL`.
 */
static HMODULE harness_win_get_module(LPCSTR mod_name) {
    (void)mod_name;
    return g_resolve_real_dbg_fn ? (HMODULE)(uintptr_t)1 : NULL;
}

/**
 * @brief Stub for Win32 `GetProcAddress` returning `harness_real_dbg_prep`.
 * @param hmod Module handle.
 * @param proc_name Symbol name.
 * @return Function address of `harness_real_dbg_prep`.
 */
static FARPROC harness_win_get_proc(HMODULE hmod, LPCSTR proc_name) {
    FARPROC fp = NULL;
    int32_t (*target)(
        uint8_t *, size_t, int32_t, const uint8_t *, size_t,
        int32_t, int64_t, int64_t, int64_t, const uint8_t *, size_t
    ) = &harness_real_dbg_prep;
    (void)hmod;
    (void)proc_name;
    memcpy(&fp, &target, sizeof(fp));
    return fp;
}
#elif defined(__APPLE__)
/** @brief Mock `int *` returned by `harness_ns_get_argc` on macOS. */
static int *g_apple_argc_ptr = NULL;
/** @brief Mock `char ***` returned by `harness_ns_get_argv` on macOS. */
static char ***g_apple_argv_ptr = NULL;

/**
 * @brief Deterministic `_NSGetArgc` replacement covering null and `>= 16` `argc` branches.
 * @return Configured `g_apple_argc_ptr`.
 */
static int *harness_ns_get_argc(void) {
    return g_apple_argc_ptr;
}

/**
 * @brief Deterministic `_NSGetArgv` replacement covering null `*p_argv` and null `argv[i]` branches.
 * @return Configured `g_apple_argv_ptr`.
 */
static char ***harness_ns_get_argv(void) {
    return g_apple_argv_ptr;
}

/**
 * @brief Deterministic `dlsym` replacement returning `NULL` or `harness_real_dbg_prep`.
 * @param handle Dynamic symbol lookup handle (`RTLD_NEXT`).
 * @param symbol Requested symbol name.
 * @return `NULL` when `g_resolve_real_dbg_fn == 0`, otherwise `&harness_real_dbg_prep`.
 */
static void *harness_dlsym(void *handle, const char *symbol) {
    (void)handle;
    (void)symbol;
    void *fn_ptr = NULL;
    if (g_resolve_real_dbg_fn) {
        int32_t (*target)(
            uint8_t *, size_t, int32_t, const uint8_t *, size_t,
            int32_t, int64_t, int64_t, int64_t, const uint8_t *, size_t
        ) = &harness_real_dbg_prep;
        memcpy(&fn_ptr, &target, sizeof(fn_ptr));
    }
    return fn_ptr;
}
#else
/** @brief Mock file descriptor returned by `harness_open` on Linux/POSIX (`-1` or `3`). */
static int g_posix_mock_fd = -1;
/** @brief Mock byte count returned by `harness_read` on Linux/POSIX (`<= 0` or payload length). */
static ssize_t g_posix_mock_read_len = 0;
/** @brief Mock `/proc/self/cmdline` NUL-separated payload buffer. */
static char g_posix_mock_cmdline[512];

/**
 * @brief Deterministic `open` replacement for `/proc/self/cmdline`.
 * @param path Pathname ignored in mock.
 * @param flags Open flags ignored in mock.
 * @return `g_posix_mock_fd`.
 */
static int harness_open(const char *path, int flags) {
    (void)path;
    (void)flags;
    return g_posix_mock_fd;
}

/**
 * @brief Deterministic `read` replacement copying `g_posix_mock_cmdline` when `g_posix_mock_read_len > 0`.
 * @param fd Mock descriptor.
 * @param buf Destination buffer.
 * @param count Maximum bytes requested.
 * @return `g_posix_mock_read_len`.
 */
static ssize_t harness_read(int fd, void *buf, size_t count) {
    (void)fd;
    (void)count;
    if (g_posix_mock_read_len > 0) {
        memcpy(buf, g_posix_mock_cmdline, (size_t)g_posix_mock_read_len);
    }
    return g_posix_mock_read_len;
}

/**
 * @brief Deterministic `close` replacement for `/proc/self/cmdline`.
 * @param fd Mock descriptor.
 * @return `0`.
 */
static int harness_close(int fd) {
    (void)fd;
    return 0;
}

/**
 * @brief Deterministic `dlsym` replacement returning `NULL` or `harness_real_dbg_prep`.
 * @param handle Dynamic symbol lookup handle (`RTLD_NEXT`).
 * @param symbol Requested symbol name.
 * @return `NULL` when `g_resolve_real_dbg_fn == 0`, otherwise `&harness_real_dbg_prep`.
 */
static void *harness_dlsym(void *handle, const char *symbol) {
    (void)handle;
    (void)symbol;
    void *fn_ptr = NULL;
    if (g_resolve_real_dbg_fn) {
        int32_t (*target)(
            uint8_t *, size_t, int32_t, const uint8_t *, size_t,
            int32_t, int64_t, int64_t, int64_t, const uint8_t *, size_t
        ) = &harness_real_dbg_prep;
        memcpy(&fn_ptr, &target, sizeof(fn_ptr));
    }
    return fn_ptr;
}
#endif

#define __COBLANG_EXTRA_CA_ENTRIES {"other.cob", 10}, {"prog.cob", 42},
#include "sigterm_shim_prefix.c"
#undef __COB_STDERR_WRITE
#define __COB_STDERR_WRITE(buf, len) harness_capture_stderr((buf), (size_t)(len))
#define _exit(code) harness_record_exit((code))
#define getenv(name) harness_getenv((name))
#define signal(sig, fn) harness_signal((sig), (fn))
#if defined(_WIN32)
#undef __argc
#undef __argv
#define __argc g_win_mock_argc
#define __argv g_win_mock_argv
#define Sleep(ms) harness_win_sleep((ms))
#define DeleteFileA(p) harness_win_delete_file((p))
#define SetConsoleCtrlHandler(r, a) harness_win_set_ctrl((r), (a))
#define CreateThread(a, s, st, p, f, t) harness_win_create_thread((a), (s), (st), (p), (f), (t))
#define CloseHandle(h) harness_win_close_handle((h))
#define GetModuleHandleA(m) harness_win_get_module((m))
#define GetProcAddress(h, n) harness_win_get_proc((h), (n))
#elif defined(__APPLE__)
#define _NSGetArgc() harness_ns_get_argc()
#define _NSGetArgv() harness_ns_get_argv()
#define dlsym(h, s) harness_dlsym((h), (s))
#else
#define open(p, f) harness_open((p), (f))
#define read(fd, b, c) harness_read((fd), (b), (c))
#define close(fd) harness_close((fd))
#define dlsym(h, s) harness_dlsym((h), (s))
#endif

#include "sigterm_shim_core.c"

#undef _exit
#undef getenv
#undef signal
#if defined(_WIN32)
#undef Sleep
#undef DeleteFileA
#undef SetConsoleCtrlHandler
#undef CreateThread
#undef CloseHandle
#undef GetModuleHandleA
#undef GetProcAddress
#elif defined(__APPLE__)
#undef _NSGetArgc
#undef _NSGetArgv
#undef dlsym
#else
#undef open
#undef read
#undef close
#undef dlsym
#endif

#define A8(x) (x), (x), (x), (x), (x), (x), (x), (x)
#define A65(x) A8(x), A8(x), A8(x), A8(x), A8(x), A8(x), A8(x), A8(x), (x)

/**
 * @brief Exercises 100% of active `__COB_INLINE_API` helpers in `libcob.h`.
 * @return `0` when all inline helper return values match expectations, non-zero otherwise.
 */
static int exercise_libcob_inline_helpers(void) {
    int failures = 0;
    int arg_slot = 123;
    void *arg_ptr = &arg_slot;
    void *argv_arr[1];
    uintptr_t fn_tok = (uintptr_t)0x1000U;
    argv_arr[0] = arg_ptr;

    cob_runtime_hint(NULL);
    failures += (g_hint_calls != 0);
    cob_runtime_hint("hint %d", 42);
    failures += (g_hint_calls != 1);

#if defined(_WIN32)
    failures += (cob_call_with_exception_check("WINPROG", 1, argv_arr) != 18);
#else
    g_trigger_jmp = 0;
    failures += (cob_call_with_exception_check("OKPROG", 1, argv_arr) != 17);
    g_trigger_jmp = 1;
    failures += (cob_call_with_exception_check("JMPPROG", 1, argv_arr) != 199);
#endif

    failures += (cob_call_cobol("P_NEG", -1) != 0);
    failures += (g_last_host_argc != 0);
    failures += (cob_call_cobol("P_ZERO", 0) != 0);
    failures += (cob_call_cobol("P_TWO", 2, arg_ptr, arg_ptr) != 2);
    failures += (g_last_host_argc != 2);
    failures += (cob_call_cobol("P_MAX", 65, A65(arg_ptr)) != 64);
    failures += (g_last_host_argc != 64);

    failures += (cob_call_entry((const void *)fn_tok, -2) != 0);
    failures += (g_last_entry_argc != 0);
    failures += (cob_call_entry((const void *)fn_tok, 0) != 0);
    failures += (cob_call_entry((const void *)fn_tok, 2, (uintptr_t)1U, (uintptr_t)2U) != 2);
    failures += (g_last_entry_argc != 2);
    failures += (cob_call_entry((const void *)fn_tok, 65, A65((uintptr_t)3U)) != 64);
    failures += (g_last_entry_argc != 64);

    return failures;
}

/**
 * @brief Exercises `__cob_copy_slice`, `__cob_buf_puts`, `__cob_buf_i32`, and `__cob_stacktrace_enabled`.
 * @return `0` when all low-level formatting and env-flag assertions pass, non-zero otherwise.
 */
static int exercise_sigterm_buffer_and_env_helpers(void) {
    int failures = 0;
    char buf[32];
    char tiny[3];
    size_t pos = 0;

    buf[0] = 'Z';
    __cob_copy_slice(buf, 0, "abc", 3);
    failures += (buf[0] != 'Z');
    __cob_copy_slice(buf, sizeof(buf), "abcdef", 0);
    failures += (buf[0] != '\0');
    __cob_copy_slice(buf, sizeof(buf), NULL, 4);
    failures += (buf[0] != '\0');
    __cob_copy_slice(buf, 4, "abcdef", 6);
    failures += (strcmp(buf, "abc") != 0);
    __cob_copy_slice(buf, sizeof(buf), "hi", 2);
    failures += (strcmp(buf, "hi") != 0);

    pos = __cob_buf_puts(tiny, sizeof(tiny), 0, "abcdef");
    tiny[pos] = '\0';
    failures += (pos != 2);
    pos = __cob_buf_puts(buf, sizeof(buf), 0, "ok");
    buf[pos] = '\0';
    failures += (strcmp(buf, "ok") != 0);

    pos = __cob_buf_i32(buf, 1, 0, -5);
    failures += (pos != 0);
    pos = __cob_buf_i32(buf, 2, 0, 123);
    buf[pos] = '\0';
    failures += (pos != 1);
    pos = __cob_buf_i32(buf, sizeof(buf), 0, 0);
    buf[pos] = '\0';
    failures += (strcmp(buf, "0") != 0);
    pos = __cob_buf_i32(buf, sizeof(buf), 0, INT32_MIN);
    buf[pos] = '\0';
    failures += (strcmp(buf, "-2147483648") != 0);

    static const char *const disabled_vals[8] = {
        "0", "n", "N", "no", "NO", "nO", "false", "off"
    };
    static const char *const enabled_vals[5] = {
        "", "01", "nx", "now", "1"
    };
    g_mock_cob_stacktrace = NULL;
    failures += (__cob_stacktrace_enabled() != 1);
    for (size_t i = 0; i < 8U; ++i) {
        g_mock_cob_stacktrace = disabled_vals[i];
        failures += (__cob_stacktrace_enabled() != 0);
    }
    for (size_t i = 0; i < 5U; ++i) {
        g_mock_cob_stacktrace = enabled_vals[i];
        failures += (__cob_stacktrace_enabled() != 1);
    }
    return failures;
}

/**
 * @brief Exercises `__coblang_sigterm_init` across all platform `argv` and `COB_SIGNAL_REGIME` branches.
 * @return `0` when all initialization cases succeed, non-zero otherwise.
 */
static int exercise_sigterm_init_branches(void) {
    int failures = 0;
    char *twenty_args[20];
    for (int i = 0; i < 20; ++i) {
        twenty_args[i] = (i == 1) ? NULL : (char *)"arg";
    }

#if defined(_WIN32)
    g_win_mock_argc = 2;
    g_win_mock_argv = NULL;
    g_win_delete_countdown = 0;
    g_win_thread_nonnull = 0;
    g_mock_cob_signal_regime = NULL;
    __coblang_sigterm_init();

    g_win_mock_argc = 18;
    g_win_mock_argv = twenty_args;
    g_win_thread_nonnull = 1;
    g_mock_cob_signal_regime = "1";
    __coblang_sigterm_init();
    failures += (__cob_sig_argc != 16);

    g_mock_cob_signal_regime = "2";
    __coblang_sigterm_init();

    failures += (__coblang_console_ctrl_handler(CTRL_C_EVENT) != TRUE);
    failures += (__coblang_console_ctrl_handler(CTRL_BREAK_EVENT) != TRUE);
    failures += (__coblang_console_ctrl_handler(CTRL_CLOSE_EVENT) != TRUE);
    failures += (__coblang_console_ctrl_handler(CTRL_SHUTDOWN_EVENT) != TRUE);
    failures += (__coblang_console_ctrl_handler(99U) != FALSE);

    g_win_delete_countdown = 1;
    failures += (__coblang_sigterm_watch_thread(NULL) != 0U);
#elif defined(__APPLE__)
    int mock_argc = 2;
    char **null_argv_vec = NULL;
    char **valid_argv_vec = twenty_args;

    g_apple_argc_ptr = NULL;
    g_apple_argv_ptr = NULL;
    g_mock_cob_signal_regime = NULL;
    __coblang_sigterm_init();

    g_apple_argc_ptr = &mock_argc;
    g_apple_argv_ptr = NULL;
    g_mock_cob_signal_regime = "1";
    __coblang_sigterm_init();

    g_apple_argv_ptr = &null_argv_vec;
    g_mock_cob_signal_regime = "2";
    __coblang_sigterm_init();

    mock_argc = 18;
    g_apple_argv_ptr = &valid_argv_vec;
    g_mock_cob_signal_regime = NULL;
    __coblang_sigterm_init();
    failures += (__cob_sig_argc != 16);

    mock_argc = 2;
    __coblang_sigterm_init();
    failures += (__cob_sig_argc != 2);
#else
    g_posix_mock_fd = -1;
    g_mock_cob_signal_regime = NULL;
    __coblang_sigterm_init();

    g_posix_mock_fd = 3;
    g_posix_mock_read_len = 0;
    g_mock_cob_signal_regime = "1";
    __coblang_sigterm_init();

    size_t off = 0;
    for (int i = 0; i < 18; ++i) {
        g_posix_mock_cmdline[off++] = 'a';
        g_posix_mock_cmdline[off++] = '\0';
    }
    g_posix_mock_read_len = (ssize_t)off;
    g_mock_cob_signal_regime = "2";
    __coblang_sigterm_init();
    failures += (__cob_sig_argc != 16);

    g_posix_mock_read_len = 2;
    __coblang_sigterm_init();
    failures += (__cob_sig_argc != 1);

    static const char k_slash_cmd[] = "/usr/bin/prog\0arg1\0";
    memcpy(g_posix_mock_cmdline, k_slash_cmd, sizeof(k_slash_cmd) - 1);
    g_posix_mock_read_len = (ssize_t)(sizeof(k_slash_cmd) - 1);
    __coblang_sigterm_init();
    failures += (__cob_sig_argc != 2);

    static const char k_qemu_cmd[] =
        "qemu-s390x\0-L\0/sys\0-cpu\0z13\0-E\0K=V\0-U\0OLD\0-d\0./app\0--arg\0";
    memcpy(g_posix_mock_cmdline, k_qemu_cmd, sizeof(k_qemu_cmd) - 1);
    g_posix_mock_read_len = (ssize_t)(sizeof(k_qemu_cmd) - 1);
    __coblang_sigterm_init();
    failures += (__cob_sig_argc != 2 || strcmp(__cob_sig_argv[0], "./app") != 0);

    static const char k_binfmt_cmd[] = "/usr/libexec/arm-binfmt-P\0-x\0";
    memcpy(g_posix_mock_cmdline, k_binfmt_cmd, sizeof(k_binfmt_cmd) - 1);
    g_posix_mock_read_len = (ssize_t)(sizeof(k_binfmt_cmd) - 1);
    __coblang_sigterm_init();
    failures += (__cob_sig_argc != 2);
#endif
    failures += (g_signal_installs < 2);
    return failures;
}

/**
 * @brief Exercises `coblang_rt_m13_debug_prepare` and `__coblang_sigterm_handler` across all branches.
 * @return `0` when all trace-stack and signal-report assertions pass, non-zero otherwise.
 */
static int exercise_debug_prepare_and_sigterm_handler(void) {
    int failures = 0;
    const uint8_t *nm_tab = (const uint8_t *)"MAINMOD\tprog.cob";
    const uint8_t *nm_plain = (const uint8_t *)"SUBMOD";
    const uint8_t *ct_perf = (const uint8_t *)"P-ONE\tPERFORM";
    const uint8_t *ct_move = (const uint8_t *)"P-TWO\tMOVE";
    const uint8_t *ct_only = (const uint8_t *)"ENTRY1";

    __cob_sig_depth = 0;
    __cob_sig_cur_file[0] = '\0';
    __cob_sig_cur_line = 0;
    g_resolve_real_dbg_fn = 0;

    /* Ignored opcode (`op != 265/266/268`) + unresolved `real_fn == NULL`. */
    failures += (coblang_rt_m13_debug_prepare(NULL, 0, 1, NULL, 0, 999, 0, 0, 0, NULL, 0) != 0);

    /* `op == 266` and `op == 268` while `__cob_sig_depth == 0`, plus `nm != NULL, nml == 0`. */
    failures += (coblang_rt_m13_debug_prepare(NULL, 0, 5, nm_plain, 0, 266, 0, 0, 0, ct_only, 0) != 0);
    failures += (coblang_rt_m13_debug_prepare(NULL, 0, 5, NULL, 0, 268, 0, 0, 0, NULL, 0) != 0);

    /* Handler when `cur_file` empty and `stacktrace_flag == 0`. */
    __cob_sig_stacktrace_flag = 0;
    __coblang_sigterm_handler(SIGTERM);
    failures += (g_trapped_exit_code != 128 + SIGTERM);

    /* Handler when `cur_file` non-empty, `cur_line == 0`, `stacktrace_flag == 1`, `depth == 0`. */
    __cob_copy_slice(__cob_sig_cur_file, sizeof(__cob_sig_cur_file), "prog.cob", 8);
    __cob_sig_cur_line = 0;
    __cob_sig_stacktrace_flag = 1;
    __coblang_sigterm_handler(SIGTERM);

    /* Enter frame 0 (`c1_s` empty -> `ent = mod_s`, `nm` without tab) and leave `last_verb`/`entry_name` variants. */
    (void)coblang_rt_m13_debug_prepare(NULL, 0, 10, nm_plain, 6, 265, 0, 0, 0, NULL, 0);
    __cob_sig_frames[0].entry_name[0] = '\0';

    /* Enter frame 1 (`c1_s` non-empty via `ct_only` without tab, `nm_tab` with tab). */
    (void)coblang_rt_m13_debug_prepare(NULL, 0, 12, nm_tab, 16, 265, 0, 0, 0, ct_only, 6);

    /* `op == 266` on frame 1: first location (`!f->has_loc`, `locs_len == 0`), `ln == 10` (table partial mismatch), `PERFORM`. */
    (void)coblang_rt_m13_debug_prepare(NULL, 0, 10, nm_tab, 16, 266, 0, 0, 0, ct_perf, 13);

    /* Fill `locs` up to 16 nested `PERFORM` entries, then hit `prev_perform && locs_len == 16` fallback (`slot = 15`). */
    for (int idx = 0; idx < 16; ++idx) {
        char dyn_ct[32];
        dyn_ct[0] = 'L';
        dyn_ct[1] = (char)('A' + idx);
        dyn_ct[2] = '\t';
        memcpy(dyn_ct + 3, "PERFORM", 8);
        (void)coblang_rt_m13_debug_prepare(
            NULL, 0, 20 + idx, nm_tab, 16, 266, 0, 0, 0, (const uint8_t *)dyn_ct, 10
        );
    }

    /* Non-PERFORM step (`prev_perform == 0` -> `else` slot replacement) + `CONTINUE AFTER` match (`prog.cob:42`). */
    (void)coblang_rt_m13_debug_prepare(NULL, 0, 42, nm_tab, 16, 266, 0, 0, 0, ct_move, 10);
    /* Second non-PERFORM step with distinct proc while `prev_perform == 0` + empty `c1_s` (`proc[0] == '\0'`). */
    (void)coblang_rt_m13_debug_prepare(NULL, 0, 43, NULL, 0, 266, 0, 0, 0, (const uint8_t *)"\tMOVE", 5);
    /* Match an existing proc (`P-ONE`) to exercise `matched >= 0` stack unwind. */
    (void)coblang_rt_m13_debug_prepare(NULL, 0, 44, nm_tab, 16, 266, 0, 0, 0, ct_perf, 13);
    /* Re-append empty-proc entry so handler formats both `proc[0] != '\0'` and `proc[0] == '\0'`. */
    (void)coblang_rt_m13_debug_prepare(NULL, 0, 45, nm_tab, 16, 266, 0, 0, 0, (const uint8_t *)"\tMOVE", 5);

    /* Exercise `__coblang_sigterm_handler` across all `argv[0]` / `_WIN32` normalization shapes. */
    __cob_sig_argc = 0;
    __coblang_sigterm_handler(SIGTERM);

    __cob_sig_argc = 1;
    __cob_sig_argv[0][0] = '\0';
    __coblang_sigterm_handler(SIGTERM);

    static const char *const started_cases[7] = {
        "x", "12345", "c:/prog", "c:\\prog", "c:/a/prog.exe", "c:\\a\\prog.exe", "123456789"
    };
    __cob_sig_argc = 2;
    __cob_copy_slice(__cob_sig_argv[1], sizeof(__cob_sig_argv[1]), "--flag", 6);
    for (size_t s = 0; s < 7U; ++s) {
        __cob_copy_slice(__cob_sig_argv[0], sizeof(__cob_sig_argv[0]), started_cases[s], strlen(started_cases[s]));
        __coblang_sigterm_handler(SIGTERM);
    }

    /* Fill call stack to depth 32 and verify `op == 265` with `__cob_sig_depth == 32` is safely bounded. */
    while (__cob_sig_depth < 32) {
        (void)coblang_rt_m13_debug_prepare(NULL, 0, 50, nm_plain, 6, 265, 0, 0, 0, NULL, 0);
    }
    (void)coblang_rt_m13_debug_prepare(NULL, 0, 51, nm_plain, 6, 265, 0, 0, 0, NULL, 0);
    failures += (__cob_sig_depth != 32);

    /* Enable `real_fn` resolution and call twice (`!real_fn` true once, then cached `!real_fn` false) while popping frames. */
    g_resolve_real_dbg_fn = 1;
    failures += (coblang_rt_m13_debug_prepare(NULL, 0, 60, NULL, 0, 268, 0, 0, 0, NULL, 0) != 77);
    failures += (coblang_rt_m13_debug_prepare(NULL, 0, 61, NULL, 0, 268, 0, 0, 0, NULL, 0) != 77);
    failures += (g_real_dbg_calls != 2);
    failures += (g_captured_stderr_bytes == 0U);
    return failures;
}

/**
 * @brief Entry point executing both `libcob.h` and `sigterm_shim_core.c` 100%-coverage suites.
 * @return `0` on 100% pass, or positive failure count on any mismatch.
 */
int main(void) {
    int failures = 0;
    failures += exercise_libcob_inline_helpers();
    failures += exercise_sigterm_buffer_and_env_helpers();
    failures += exercise_sigterm_init_branches();
    failures += exercise_debug_prepare_and_sigterm_handler();
    return failures;
}
