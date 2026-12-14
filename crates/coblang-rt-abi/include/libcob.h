/* Clean-room C-ABI companion header for libcoblang_rt.
 * SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
 */
#ifndef COBLANG_RT_LIBCOB_H
#define COBLANG_RT_LIBCOB_H

#if !defined(_WIN32) && !defined(_POSIX_C_SOURCE) && !defined(_XOPEN_SOURCE) && \
    !defined(_GNU_SOURCE) && !defined(_DEFAULT_SOURCE) && !defined(_ANSI_SOURCE)
#define _POSIX_C_SOURCE 200809L
#endif

#if !defined(__wasm__)
#include <setjmp.h>
#endif
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

#if defined(_MSC_VER)
#pragma warning(push)
#pragma warning(disable : 4127 4255 4611)
#endif

#ifdef __cplusplus
extern "C" {
#endif

#if defined(_WIN32)
#define COB_EXT_EXPORT __declspec(dllexport)
#define COB_EXT_IMPORT __declspec(dllimport)
#if defined(COBLANG_RT_STATIC)
#define COB_API
#elif defined(COBLANG_RT_BUILDING)
#define COB_API COB_EXT_EXPORT
#else
#define COB_API COB_EXT_IMPORT
#endif
#define CB_FMT_LLD "%I64d"
#define CB_FMT_LLU "%I64u"
#else
#define COB_EXT_EXPORT
#define COB_EXT_IMPORT extern
#define COB_API
#define CB_FMT_LLD "%lld"
#define CB_FMT_LLU "%llu"
#endif

#define COB_UNUSED(x) ((void)(x))

#if defined(__GNUC__) || defined(__clang__)
#define __COB_INLINE_API static inline __attribute__((unused))
#else
#define __COB_INLINE_API static inline
#endif

/* Clean-room libcob compatibility version constants (4.0.0). */
#define __LIBCOB_VERSION            4
#define __LIBCOB_VERSION_MINOR      0
#define __LIBCOB_VERSION_PATCHLEVEL 0
#define COB_VERSION                 __LIBCOB_VERSION
#define COB_VERSION_MINOR           __LIBCOB_VERSION_MINOR
#define COB_VERSION_PATCHLEVEL      __LIBCOB_VERSION_PATCHLEVEL

/* Fixed-width public integer and byte-pointer typedefs. */
typedef int8_t   cob_s8_t;
typedef uint8_t  cob_u8_t;
typedef int16_t  cob_s16_t;
typedef uint16_t cob_u16_t;
typedef int32_t  cob_s32_t;
typedef uint32_t cob_u32_t;
typedef int64_t  cob_s64_t;
typedef uint64_t cob_u64_t;
typedef uint8_t *cob_u8_ptr;

#if INTPTR_MAX == INT64_MAX
#define COB_64_BIT_POINTER 1
#endif

/* Field type tags (`cob_field_attr.field_type`). */
#define COB_TYPE_UNKNOWN             0x00U
#define COB_TYPE_GROUP               0x01U
#define COB_TYPE_BOOL                0x02U
#define COB_TYPE_NUMERIC_DISPLAY     0x10U
#define COB_TYPE_NUMERIC_BINARY      0x11U
#define COB_TYPE_NUMERIC_PACKED      0x12U
#define COB_TYPE_NUMERIC_FLOAT       0x13U
#define COB_TYPE_NUMERIC_DOUBLE      0x14U
#define COB_TYPE_NUMERIC_COMP5       0x18U
#define COB_TYPE_ALPHANUMERIC        0x21U
#define COB_TYPE_ALPHANUMERIC_ALL    0x22U
#define COB_TYPE_ALPHANUMERIC_EDITED 0x23U
#define COB_TYPE_NUMERIC_EDITED      0x24U
#define COB_TYPE_NATIONAL            0x40U
#define COB_TYPE_NATIONAL_EDITED     0x41U

/* Field attribute flags (`cob_field_attr.flags`). */
#define COB_FLAG_HAVE_SIGN           0x01U
#define COB_FLAG_SIGN_SEPARATE       0x02U
#define COB_FLAG_SIGN_LEADING        0x04U
#define COB_FLAG_BLANK_ZERO          0x08U
#define COB_FLAG_JUSTIFIED           0x10U
#define COB_FLAG_BINARY_SWAP         0x20U
#define COB_FLAG_REAL_BINARY         0x40U
#define COB_FLAG_IS_POINTER          0x80U

/* Decimal / integer store options. */
#define COB_STORE_ROUND              0x01
#define COB_STORE_KEEP_ON_OVERFLOW   0x02
#define COB_STORE_TRUNC_ON_OVERFLOW  0x04

/* Runtime option selectors for `cob_set_runtime_option`. */
#define COB_SET_RUNTIME_TRACE_FILE             0
#define COB_SET_RUNTIME_DISPLAY_PRINTER_FILE   1
#define COB_SET_RUNTIME_RESCAN_ENV             2
#define COB_SET_RUNTIME_STDIN_FILE             3
#define COB_SET_RUNTIME_STDOUT_FILE            4
#define COB_SET_RUNTIME_STDERR_FILE            5

typedef struct __cob_field_attr {
    uint8_t field_type;
    uint8_t digits;
    int16_t scale;
    uint8_t flags;
    const uint8_t *pic_ptr;
} cob_field_attr;

typedef struct __cob_field {
    size_t size;
    uint8_t *data;
    const cob_field_attr *attr;
} cob_field;

#define COB_FIELD_TYPE(f)   ((int)((f)->attr ? (f)->attr->field_type : COB_TYPE_ALPHANUMERIC))
#define COB_FIELD_DIGITS(f) ((int)((f)->attr ? (f)->attr->digits : 0))
#define COB_FIELD_SCALE(f)  ((int)((f)->attr ? (f)->attr->scale : 0))
#define COB_FIELD_FLAGS(f)  ((int)((f)->attr ? (f)->attr->flags : 0))
#define COB_FIELD_DATA(f)   ((f)->data)
#define COB_FIELD_SIZE(f)   ((f)->size)
#define COB_SET_FLD(v, p, s, a) do { (v).size = (size_t)(s); (v).data = (cob_u8_ptr)(p); (v).attr = (a); } while (0)

typedef union __cob_call_union {
    int (*funcint)();
    void *(*funcvoid)();
    void *funcnull;
} cob_call_union;

typedef struct __cob_module {
    struct __cob_module *next;
    const char *module_name;
    const char *module_formatted_date;
    const char *module_source;
    const void *module_entry;
    cob_field *const *cob_procedure_params;
    int32_t module_num_params;
    uint8_t ebcdic_sign;
    uint8_t decimal_point;
    uint8_t currency_symbol;
    uint8_t numeric_separator;
    uint8_t flag_filename_mapping;
    uint8_t flag_binary_truncate;
    uint8_t flag_pretty_display;
    uint8_t flag_host_sign;
} cob_module;

typedef struct __cob_decimal {
    uint64_t limbs[4];
    int32_t sign;
    int32_t scale;
} cob_decimal;

typedef struct __cob_file {
    const char *select_name;
    uint8_t *file_status;
    cob_field *assign;
    cob_field *record;
    cob_field *variable_record;
    size_t record_min;
    size_t record_max;
    int fd;
    uint8_t organization;
    uint8_t access_mode;
    uint8_t lock_mode;
    uint8_t open_mode;
    uint8_t flag_optional;
} cob_file;

/* Global call parameter count & active module pointer accessor. */
COB_EXT_IMPORT int cob_call_params;
cob_module *cob_current_module_ptr(void);
#define COB_MODULE_PTR (cob_current_module_ptr())

/* Version query and compatibility verification. */
const char *libcob_version(void);
int cob_check_version(const char *prog, const char *packver, int patchlev);

/* Lifecycle, signal regime, and stdio redirection. */
void cob_init(int argc, const char *const *argv);
void cob_init_nomain(int argc, const char *const *argv);
void cob_init_c_abi(int argc, char *const *argv);
int cob_tidy(void);
int cob_tidy_c_abi(void);
void cob_stop_run(int status);
void cob_sig_handler(int signum);
void cob_set_runtime_option(int opt, void *value);
char *cob_getenv(const void *name);
int cob_unsetenv(const void *name);
int cob_last_exit_code(void);
const char *cob_last_runtime_error(void);
void cob_runtime_hint_msg(const char *msg);

__COB_INLINE_API void
cob_runtime_hint(const char *fmt, ...)
{
    char buf[1024];
    va_list ap;
    if (!fmt) {
        return;
    }
    va_start(ap, fmt);
    (void)vsnprintf(buf, sizeof(buf), fmt, ap);
    va_end(ap);
    cob_runtime_hint_msg(buf);
}

/* Module frame and location hooks. */
void cob_module_enter(cob_module **module, void **cob_glob_ptr, int num_params);
void cob_module_leave(cob_module *module);
void cob_set_location(
    const char *sfile,
    uint32_t sline,
    const char *csect,
    const char *cpara,
    const char *cstmt
);

/* Field move, comparison, and integer conversion. */
void cob_move(const cob_field *src, cob_field *dst);
int cob_cmp(const cob_field *f1, const cob_field *f2);
int cob_numeric_cmp(const cob_field *f1, const cob_field *f2);
int cob_cmp_int(const cob_field *f1, int n);
int cob_cmp_uint(const cob_field *f1, unsigned int n);
int cob_get_int(const cob_field *f);
void cob_set_int(cob_field *f, int n);
int64_t cob_get_llint(const cob_field *f);
void cob_set_llint(cob_field *f, int64_t n);
int cob_add_int(cob_field *f, int n, int opt);
int cob_sub_int(cob_field *f, int n, int opt);
int cob_get_switch(int index);
void cob_set_switch(int index, int status);

/* 256-bit exact decimal arithmetic. */
void cob_decimal_init(cob_decimal *d);
void cob_decimal_clear(cob_decimal *d);
void cob_decimal_set_llint(cob_decimal *d, int64_t n);
void cob_decimal_set_ullint(cob_decimal *d, uint64_t n);
void cob_decimal_set_field(cob_decimal *d, const cob_field *f);
int cob_decimal_get_field(const cob_decimal *d, cob_field *f, int opt);
void cob_decimal_add(cob_decimal *d1, const cob_decimal *d2);
void cob_decimal_sub(cob_decimal *d1, const cob_decimal *d2);
void cob_decimal_mul(cob_decimal *d1, const cob_decimal *d2);
void cob_decimal_div(cob_decimal *d1, const cob_decimal *d2);
void cob_decimal_pow(cob_decimal *d1, const cob_decimal *d2);
int cob_decimal_cmp(const cob_decimal *d1, const cob_decimal *d2);

/* Display, accept, and environment. */
void cob_display(int to_stderr, int newline, int varcnt, const cob_field *const *fields);
void cob_accept(cob_field *f);
void cob_accept_date(cob_field *f);
void cob_accept_date_yyyymmdd(cob_field *f);
void cob_accept_day(cob_field *f);
void cob_accept_day_yyyyddd(cob_field *f);
void cob_accept_day_of_week(cob_field *f);
void cob_accept_time(cob_field *f);
void cob_accept_arg_number(cob_field *f);
void cob_accept_arg_value(cob_field *f);
void cob_accept_command_line(cob_field *f);
void cob_accept_environment(cob_field *f);
void cob_set_environment(const cob_field *name, const cob_field *value);

/* Dynamic resolution, call, cancel, and protected exception-checked invocation. */
void *cob_resolve(const char *name);
int cob_call_error(void);
void cob_cancel(const char *name);
void cob_cancel_field(const cob_field *f);
int cob_call(const char *name, int argc, void *const *argv);
int cob_call_field(const cob_field *f, const void *call_handle, int argc, void *const *argv);
int cob_call_c_host(const char *name, int argc, void *const *argv);
int cob_func(const char *name, int argc, void *const *argv);
int cob_call_entry_vec(const void *func, int argc, const uintptr_t *argv);
void cob_enter_exception_check(void *jmp_env, void (*jmp_fn)(void *, int));
int cob_call_checked_inner(const char *name, int argc, void *const *argv);
int cob_finish_exception_check(int call_rc);
int cob_leave_exception_check(int jmp_code);

#if defined(_WIN32)
int cob_call_with_exception_check_win32(const char *name, int argc, void *const *argv);

__COB_INLINE_API int
cob_call_with_exception_check(const char *name, const int argc, void **argv)
{
    return cob_call_with_exception_check_win32(name, argc, (void *const *)argv);
}
#elif defined(__wasm__)
__COB_INLINE_API int
cob_call_with_exception_check(const char *name, const int argc, void **argv)
{
    cob_enter_exception_check((void *)0, (void (*)(void *, int))0);
    return cob_finish_exception_check(
        cob_call_checked_inner(name, argc, (void *const *)argv)
    );
}
#else
#if defined(_ANSI_SOURCE) || \
    (defined(__GLIBC__) && !defined(__USE_POSIX)) || \
    (defined(__STRICT_ANSI__) && !defined(_POSIX_C_SOURCE) && !defined(_XOPEN_SOURCE) && \
     !defined(_GNU_SOURCE) && !defined(_DEFAULT_SOURCE) && !defined(__APPLE__))
typedef jmp_buf __cob_jmp_buf_t;
#define __COB_SETJMP(env) setjmp(env)
#define __COB_LONGJMP(env, code) longjmp((env), (code))
#else
typedef sigjmp_buf __cob_jmp_buf_t;
#define __COB_SETJMP(env) sigsetjmp((env), 1)
#define __COB_LONGJMP(env, code) siglongjmp((env), (code))
#endif

__COB_INLINE_API void
__cob_siglongjmp_bridge(void *env_ptr, int code)
{
    __COB_LONGJMP(*(__cob_jmp_buf_t *)env_ptr, code);
}

__COB_INLINE_API int
cob_call_with_exception_check(const char *name, const int argc, void **argv)
{
    __cob_jmp_buf_t env;
    int jmp_code = __COB_SETJMP(env);
    if (jmp_code != 0) {
        return cob_leave_exception_check(jmp_code);
    }
    cob_enter_exception_check((void *)&env, __cob_siglongjmp_bridge);
    return cob_finish_exception_check(
        cob_call_checked_inner(name, argc, (void *const *)argv)
    );
}
#endif

__COB_INLINE_API int
cob_call_cobol(const char *name, const int argc, ...)
{
    void *args_buf[64];
    int n = argc < 0 ? 0 : (argc > 64 ? 64 : argc);
    va_list ap;
    int i;
    va_start(ap, argc);
    for (i = 0; i < n; ++i) {
        args_buf[i] = va_arg(ap, void *);
    }
    va_end(ap);
    return cob_call_c_host(name, n, (void *const *)args_buf);
}

__COB_INLINE_API int
cob_call_entry(const void *func, const int argc, ...)
{
    uintptr_t args_buf[64];
    int n = argc < 0 ? 0 : (argc > 64 ? 64 : argc);
    va_list ap;
    int i;
    va_start(ap, argc);
    for (i = 0; i < n; ++i) {
        args_buf[i] = va_arg(ap, uintptr_t);
    }
    va_end(ap);
    return cob_call_entry_vec(func, n, args_buf);
}

#define cob_init(argc, argv) cob_init_c_abi((argc), (char *const *)(argv))
#define cob_init_nomain(argc, argv) cob_init_c_abi((argc), (char *const *)(argv))
#define cob_tidy() cob_tidy_c_abi()
#define cob_call(name, argc, argv) cob_call_c_host((name), (argc), (void *const *)(argv))

/* Heap allocation and C-API parameter / field reflection. */
void *cob_malloc(size_t size);
void cob_free(void *ptr);
void *cob_alloc_base(size_t size, void **baseptr);

int cob_get_num_params(void);
int cob_get_name_line(char *prog_out, int *line_out);

int cob_get_param_type(int num);
int cob_get_param_digits(int num);
int cob_get_param_scale(int num);
int cob_get_param_size(int num);
int cob_get_param_sign(int num);
int cob_get_param_constant(int num);
int cob_get_param_right(int num);
cob_s64_t cob_get_s64_param(int num);
int cob_put_s64_param(int num, cob_s64_t val);
char *cob_get_picx_param(int num, void *charbuf, size_t len);
void cob_put_picx_param(int num, const char *str);
void *cob_get_grp_param(int num, void *buf, size_t len);
void cob_put_grp_param(int num, const void *buf, size_t len);
cob_field *cob_get_param_field(int num, const char *caller_name);

int cob_get_field_type(const cob_field *f);
int cob_get_field_digits(const cob_field *f);
int cob_get_field_scale(const cob_field *f);
int cob_get_field_size(const cob_field *f);
int cob_get_field_sign(const cob_field *f);
int cob_get_field_constant(const cob_field *f);
const char *cob_get_field_str(const cob_field *f, char *buffer, size_t size);
const char *cob_get_field_str_buffered(const cob_field *f);
int cob_put_field_str(const cob_field *f, const char *str);

int cob_get_field_value(const char *mod_name, const char *expr, size_t buflen, char *buf);
int cob_put_field_value(const char *mod_name, const char *expr, size_t buflen, const char *buf);
int cob_watch_field_value(const char *mod_name, const char *expr);
int cob_watch_check(char *mod_out, char *fld_out);

/* Exported built-in system routines callable from C. */
int CBL_AND(const uint8_t *src, uint8_t *dst, size_t length);
int CBL_OR(const uint8_t *src, uint8_t *dst, size_t length);
int CBL_NOR(const uint8_t *src, uint8_t *dst, size_t length);
int CBL_XOR(const uint8_t *src, uint8_t *dst, size_t length);
int CBL_IMP(const uint8_t *src, uint8_t *dst, size_t length);
int CBL_NIMP(const uint8_t *src, uint8_t *dst, size_t length);
int CBL_EQ(const uint8_t *src, uint8_t *dst, size_t length);
int CBL_NOT(uint8_t *dst, size_t length);
int CBL_TOUPPER(uint8_t *buf, size_t length);
int CBL_TOLOWER(uint8_t *buf, size_t length);
int CBL_OC_NANOSLEEP(const uint8_t *nanos_ptr);
int CBL_GC_FORK(void);
int CBL_GC_WAITPID(const uint8_t *pid_ptr);
int CBL_GC_HOSTED(void *out_ptr, const char *name);
int CBL_OC_HOSTED(void *out_ptr, const char *name);
int CBL_GC_GETOPT(
    const uint8_t *so,
    const uint8_t *lo,
    uint8_t *longind,
    int32_t long_only,
    uint8_t *ret_char,
    uint8_t *opt_val
);
int CBL_EXIT_PROC(const uint8_t *flag, void *proc_param);
int CBL_ERROR_PROC(const uint8_t *flag, void *proc_param);
int CBL_GET_PROGRAM_INFO(uint32_t func, void *param_block, char *name_buf, uint32_t *name_len);
int C_GETPID(void);
int C_PRINTABLE(uint8_t *buf, const uint8_t *repl_ptr);
int SYSTEM(const uint8_t *cmd);

/* Clean-room `cob_sys_*` C-ABI aliases for built-in `CBL_*` system routines. */
#define cob_sys_and          CBL_AND
#define cob_sys_or           CBL_OR
#define cob_sys_nor          CBL_NOR
#define cob_sys_xor          CBL_XOR
#define cob_sys_imp          CBL_IMP
#define cob_sys_nimp         CBL_NIMP
#define cob_sys_eq           CBL_EQ
#define cob_sys_not          CBL_NOT
#define cob_sys_toupper      CBL_TOUPPER
#define cob_sys_tolower      CBL_TOLOWER
#define cob_sys_oc_nanosleep CBL_OC_NANOSLEEP
#define cob_sys_hosted       CBL_GC_HOSTED
#define cob_sys_exit_proc    CBL_EXIT_PROC
#define cob_sys_error_proc   CBL_ERROR_PROC
#define cob_sys_getpid       C_GETPID
#define cob_sys_printable    C_PRINTABLE
#define cob_sys_system       SYSTEM

/* External File Handler (`EXTFH` / `-fcallfh`) 216-byte 64-bit `FCD3` control block & opcodes. */
#define LDCOMPX2(a) \
    ((unsigned int)((((unsigned int)((const unsigned char *)(a))[0]) << 8) \
                  |  ((unsigned int)((const unsigned char *)(a))[1])))
#define LDCOMPX4(a) \
    ((unsigned int)((((unsigned int)((const unsigned char *)(a))[0]) << 24) \
                  | (((unsigned int)((const unsigned char *)(a))[1]) << 16) \
                  | (((unsigned int)((const unsigned char *)(a))[2]) << 8) \
                  |  ((unsigned int)((const unsigned char *)(a))[3])))

#define ORG_LINE_SEQ             0
#define ORG_SEQ                  1
#define ORG_INDEXED              2
#define ORG_RELATIVE             3
#define ORG_DETERMINE            255

#define OPEN_INPUT               0x00
#define OPEN_OUTPUT              0x01
#define OPEN_IO                  0x02
#define OPEN_EXTEND              0x03
#define OPEN_NOT_OPEN            0x80

#define OTH_LINE_ADVANCE         0x01
#define OTH_MULTIPLE_REEL        0x02
#define OTH_NODETECTLOCK         0x04
#define OTH_DOLSREAD             0x08
#define OTH_EXTERNAL_NAME        0x10
#define OTH_NOT_OPTIONAL         0x20
#define OTH_OPTIONAL             0x80

#define OP_GETINFO               0x0006
#define OP_FLUSH                 0x0007
#define OP_OPEN_INPUT            0xFA00
#define OP_OPEN_OUTPUT           0xFA01
#define OP_OPEN_IO               0xFA02
#define OP_OPEN_EXTEND           0xFA03
#define OP_OPEN_INPUT_NOREWIND   0xFA04
#define OP_OPEN_OUTPUT_NOREWIND  0xFA05
#define OP_OPEN_INPUT_REVERSED   0xFA08
#define OP_UNLOCK                0xFA0E
#define OP_CLOSE                 0xFA80
#define OP_CLOSE_LOCK            0xFA81
#define OP_CLOSE_NO_REWIND       0xFA82
#define OP_CLOSE_REEL            0xFA84
#define OP_CLOSE_REMOVE          0xFA85
#define OP_CLOSE_NOREWIND        0xFA86
#define OP_READ_PREV_NO_LOCK     0xFA8C
#define OP_READ_SEQ_NO_LOCK      0xFA8D
#define OP_READ_RAN_NO_LOCK      0xFA8E
#define OP_READ_DIR_NO_LOCK      0xFA8F
#define OP_READ_POSITION         0xFA96
#define OP_READ_DIR              0xFAC9
#define OP_READ_DIR_KEPT_LOCK    0xFAD6
#define OP_READ_RAN_KEPT_LOCK    0xFAD7
#define OP_READ_SEQ_LOCK         0xFAD8
#define OP_READ_SEQ_KEPT_LOCK    0xFAD9
#define OP_READ_RAN_LOCK         0xFADA
#define OP_READ_DIR_LOCK         0xFADB
#define OP_COMMIT                0xFADC
#define OP_ROLLBACK              0xFADD
#define OP_READ_PREV_LOCK        0xFADE
#define OP_READ_PREV_KEPT_LOCK   0xFADF
#define OP_WRITE_BEFORE          0xFAE1
#define OP_WRITE_AFTER           0xFAE2
#define OP_WRITE_BEFORE_TAB      0xFAE3
#define OP_WRITE_AFTER_TAB       0xFAE4
#define OP_WRITE_BEFORE_PAGE     0xFAE5
#define OP_WRITE_AFTER_PAGE      0xFAE6
#define OP_START_EQ_ANY          0xFAE8
#define OP_START_EQ              0xFAE9
#define OP_START_GT              0xFAEA
#define OP_START_GE              0xFAEB
#define OP_WRITE                 0xFAF3
#define OP_REWRITE               0xFAF4
#define OP_READ_SEQ              0xFAF5
#define OP_READ_RAN              0xFAF6
#define OP_DELETE                0xFAF7
#define OP_DELETE_FILE           0xFAF8
#define OP_READ_PREV             0xFAF9
#define OP_START_LT              0xFAFE
#define OP_START_LE              0xFAFF

typedef struct __cob_fcd3 {
    unsigned char fileStatus[2];
    unsigned char fcdLen[2];
    unsigned char fcdVer;
    unsigned char fileOrg;
    unsigned char accessFlags;
    unsigned char openMode;
    unsigned char recordMode;
    unsigned char fileFormat;
    unsigned char deviceFlag;
    unsigned char lockAction;
    unsigned char compType;
    unsigned char blocking;
    unsigned char idxCacheSz;
    unsigned char percent;
    unsigned char blockSize[2];
    unsigned char flags1;
    unsigned char flags2;
    unsigned char mvsFlags;
    unsigned char fstatusType;
    unsigned char otherFlags;
    unsigned char transLog;
    unsigned char lockTypes;
    unsigned char fsFlags;
    unsigned char confFlags;
    unsigned char miscFlags;
    unsigned char confFlags2;
    unsigned char lockMode;
    unsigned char fsv2Flags;
    unsigned char idxCacheArea;
    unsigned char intFlags1;
    unsigned char intFlags2;
    unsigned char res3[14];
    unsigned char nlsId[2];
    unsigned char fsv2FileId[2];
    unsigned char retryOpenCount[2];
    unsigned char fnameLen[2];
    unsigned char idxNameLen[2];
    unsigned char retryCount[2];
    unsigned char refKey[2];
    unsigned char lineCount[2];
    unsigned char useFiles;
    unsigned char giveFiles;
    unsigned char effKeyLen[2];
    unsigned char res4[20];
    unsigned char curRecLen[4];
    unsigned char minRecLen[4];
    unsigned char maxRecLen[4];
    unsigned char fsv2SessionId[4];
    unsigned char res5[24];
    unsigned char relByteAdrs[8];
    unsigned char maxRelKey[8];
    void *fileHandle;
    char *recPtr;
    char *fnamePtr;
    char *idxNamePtr;
    void *kdbPtr;
    void *colPtr;
    void *fileDef;
    void *dfSortAddr;
    void *reservedPtr;
} FCD3;

int EXTFH(unsigned char *opcode, FCD3 *fcd);
void coblang_rt_register_callfh(int (*handler)(unsigned char *, FCD3 *));

#ifdef __cplusplus
}
#endif

#if defined(_MSC_VER)
#pragma warning(pop)
#endif

#endif /* COBLANG_RT_LIBCOB_H */
