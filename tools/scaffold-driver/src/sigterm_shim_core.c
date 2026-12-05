    {0, 0}
};

struct __cob_sig_loc {
    char proc[64];
    char file[128];
    int32_t line;
};

struct __cob_sig_frame {
    char mod_name[64];
    char entry_name[64];
    char entry_file[128];
    int32_t entry_line;
    int32_t has_loc;
    int32_t prev_perform;
    char last_verb[32];
    struct __cob_sig_loc locs[16];
    int32_t locs_len;
};

static struct __cob_sig_frame __cob_sig_frames[32];
static volatile int32_t __cob_sig_depth = 0;
static char __cob_sig_cur_file[128];
static volatile int32_t __cob_sig_cur_line = 0;
static char __cob_sig_argv[16][128];
static int32_t __cob_sig_argc = 0;

static void __cob_copy_slice(char *dst, size_t cap, const char *src, size_t len) {
    if (cap == 0) return;
    size_t n = len < (cap - 1) ? len : (cap - 1);
    if (n > 0 && src) memcpy(dst, src, n);
    dst[n] = '\0';
}

static size_t __cob_buf_puts(char *buf, size_t cap, size_t pos, const char *s) {
    while (*s && pos + 1 < cap) {
        buf[pos++] = *s++;
    }
    return pos;
}

static size_t __cob_buf_i32(char *buf, size_t cap, size_t pos, int32_t val) {
    char tmp[16];
    int n = 0;
    uint32_t u = val < 0 ? (uint32_t)(-val) : (uint32_t)val;
    if (val < 0 && pos + 1 < cap) buf[pos++] = '-';
    do {
        tmp[n++] = (char)('0' + (u % 10U));
        u /= 10U;
    } while (u > 0U && n < 15);
    while (n > 0 && pos + 1 < cap) {
        buf[pos++] = tmp[--n];
    }
    return pos;
}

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

static void __coblang_sigterm_handler(int sig) {
    char out[4096];
    size_t pos = 0;
    pos = __cob_buf_puts(out, sizeof(out), pos, "\n");
    if (__cob_sig_cur_file[0] != '\0' && __cob_sig_cur_line > 0) {
        pos = __cob_buf_puts(out, sizeof(out), pos, __cob_sig_cur_file);
        pos = __cob_buf_puts(out, sizeof(out), pos, ":");
        pos = __cob_buf_i32(out, sizeof(out), pos, __cob_sig_cur_line);
        pos = __cob_buf_puts(out, sizeof(out), pos, ": ");
    }
    pos = __cob_buf_puts(out, sizeof(out), pos, "termination (signal SIGTERM)\n\n");

    int32_t depth = __cob_sig_depth;
    if (__cob_stacktrace_enabled() && depth > 0) {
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
static BOOL WINAPI __coblang_console_ctrl_handler(DWORD ctrl_type) {
    if (ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_BREAK_EVENT ||
        ctrl_type == CTRL_CLOSE_EVENT || ctrl_type == CTRL_SHUTDOWN_EVENT) {
        __coblang_sigterm_handler(SIGTERM);
        return TRUE;
    }
    return FALSE;
}
#endif

static void __coblang_sigterm_init(void) {
#if defined(_WIN32)
    int c = __argc < 16 ? __argc : 16;
    if (__argv) {
        for (int i = 0; i < c; ++i) {
            const char *s = __argv[i] ? __argv[i] : "";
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
        char raw[2048];
        ssize_t n = read(fd, raw, sizeof(raw) - 1);
        close(fd);
        if (n > 0) {
            raw[n] = '\0';
            ssize_t off = 0;
            int idx = 0;
            while (off < n && idx < 16) {
                size_t sl = strlen(raw + off);
                __cob_copy_slice(__cob_sig_argv[idx++], 128, raw + off, sl);
                off += (ssize_t)sl + 1;
            }
            __cob_sig_argc = idx;
        }
    }
#endif
    const char *reg = getenv("COB_SIGNAL_REGIME");
    if (!reg || strcmp(reg, "2") != 0) {
        signal(SIGTERM, __coblang_sigterm_handler);
#ifdef _WIN32
        SetConsoleCtrlHandler(__coblang_console_ctrl_handler, TRUE);
#endif
    }
}

typedef int32_t (*__cob_real_dbg_prep_t)(
    uint8_t *, int64_t, int32_t, const uint8_t *, int64_t,
    int32_t, int64_t, int64_t, int64_t, const uint8_t *, int64_t);

int32_t coblang_rt_m13_debug_prepare(
    uint8_t *di, int64_t dil, int32_t ln, const uint8_t *nm, int64_t nml,
    int32_t op, int64_t s1, int64_t s2, int64_t s3, const uint8_t *ct, int64_t ctl) {
    if (op == 265 || op == 266 || op == 268) {
        char mod_s[64] = {0};
        char file_s[128] = {0};
        char c1_s[64] = {0};
        char c2_s[32] = {0};
        if (nm && nml > 0) {
            const char *p = (const char *)nm;
            const char *tab = (const char *)memchr(p, '\t', (size_t)nml);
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
            const char *tab = (const char *)memchr(p, '\t', (size_t)ctl);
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
            __cob_sig_cur_line = ln;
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
        HMODULE rt_mod = GetModuleHandleW(L"coblang_rt.dll");
        if (rt_mod) {
            real_fn = (__cob_real_dbg_prep_t)(void *)GetProcAddress(rt_mod, "coblang_rt_m13_debug_prepare");
        }
#else
        real_fn = (__cob_real_dbg_prep_t)dlsym(RTLD_NEXT, "coblang_rt_m13_debug_prepare");
#endif
    }
    return real_fn ? real_fn(di, dil, ln, nm, nml, op, s1, s2, s3, ct, ctl) : 0;
}
