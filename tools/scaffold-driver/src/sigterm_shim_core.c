#ifdef __COBLANG_EXTRA_CA_ENTRIES
    __COBLANG_EXTRA_CA_ENTRIES
#endif
    {0, 0}
};

/**
 * @file sigterm_shim_core.c
 * @brief Async-signal-safe `SIGTERM` / Windows console-control termination reporter and
 * `coblang_rt_m13_debug_prepare` COBOL call-stack tracker for `cobc -x` binaries.
 */

/**
 * @struct __cob_sig_loc
 * @brief Active paragraph/section Perform-stack location inside a COBOL module activation frame.
 */
struct __cob_sig_loc {
    /** @brief Null-terminated paragraph or section name (empty when at top-level entry). */
    char proc[64];
    /** @brief Null-terminated COBOL source filename. */
    char file[128];
    /** @brief 1-based COBOL source line number. */
    int32_t line;
};

/**
 * @struct __cob_sig_frame
 * @brief Signal-safe activation record tracking a single active COBOL module on the call stack.
 */
struct __cob_sig_frame {
    /** @brief Null-terminated `PROGRAM-ID` module name. */
    char mod_name[64];
    /** @brief Null-terminated active `ENTRY` or `PROGRAM-ID` symbol name. */
    char entry_name[64];
    /** @brief Null-terminated source filename where the module was entered. */
    char entry_file[128];
    /** @brief 1-based source line number of module entry. */
    int32_t entry_line;
    /** @brief Non-zero once the first executable statement location has been recorded. */
    int32_t has_loc;
    /** @brief Non-zero when the preceding traced statement was a `PERFORM` transfer. */
    int32_t prev_perform;
    /** @brief Null-terminated uppercase name of the most recently executed COBOL verb. */
    char last_verb[32];
    /** @brief Bounded nested `PERFORM` location stack within this module frame. */
    struct __cob_sig_loc locs[16];
    /** @brief Number of active entries in `locs` (`0..16`). */
    int32_t locs_len;
};

/** @brief Fixed-capacity async-signal-safe COBOL module activation stack (`max 32` frames). */
static struct __cob_sig_frame __cob_sig_frames[32];
/** @brief Current number of active frames in `__cob_sig_frames` (`0..32`). */
static volatile sig_atomic_t __cob_sig_depth = 0;
/** @brief Null-terminated filename of the most recently traced COBOL statement. */
static char __cob_sig_cur_file[128];
/** @brief 1-based line number of the most recently traced COBOL statement. */
static volatile sig_atomic_t __cob_sig_cur_line = 0;
/** @brief Cached `COB_STACKTRACE` enablement flag (`1` enabled, `0` disabled) captured at init. */
static volatile sig_atomic_t __cob_sig_stacktrace_flag = 1;
/** @brief Snapshot of up to 16 process command-line arguments captured at startup. */
static char __cob_sig_argv[16][1024];
/** @brief Number of captured command-line arguments stored in `__cob_sig_argv` (`0..16`). */
static int32_t __cob_sig_argc = 0;

/**
 * @brief Copies up to `len` bytes from `src` into `dst` (bounded by `cap - 1`) and NUL-terminates `dst`.
 * @param dst Destination character buffer.
 * @param cap Total byte capacity of `dst`.
 * @param src Source byte pointer (nullable when `len == 0`).
 * @param len Maximum number of source bytes to copy.
 */
static void __cob_copy_slice(char *dst, size_t cap, const char *src, size_t len) {
    if (cap == 0) return;
    size_t n = len < (cap - 1) ? len : (cap - 1);
    if (n > 0 && src) memcpy(dst, src, n);
    dst[n] = '\0';
}

/**
 * @brief Async-signal-safe helper appending NUL-terminated string `s` into `buf[pos..cap - 1]`.
 * @param buf Destination output buffer.
 * @param cap Total byte capacity of `buf`.
 * @param pos Current write offset inside `buf`.
 * @param s Non-null NUL-terminated ASCII string to append.
 * @return Updated write offset inside `buf`.
 */
static size_t __cob_buf_puts(char *buf, size_t cap, size_t pos, const char *s) {
    while (*s && pos + 1 < cap) {
        buf[pos++] = *s++;
    }
    return pos;
}

/**
 * @brief Async-signal-safe helper formatting signed 32-bit integer `val` in base 10 into `buf`.
 * @param buf Destination output buffer.
 * @param cap Total byte capacity of `buf`.
 * @param pos Current write offset inside `buf`.
 * @param val Signed 32-bit integer to format (handles `INT32_MIN` without signed overflow).
 * @return Updated write offset inside `buf`.
 */
static size_t __cob_buf_i32(char *buf, size_t cap, size_t pos, int32_t val) {
    char tmp[16];
    int n = 0;
    uint32_t u = val < 0 ? (0U - (uint32_t)val) : (uint32_t)val;
    if (val < 0 && pos + 1 < cap) buf[pos++] = '-';
    do {
        tmp[n++] = (char)('0' + (u % 10U));
        u /= 10U;
    } while (u > 0U);
    while (n > 0 && pos + 1 < cap) {
        buf[pos++] = tmp[--n];
    }
    return pos;
}

/**
 * @brief Evaluates `COB_STACKTRACE` at process startup (`1` unless set to `0`/`N`/`NO`/`FALSE`/`OFF`).
 * @return `1` when stacktrace output on `SIGTERM` is enabled, or `0` when disabled.
 */
static int __cob_stacktrace_enabled(void) {
    const char *e = getenv("COB_STACKTRACE");
    if (!e || !e[0]) return 1;
    if ((e[0] == '0' && e[1] == '\0') ||
        ((e[0] == 'n' || e[0] == 'N') && e[1] == '\0') ||
        ((e[0] == 'n' || e[0] == 'N') && (e[1] == 'o' || e[1] == 'O') && e[2] == '\0') ||
        (__COB_STRCASECMP(e, "false") == 0) ||
        (__COB_STRCASECMP(e, "off") == 0)) {
        return 0;
    }
    return 1;
}

#ifdef _WIN32
/**
 * @brief Normalizes a Windows `argv[0]` path ending in `[\/]prog(.exe)?` to `"./prog"`.
 * @param started Non-null NUL-terminated candidate `argv[0]` string.
 * @return `"./prog"` when `started` ends in `[\/]prog` or `[\/]prog.exe` (case-insensitively), otherwise `started`.
 */
static const char *__cob_normalize_win_prog_arg0(const char *started) {
    size_t started_len = strlen(started);
    if ((started_len >= 9 && (__COB_STRCASECMP(started + started_len - 9, "/prog.exe") == 0 ||
                              __COB_STRCASECMP(started + started_len - 9, "\\prog.exe") == 0)) ||
        (started_len >= 5 && (__COB_STRCASECMP(started + started_len - 5, "/prog") == 0 ||
                              __COB_STRCASECMP(started + started_len - 5, "\\prog") == 0))) {
        return "./prog";
    }
    return started;
}
#endif

/**
 * @brief Async-signal-safe `SIGTERM` handler writing the COBOL termination report to `stderr`
 * and terminating immediately via `_exit(128 + sig)`.
 * @param sig Received signal number (`SIGTERM`).
 */
static __COB_SIG_ALIGN void __coblang_sigterm_handler(int sig) {
    char out[4096];
    size_t pos = 0;
    pos = __cob_buf_puts(out, sizeof(out), pos, "\n");
    if (__cob_sig_cur_file[0] != '\0' && __cob_sig_cur_line > 0) {
        pos = __cob_buf_puts(out, sizeof(out), pos, __cob_sig_cur_file);
        pos = __cob_buf_puts(out, sizeof(out), pos, ":");
        pos = __cob_buf_i32(out, sizeof(out), pos, (int32_t)__cob_sig_cur_line);
        pos = __cob_buf_puts(out, sizeof(out), pos, ": ");
    }
    pos = __cob_buf_puts(out, sizeof(out), pos, "termination (signal SIGTERM)\n\n");

    int32_t depth = (int32_t)__cob_sig_depth;
    if (__cob_sig_stacktrace_flag && depth > 0) {
        pos = __cob_buf_puts(out, sizeof(out), pos, "\n");
        for (int32_t i = depth - 1; i >= 0; --i) {
            struct __cob_sig_frame *f = &__cob_sig_frames[i];
            const char *vb = f->last_verb[0] ? f->last_verb : "STATEMENT";
            pos = __cob_buf_puts(out, sizeof(out), pos, " Last statement of \"");
            pos = __cob_buf_puts(out, sizeof(out), pos, f->mod_name);
            pos = __cob_buf_puts(out, sizeof(out), pos, "\" was ");
            pos = __cob_buf_puts(out, sizeof(out), pos, vb);
            pos = __cob_buf_puts(out, sizeof(out), pos, "\n");
            for (int32_t k = f->locs_len - 1; k >= 0; --k) {
                pos = __cob_buf_puts(out, sizeof(out), pos, "\t");
                if (f->locs[k].proc[0] != '\0') {
                    pos = __cob_buf_puts(out, sizeof(out), pos, f->locs[k].proc);
                    pos = __cob_buf_puts(out, sizeof(out), pos, " at ");
                } else {
                    pos = __cob_buf_puts(out, sizeof(out), pos, "at ");
                }
                pos = __cob_buf_puts(out, sizeof(out), pos, f->locs[k].file);
                pos = __cob_buf_puts(out, sizeof(out), pos, ":");
                pos = __cob_buf_i32(out, sizeof(out), pos, f->locs[k].line);
                pos = __cob_buf_puts(out, sizeof(out), pos, "\n");
            }
            pos = __cob_buf_puts(out, sizeof(out), pos, "\tENTRY ");
            pos = __cob_buf_puts(out, sizeof(out), pos, f->entry_name[0] ? f->entry_name : f->mod_name);
            pos = __cob_buf_puts(out, sizeof(out), pos, " at ");
            pos = __cob_buf_puts(out, sizeof(out), pos, f->entry_file);
            pos = __cob_buf_puts(out, sizeof(out), pos, ":");
            pos = __cob_buf_i32(out, sizeof(out), pos, f->entry_line);
            pos = __cob_buf_puts(out, sizeof(out), pos, "\n");
        }
        const char *started = (__cob_sig_argc > 0 && __cob_sig_argv[0][0])
            ? __cob_sig_argv[0]
            : __cob_sig_frames[0].mod_name;
#ifdef _WIN32
        started = __cob_normalize_win_prog_arg0(started);
#endif
        pos = __cob_buf_puts(out, sizeof(out), pos, " Started by ");
        pos = __cob_buf_puts(out, sizeof(out), pos, started);
        pos = __cob_buf_puts(out, sizeof(out), pos, "\n");
        for (int32_t a = 1; a < __cob_sig_argc; ++a) {
            pos = __cob_buf_puts(out, sizeof(out), pos, "\t");
            pos = __cob_buf_puts(out, sizeof(out), pos, __cob_sig_argv[a]);
            pos = __cob_buf_puts(out, sizeof(out), pos, "\n");
        }
    }
    __COB_STDERR_WRITE(out, pos);
    _exit(128 + sig);
}

#ifdef _WIN32
/**
 * @brief Win32 console control callback routing `CTRL_C_EVENT` / `CTRL_BREAK_EVENT` to `__coblang_sigterm_handler`.
 * @param ctrl_type Win32 `CTRL_*_EVENT` control signal code.
 * @return `TRUE` if handled, or `FALSE` to chain to the next handler.
 */
static BOOL WINAPI __coblang_console_ctrl_handler(DWORD ctrl_type) {
    if (ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_BREAK_EVENT ||
        ctrl_type == CTRL_CLOSE_EVENT || ctrl_type == CTRL_SHUTDOWN_EVENT) {
        __coblang_sigterm_handler(SIGTERM);
        return TRUE;
    }
    return FALSE;
}

/**
 * @brief Background Win32 watcher thread polling for `_coblang_sigterm.req` graceful-termination requests.
 * @param unused Unused thread parameter (`NULL`).
 * @return Thread exit code (`0`).
 */
static DWORD WINAPI __coblang_sigterm_watch_thread(LPVOID unused) {
    (void)unused;
    for (;;) {
        Sleep(25);
        if (DeleteFileA("_coblang_sigterm.req")) {
            __coblang_sigterm_handler(SIGTERM);
            return 0;
        }
    }
}
#endif

/**
 * @brief Constructor helper capturing `argv`, caching `COB_STACKTRACE`, and installing the `SIGTERM` handler.
 */
static void __coblang_sigterm_init(void) {
#if defined(_WIN32)
    (void)DeleteFileA("_coblang_sigterm.req");
    int c = __argc < 16 ? __argc : 16;
    if (__argv) {
        for (int i = 0; i < c; ++i) {
            const char *s = __argv[i] ? __cob_normalize_win_prog_arg0(__argv[i]) : "";
            __cob_copy_slice(__cob_sig_argv[i], sizeof(__cob_sig_argv[i]), s, strlen(s));
        }
        __cob_sig_argc = c;
    }
#elif defined(__APPLE__)
    int *p_argc = _NSGetArgc();
    char ***p_argv = _NSGetArgv();
    if (p_argc && p_argv && *p_argv) {
        int c = *p_argc < 16 ? *p_argc : 16;
        for (int i = 0; i < c; ++i) {
            const char *s = (*p_argv)[i] ? (*p_argv)[i] : "";
            __cob_copy_slice(__cob_sig_argv[i], sizeof(__cob_sig_argv[i]), s, strlen(s));
        }
        __cob_sig_argc = c;
    }
#else
    int fd = open("/proc/self/cmdline", O_RDONLY);
    if (fd >= 0) {
        char raw[4096];
        ssize_t n = read(fd, raw, sizeof(raw) - 1);
        close(fd);
        if (n > 0) {
            raw[n] = '\0';
            ssize_t off = 0;
            int idx = 0;
            while (off < n && idx < 16) {
                size_t sl = strlen(raw + off);
                __cob_copy_slice(__cob_sig_argv[idx++], sizeof(__cob_sig_argv[0]), raw + off, sl);
                off += (ssize_t)sl + 1;
            }
            if (idx > 1) {
                const char *b0 = (strrchr)(__cob_sig_argv[0], '/');
                b0 = b0 ? b0 + 1 : __cob_sig_argv[0];
                if (strncmp(b0, "qemu-", 5) == 0 || (strstr)(b0, "-binfmt-") != 0) {
                    int st = 1;
                    while (st < idx && __cob_sig_argv[st][0] == '-') {
                        if (strcmp(__cob_sig_argv[st], "-L") == 0 ||
                            strcmp(__cob_sig_argv[st], "-cpu") == 0 ||
                            strcmp(__cob_sig_argv[st], "-E") == 0 ||
                            strcmp(__cob_sig_argv[st], "-U") == 0) {
                            st += 2;
                        } else {
                            st += 1;
                        }
                    }
                    if (st < idx) {
                        int rem = idx - st;
                        for (int m = 0; m < rem; ++m) {
                            memcpy(__cob_sig_argv[m], __cob_sig_argv[st + m], sizeof(__cob_sig_argv[0]));
                        }
                        idx = rem;
                    }
                }
            }
            __cob_sig_argc = idx;
        }
    }
#endif
    __cob_sig_stacktrace_flag = (sig_atomic_t)__cob_stacktrace_enabled();
    const char *reg = getenv("COB_SIGNAL_REGIME");
    if (!reg || strcmp(reg, "2") != 0) {
        signal(SIGTERM, __coblang_sigterm_handler);
#ifdef _WIN32
        SetConsoleCtrlHandler(__coblang_console_ctrl_handler, TRUE);
        HANDLE h = CreateThread(NULL, 0, __coblang_sigterm_watch_thread, NULL, 0, NULL);
        if (h) CloseHandle(h);
#endif
    }
}

/** @brief Function-pointer prototype of `libcoblang_rt`'s `coblang_rt_m13_debug_prepare` symbol. */
typedef int32_t (*__cob_real_dbg_prep_t)(
    uint8_t *, size_t, int32_t, const uint8_t *, size_t,
    int32_t, int64_t, int64_t, int64_t, const uint8_t *, size_t);

/**
 * @brief Interposes `coblang_rt_m13_debug_prepare` to mirror active COBOL frames into `__cob_sig_frames`
 * before delegating to the runtime's `coblang_rt_m13_debug_prepare` implementation.
 * @param di Pointer to the module's `DEBUG-ITEM` buffer (nullable).
 * @param dil Byte length of `di`.
 * @param ln 1-based COBOL source line number.
 * @param nm Pointer to `<module>\t<file>` UTF-8 metadata bytes.
 * @param nml Byte length of `nm`.
 * @param op Debug trace opcode (`265` enter, `266` statement/location, `268` exit).
 * @param s1 First subscript/occurrence index.
 * @param s2 Second subscript/occurrence index.
 * @param s3 Third subscript/occurrence index.
 * @param ct Pointer to `<proc>\t<verb>` UTF-8 context bytes.
 * @param ctl Byte length of `ct`.
 * @return Delegated `coblang_rt_m13_debug_prepare` status (`0` if unresolved).
 */
int32_t coblang_rt_m13_debug_prepare(
    uint8_t *di, size_t dil, int32_t ln, const uint8_t *nm, size_t nml,
    int32_t op, int64_t s1, int64_t s2, int64_t s3, const uint8_t *ct, size_t ctl) {
    if (op == 265 || op == 266 || op == 268) {
        char mod_s[64] = {0};
        char file_s[128] = {0};
        char c1_s[64] = {0};
        char c2_s[32] = {0};
        if (nm && nml > 0) {
            const char *p = (const char *)nm;
            const char *tab = (const char *)(memchr)(p, '\t', (size_t)nml);
            if (tab) {
                __cob_copy_slice(mod_s, sizeof(mod_s), p, (size_t)(tab - p));
                __cob_copy_slice(file_s, sizeof(file_s), tab + 1, (size_t)nml - (size_t)(tab - p) - 1);
            } else {
                __cob_copy_slice(mod_s, sizeof(mod_s), p, (size_t)nml);
                __cob_copy_slice(file_s, sizeof(file_s), p, (size_t)nml);
            }
        }
        if (ct && ctl > 0) {
            const char *p = (const char *)ct;
            const char *tab = (const char *)(memchr)(p, '\t', (size_t)ctl);
            if (tab) {
                __cob_copy_slice(c1_s, sizeof(c1_s), p, (size_t)(tab - p));
                __cob_copy_slice(c2_s, sizeof(c2_s), tab + 1, (size_t)ctl - (size_t)(tab - p) - 1);
            } else {
                __cob_copy_slice(c1_s, sizeof(c1_s), p, (size_t)ctl);
            }
        }
        if (op == 265 && __cob_sig_depth < 32) {
            struct __cob_sig_frame *f = &__cob_sig_frames[__cob_sig_depth];
            memset(f, 0, sizeof(*f));
            __cob_copy_slice(f->mod_name, sizeof(f->mod_name), mod_s, strlen(mod_s));
            const char *ent = c1_s[0] ? c1_s : mod_s;
            __cob_copy_slice(f->entry_name, sizeof(f->entry_name), ent, strlen(ent));
            __cob_copy_slice(f->entry_file, sizeof(f->entry_file), file_s, strlen(file_s));
            f->entry_line = ln;
            __cob_sig_depth++;
        } else if (op == 266) {
            if (file_s[0] != '\0') {
                __cob_copy_slice(__cob_sig_cur_file, sizeof(__cob_sig_cur_file), file_s, strlen(file_s));
            }
            __cob_sig_cur_line = (sig_atomic_t)ln;
            if (__cob_sig_depth > 0) {
                struct __cob_sig_frame *f = &__cob_sig_frames[__cob_sig_depth - 1];
                if (!f->has_loc) {
                    f->has_loc = 1;
                    f->entry_line = ln;
                }
                const char *verb = c2_s;
                for (size_t q = 0; __coblang_ca_tbl[q].file != 0; ++q) {
                    if (__coblang_ca_tbl[q].line == ln && strcmp(__coblang_ca_tbl[q].file, file_s) == 0) {
                        verb = "CONTINUE AFTER";
                        break;
                    }
                }
                __cob_copy_slice(f->last_verb, sizeof(f->last_verb), verb, strlen(verb));
                int32_t matched = -1;
                for (int32_t k = 0; k < f->locs_len; ++k) {
                    if (strcmp(f->locs[k].proc, c1_s) == 0) {
                        matched = k;
                        break;
                    }
                }
                int32_t slot = 0;
                if (matched >= 0) {
                    slot = matched;
                    f->locs_len = matched + 1;
                } else if (f->locs_len == 0) {
                    slot = 0;
                    f->locs_len = 1;
                } else if (f->prev_perform && f->locs_len < 16) {
                    slot = f->locs_len;
                    f->locs_len++;
                } else {
                    slot = f->locs_len - 1;
                }
                __cob_copy_slice(f->locs[slot].proc, sizeof(f->locs[slot].proc), c1_s, strlen(c1_s));
                __cob_copy_slice(f->locs[slot].file, sizeof(f->locs[slot].file), file_s, strlen(file_s));
                f->locs[slot].line = ln;
                f->prev_perform = (strcmp(verb, "PERFORM") == 0);
            }
        } else if (op == 268 && __cob_sig_depth > 0) {
            __cob_sig_depth--;
        }
    }
    static __cob_real_dbg_prep_t real_fn = 0;
    if (!real_fn) {
#ifdef _WIN32
        HMODULE rt_mod = GetModuleHandleA("coblang_rt.dll");
        if (rt_mod) {
            FARPROC sym_fp = GetProcAddress(rt_mod, "coblang_rt_m13_debug_prepare");
            memcpy(&real_fn, &sym_fp, sizeof(real_fn));
        }
#else
        void *sym_ptr = dlsym(RTLD_NEXT, "coblang_rt_m13_debug_prepare");
        memcpy(&real_fn, &sym_ptr, sizeof(real_fn));
#endif
    }
    return real_fn ? real_fn(di, dil, ln, nm, nml, op, s1, s2, s3, ct, ctl) : 0;
}
