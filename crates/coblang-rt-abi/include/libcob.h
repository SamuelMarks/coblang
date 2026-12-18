/**
 * @file libcob.h
 * @brief Clean-room C-ABI companion header for `libcoblang_rt`.
 *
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

/**
 * @struct __cob_field_attr
 * @brief Immutable type, digit, scale, flag, and picture descriptor for a `cob_field`.
 */
typedef struct __cob_field_attr {
    /** @brief `COB_TYPE_*` data category tag. */
    uint8_t field_type;
    /** @brief Total decimal digit capacity for numeric items (`0` for non-numeric). */
    uint8_t digits;
    /** @brief Decimal scale factor (digits right of assumed decimal point; negative for `P` scaling). */
    int16_t scale;
    /** @brief Bitmask of `COB_FLAG_*` representation attributes. */
    uint8_t flags;
    /** @brief Optional NUL-terminated editing `PICTURE` descriptor bytes (`NULL` when unedited). */
    const uint8_t *pic_ptr;
} cob_field_attr;

/**
 * @struct __cob_field
 * @brief Runtime descriptor pairing a byte buffer span with a `cob_field_attr`.
 */
typedef struct __cob_field {
    /** @brief Byte length of the underlying field storage buffer. */
    size_t size;
    /** @brief Pointer to the first storage byte of the COBOL data item. */
    uint8_t *data;
    /** @brief Pointer to the immutable field attribute metadata. */
    const cob_field_attr *attr;
} cob_field;

#define COB_FIELD_TYPE(f)   ((int)((f)->attr ? (f)->attr->field_type : COB_TYPE_ALPHANUMERIC))
#define COB_FIELD_DIGITS(f) ((int)((f)->attr ? (f)->attr->digits : 0))
#define COB_FIELD_SCALE(f)  ((int)((f)->attr ? (f)->attr->scale : 0))
#define COB_FIELD_FLAGS(f)  ((int)((f)->attr ? (f)->attr->flags : 0))
#define COB_FIELD_DATA(f)   ((f)->data)
#define COB_FIELD_SIZE(f)   ((f)->size)
#define COB_SET_FLD(v, p, s, a) do { (v).size = (size_t)(s); (v).data = (cob_u8_ptr)(p); (v).attr = (a); } while (0)

/**
 * @union __cob_call_union
 * @brief C17/C23 strict-prototype-safe union representing a resolved dynamic COBOL or C entry handle.
 */
typedef union __cob_call_union {
    /** @brief Zero-argument `int`-returning entry-point function pointer. */
    int (*funcint)(void);
    /** @brief Zero-argument `void *`-returning entry-point function pointer. */
    void *(*funcvoid)(void);
    /** @brief Opaque untyped entry-point address pointer. */
    void *funcnull;
    /** @brief Integer address representation preserving pointer width. */
    uintptr_t funcaddr;
} cob_call_union;

/**
 * @struct __cob_module
 * @brief Per-program activation frame pushed onto the runtime module call stack.
 */
typedef struct __cob_module {
    /** @brief Caller module frame deeper on the active call stack (`NULL` at root). */
    struct __cob_module *next;
    /** @brief NUL-terminated `PROGRAM-ID` or `FUNCTION-ID` string. */
    const char *module_name;
    /** @brief NUL-terminated compilation timestamp string. */
    const char *module_formatted_date;
    /** @brief NUL-terminated source file basename or path. */
    const char *module_source;
    /** @brief Entry-point function address of this module. */
    const void *module_entry;
    /** @brief Array of `cob_field *` actual parameter descriptors passed to the active call. */
    cob_field *const *cob_procedure_params;
    /** @brief Count of parameters passed to the active procedure invocation. */
    int32_t module_num_params;
    /** @brief Non-zero when EBCDIC sign overpunch encoding is active for this module. */
    uint8_t ebcdic_sign;
    /** @brief Active decimal-point character (`'.'` or `','`). */
    uint8_t decimal_point;
    /** @brief Active currency symbol byte (default `'$'`). */
    uint8_t currency_symbol;
    /** @brief Active numeric group separator character (`','` or `'.'`). */
    uint8_t numeric_separator;
    /** @brief Non-zero when environment variable filename mapping is enabled. */
    uint8_t flag_filename_mapping;
    /** @brief Non-zero when `BINARY` truncation to `PICTURE` digits is active. */
    uint8_t flag_binary_truncate;
    /** @brief Non-zero when pretty-formatted numeric `DISPLAY` is active. */
    uint8_t flag_pretty_display;
    /** @brief Non-zero when host sign nibble semantics are active. */
    uint8_t flag_host_sign;
} cob_module;

/**
 * @struct __cob_decimal
 * @brief Exact 256-bit fixed-scale decimal accumulator for `cob_decimal_*` C-API arithmetic.
 */
typedef struct __cob_decimal {
    /** @brief Little-endian 256-bit unsigned magnitude limbs (`limbs[0]` least significant). */
    uint64_t limbs[4];
    /** @brief Algebraic sign (`-1` negative, `0` zero, `+1` positive, or special NaN sentinel). */
    int32_t sign;
    /** @brief Base-10 fractional digit scale (`value = sign * magnitude * 10^(-scale)`). */
    int32_t scale;
} cob_decimal;

/**
 * @struct __cob_file
 * @brief Public C-ABI file connector descriptor summarizing an active COBOL `FD` handle.
 */
typedef struct __cob_file {
    /** @brief NUL-terminated COBOL `SELECT` file-connector name. */
    const char *select_name;
    /** @brief Pointer to the 2-byte `FILE STATUS` storage buffer. */
    uint8_t *file_status;
    /** @brief Field holding the `ASSIGN TO` external path or environment key. */
    cob_field *assign;
    /** @brief Field spanning the maximum `01` record storage area. */
    cob_field *record;
    /** @brief Optional `RECORD IS VARYING DEPENDING ON` length field (`NULL` when fixed). */
    cob_field *variable_record;
    /** @brief Minimum record length in bytes. */
    size_t record_min;
    /** @brief Maximum record length in bytes. */
    size_t record_max;
    /** @brief Underlying host or virtual descriptor slot (`-1` when closed). */
    int fd;
    /** @brief File organization code (`ORG_LINE_SEQ`, `ORG_SEQ`, `ORG_INDEXED`, `ORG_RELATIVE`). */
    uint8_t organization;
    /** @brief Access mode code (`SEQUENTIAL`, `RANDOM`, or `DYNAMIC`). */
    uint8_t access_mode;
    /** @brief Lock mode bitmask (`MANUAL`, `AUTOMATIC`, `EXCLUSIVE`). */
    uint8_t lock_mode;
    /** @brief Current open mode (`OPEN_INPUT`, `OPEN_OUTPUT`, `OPEN_IO`, `OPEN_EXTEND`, `OPEN_NOT_OPEN`). */
    uint8_t open_mode;
    /** @brief Non-zero when `SELECT OPTIONAL` was specified on the file connector. */
    uint8_t flag_optional;
} cob_file;

/** @brief Count of parameters passed to the most recent COBOL `CALL` / C-ABI invocation. */
COB_EXT_IMPORT int cob_call_params;

/**
 * @brief Returns a pointer to the currently active `cob_module` activation frame, or `NULL` when none is active.
 * @return Pointer to the top-of-stack `cob_module`, or `NULL`.
 */
cob_module *cob_current_module_ptr(void);
#define COB_MODULE_PTR (cob_current_module_ptr())

/**
 * @brief Returns the NUL-terminated `libcoblang_rt` compatibility version string (`"4.0.0"`).
 * @return Static NUL-terminated version string.
 */
const char *libcob_version(void);

/**
 * @brief Verifies caller compilation unit compatibility against the linked `libcoblang_rt` version.
 * @param prog NUL-terminated source file or program identifier requesting verification.
 * @param packver Expected major.minor package version string.
 * @param patchlev Expected minimum patch-level integer.
 * @return `0` when compatible, or non-zero on version mismatch.
 */
int cob_check_version(const char *prog, const char *packver, int patchlev);

/**
 * @brief Initializes the COBOL runtime environment and stores command-line arguments.
 * @param argc Argument count (`>= 0`).
 * @param argv Array of `argc` NUL-terminated argument strings (may be `NULL` when `argc == 0`).
 */
void cob_init(int argc, const char *const *argv);

/**
 * @brief Initializes the COBOL runtime from a C-hosted `main` entry point without taking over process exit.
 * @param argc Argument count (`>= 0`).
 * @param argv Array of `argc` NUL-terminated argument strings (may be `NULL` when `argc == 0`).
 */
void cob_init_nomain(int argc, const char *const *argv);

/**
 * @brief C-ABI entry point backing the `cob_init` and `cob_init_nomain` macros with mutable-char `argv`.
 * @param argc Argument count (`>= 0`).
 * @param argv Array of `argc` NUL-terminated argument strings (may be `NULL` when `argc == 0`).
 */
void cob_init_c_abi(int argc, char *const *argv);

/**
 * @brief Flushes open COBOL files, runs registered exit procedures, and tears down runtime state.
 * @return `0` on clean shutdown, or non-zero if teardown encountered an error.
 */
int cob_tidy(void);

/**
 * @brief C-ABI entry point backing the `cob_tidy()` macro teardown sequence.
 * @return `0` on clean shutdown, or non-zero on teardown error.
 */
int cob_tidy_c_abi(void);

/**
 * @brief Terminates the active COBOL run unit with exit status `status` after flushing open files.
 * @param status Process exit status code.
 */
void cob_stop_run(int status);

/**
 * @brief Invokes the runtime signal handler for signal number `signum`.
 * @param signum POSIX or ISO C signal number.
 */
void cob_sig_handler(int signum);

/**
 * @brief Configures a runtime stdio stream, trace file, or environment rescan option.
 * @param opt `COB_SET_RUNTIME_*` selector constant.
 * @param value Option-specific pointer argument (such as `FILE *` or `NULL`).
 */
void cob_set_runtime_option(int opt, void *value);

/**
 * @brief Looks up environment variable `name` in the runtime environment table and returns a heap copy.
 * @param name NUL-terminated environment variable name (`const char *` passed as `const void *`).
 * @return Newly allocated NUL-terminated value string (free with `cob_free` or `free`), or `NULL` if unset.
 */
char *cob_getenv(const void *name);

/**
 * @brief Removes environment variable `name` from the runtime environment overlay.
 * @param name NUL-terminated environment variable name (`const char *` passed as `const void *`).
 * @return `0` on success, or `-1` if `name` is invalid (`NULL`, empty, or contains `'='`).
 */
int cob_unsetenv(const void *name);

/**
 * @brief Returns the exit status recorded by the most recent `STOP RUN` or run-unit termination.
 * @return Last recorded 32-bit exit status code.
 */
int cob_last_exit_code(void);

/**
 * @brief Returns the diagnostic message string for the most recent runtime error, or `NULL` if none occurred.
 * @return Pointer to NUL-terminated error message, or `NULL`.
 */
const char *cob_last_runtime_error(void);

/**
 * @brief Appends a pre-formatted hint message `msg` to the runtime diagnostic log / stderr stream.
 * @param msg NUL-terminated hint message string.
 */
void cob_runtime_hint_msg(const char *msg);

/**
 * @brief Formats a `printf`-style runtime diagnostic hint and forwards it to `cob_runtime_hint_msg`.
 * @param fmt NUL-terminated `printf` format string (`NULL` is ignored).
 */
__COB_INLINE_API void
cob_runtime_hint(const char *fmt, ...)
{
    char buf[1024];
    va_list ap;
    if (!fmt) {
        return;
    }
    va_start(ap, fmt);
    (void)(vsnprintf)(buf, sizeof(buf), fmt, ap);
    va_end(ap);
    cob_runtime_hint_msg(buf);
}

/**
 * @brief Pushes `*module` onto the runtime module activation stack upon entering a COBOL or C module.
 * @param module Address of the caller's `cob_module *` slot.
 * @param cob_glob_ptr Optional output slot receiving the global runtime context pointer (`NULL` permitted).
 * @param num_params Count of procedure parameters passed into this activation.
 */
void cob_module_enter(cob_module **module, void **cob_glob_ptr, int num_params);

/**
 * @brief Pops `module` from the runtime module activation stack upon returning from a module.
 * @param module Module frame pointer previously activated via `cob_module_enter`.
 */
void cob_module_leave(cob_module *module);

/**
 * @brief Records the current source file, line, section, paragraph, and statement for stack traces.
 * @param sfile NUL-terminated source file name.
 * @param sline 1-based source line number.
 * @param csect NUL-terminated active `SECTION` name (or `""` / `NULL`).
 * @param cpara NUL-terminated active paragraph name (or `""` / `NULL`).
 * @param cstmt NUL-terminated COBOL verb name (or `""` / `NULL`).
 */
void cob_set_location(
    const char *sfile,
    uint32_t sline,
    const char *csect,
    const char *cpara,
    const char *cstmt
);

/**
 * @brief Executes COBOL `MOVE` conversion and editing rules from `src` into `dst`.
 * @param src Source `cob_field` descriptor.
 * @param dst Destination `cob_field` descriptor.
 */
void cob_move(const cob_field *src, cob_field *dst);

/**
 * @brief Compares `f1` and `f2` using COBOL category-aware comparison semantics.
 * @param f1 Left-hand `cob_field` operand.
 * @param f2 Right-hand `cob_field` operand.
 * @return Negative when `f1 < f2`, `0` when equal, or positive when `f1 > f2`.
 */
int cob_cmp(const cob_field *f1, const cob_field *f2);

/**
 * @brief Compares two numeric `cob_field` operands by exact algebraic decimal value.
 * @param f1 Left-hand numeric `cob_field` operand.
 * @param f2 Right-hand numeric `cob_field` operand.
 * @return Negative when `f1 < f2`, `0` when equal, or positive when `f1 > f2`.
 */
int cob_numeric_cmp(const cob_field *f1, const cob_field *f2);

/**
 * @brief Compares field `f1` against signed C integer `n`.
 * @param f1 Left-hand `cob_field` operand.
 * @param n Signed integer comparand.
 * @return Negative when `f1 < n`, `0` when equal, or positive when `f1 > n`.
 */
int cob_cmp_int(const cob_field *f1, int n);

/**
 * @brief Compares field `f1` against unsigned C integer `n`.
 * @param f1 Left-hand `cob_field` operand.
 * @param n Unsigned integer comparand.
 * @return Negative when `f1 < n`, `0` when equal, or positive when `f1 > n`.
 */
int cob_cmp_uint(const cob_field *f1, unsigned int n);

/**
 * @brief Extracts the truncated signed `int` value stored in `f`.
 * @param f Source numeric or display `cob_field`.
 * @return Signed C `int` representation of `f`.
 */
int cob_get_int(const cob_field *f);

/**
 * @brief Stores signed C `int` `n` into `f` using COBOL numeric conversion rules.
 * @param f Destination `cob_field`.
 * @param n Signed integer value to store.
 */
void cob_set_int(cob_field *f, int n);

/**
 * @brief Extracts the truncated signed 64-bit integer value stored in `f`.
 * @param f Source numeric or display `cob_field`.
 * @return Signed 64-bit integer value of `f`.
 */
int64_t cob_get_llint(const cob_field *f);

/**
 * @brief Stores signed 64-bit integer `n` into `f` using COBOL numeric conversion rules.
 * @param f Destination `cob_field`.
 * @param n Signed 64-bit integer value to store.
 */
void cob_set_llint(cob_field *f, int64_t n);

/**
 * @brief Adds signed integer `n` to numeric field `f` with `COB_STORE_*` rounding/overflow flags `opt`.
 * @param f In/out target numeric `cob_field`.
 * @param n Signed integer addend.
 * @param opt Bitmask of `COB_STORE_*` store options.
 * @return `0` on success, or non-zero on size-error overflow.
 */
int cob_add_int(cob_field *f, int n, int opt);

/**
 * @brief Subtracts signed integer `n` from numeric field `f` with `COB_STORE_*` options `opt`.
 * @param f In/out target numeric `cob_field`.
 * @param n Signed integer subtrahend.
 * @param opt Bitmask of `COB_STORE_*` store options.
 * @return `0` on success, or non-zero on size-error overflow.
 */
int cob_sub_int(cob_field *f, int n, int opt);

/**
 * @brief Queries the boolean state (`0` or `1`) of external COBOL `SWITCH` `index`.
 * @param index External switch index (`0..35`).
 * @return `1` when the switch is `ON`, or `0` when `OFF` / out of range.
 */
int cob_get_switch(int index);

/**
 * @brief Sets the boolean state of external COBOL `SWITCH` `index` to `status` (`0` = `OFF`, non-zero = `ON`).
 * @param index External switch index (`0..35`).
 * @param status Desired switch state (`0` or `1`).
 */
void cob_set_switch(int index, int status);

/**
 * @brief Initializes `cob_decimal` accumulator `d` to exact zero (`0 * 10^0`).
 * @param d Target `cob_decimal` accumulator.
 */
void cob_decimal_init(cob_decimal *d);

/**
 * @brief Resets `cob_decimal` accumulator `d` to exact zero.
 * @param d Target `cob_decimal` accumulator.
 */
void cob_decimal_clear(cob_decimal *d);

/**
 * @brief Loads signed 64-bit integer `n` with scale `0` into decimal accumulator `d`.
 * @param d Destination `cob_decimal` accumulator.
 * @param n Signed 64-bit integer value.
 */
void cob_decimal_set_llint(cob_decimal *d, int64_t n);

/**
 * @brief Loads unsigned 64-bit integer `n` with scale `0` into decimal accumulator `d`.
 * @param d Destination `cob_decimal` accumulator.
 * @param n Unsigned 64-bit integer value.
 */
void cob_decimal_set_ullint(cob_decimal *d, uint64_t n);

/**
 * @brief Decodes COBOL field `f` into exact 256-bit decimal accumulator `d`.
 * @param d Destination `cob_decimal` accumulator.
 * @param f Source `cob_field` descriptor.
 */
void cob_decimal_set_field(cob_decimal *d, const cob_field *f);

/**
 * @brief Stores decimal accumulator `d` into COBOL field `f` applying `COB_STORE_*` options `opt`.
 * @param d Source `cob_decimal` accumulator.
 * @param f Destination `cob_field` descriptor.
 * @param opt Bitmask of `COB_STORE_*` rounding and overflow options.
 * @return `0` on success, or non-zero on size-error overflow.
 */
int cob_decimal_get_field(const cob_decimal *d, cob_field *f, int opt);

/**
 * @brief Computes `d1 = d1 + d2` in exact 256-bit decimal arithmetic.
 * @param d1 In/out accumulator receiving the sum.
 * @param d2 Right-hand decimal addend.
 */
void cob_decimal_add(cob_decimal *d1, const cob_decimal *d2);

/**
 * @brief Computes `d1 = d1 - d2` in exact 256-bit decimal arithmetic.
 * @param d1 In/out accumulator receiving the difference.
 * @param d2 Right-hand decimal subtrahend.
 */
void cob_decimal_sub(cob_decimal *d1, const cob_decimal *d2);

/**
 * @brief Computes `d1 = d1 * d2` in exact 256-bit decimal arithmetic.
 * @param d1 In/out accumulator receiving the product.
 * @param d2 Right-hand decimal multiplier.
 */
void cob_decimal_mul(cob_decimal *d1, const cob_decimal *d2);

/**
 * @brief Computes `d1 = d1 / d2` (recording `EC-SIZE-ZERO-DIVIDE` if `d2 == 0`).
 * @param d1 In/out accumulator receiving the quotient.
 * @param d2 Right-hand decimal divisor.
 */
void cob_decimal_div(cob_decimal *d1, const cob_decimal *d2);

/**
 * @brief Computes `d1 = d1 ** d2` exponentiation.
 * @param d1 In/out base accumulator receiving the power result.
 * @param d2 Exponent decimal operand.
 */
void cob_decimal_pow(cob_decimal *d1, const cob_decimal *d2);

/**
 * @brief Compares two `cob_decimal` accumulators algebraically after scale alignment.
 * @param d1 Left-hand decimal operand.
 * @param d2 Right-hand decimal operand.
 * @return Negative when `d1 < d2`, `0` when equal, or positive when `d1 > d2`.
 */
int cob_decimal_cmp(const cob_decimal *d1, const cob_decimal *d2);

/**
 * @brief Formats and writes `varcnt` fields in `fields` to stdout (`to_stderr == 0`) or stderr.
 * @param to_stderr Non-zero to write to `stderr` (`SYSLST`/`SYSERR`), `0` for `stdout`.
 * @param newline Non-zero to append a trailing newline (`'
'`).
 * @param varcnt Number of `cob_field *` entries in `fields`.
 * @param fields Array of `varcnt` `const cob_field *` descriptors to output.
 */
void cob_display(int to_stderr, int newline, int varcnt, const cob_field *const *fields);

/**
 * @brief Reads one line from runtime `stdin` and stores it into `f` using `ACCEPT` padding rules.
 * @param f Destination `cob_field` receiving accepted input.
 */
void cob_accept(cob_field *f);

/**
 * @brief Populates `f` with the 6-digit current date (`YYMMDD`).
 * @param f Destination `cob_field`.
 */
void cob_accept_date(cob_field *f);

/**
 * @brief Populates `f` with the 8-digit current date (`YYYYMMDD`).
 * @param f Destination `cob_field`.
 */
void cob_accept_date_yyyymmdd(cob_field *f);

/**
 * @brief Populates `f` with the 5-digit Julian ordinal date (`YYDDD`).
 * @param f Destination `cob_field`.
 */
void cob_accept_day(cob_field *f);

/**
 * @brief Populates `f` with the 7-digit Julian ordinal date (`YYYYDDD`).
 * @param f Destination `cob_field`.
 */
void cob_accept_day_yyyyddd(cob_field *f);

/**
 * @brief Populates `f` with the 1-digit ISO day of week (`1` = Monday .. `7` = Sunday).
 * @param f Destination `cob_field`.
 */
void cob_accept_day_of_week(cob_field *f);

/**
 * @brief Populates `f` with the 8-digit current local time (`HHMMSScc`).
 * @param f Destination `cob_field`.
 */
void cob_accept_time(cob_field *f);

/**
 * @brief Stores the total command-line argument count (`ARGC - 1`) into `f`.
 * @param f Destination numeric or display `cob_field`.
 */
void cob_accept_arg_number(cob_field *f);

/**
 * @brief Stores the active command-line argument string (selected via `DISPLAY UPON ARGUMENT-NUMBER`) into `f`.
 * @param f Destination `cob_field`.
 */
void cob_accept_arg_value(cob_field *f);

/**
 * @brief Stores the space-joined command-line arguments after `argv[0]` into `f`.
 * @param f Destination `cob_field`.
 */
void cob_accept_command_line(cob_field *f);

/**
 * @brief Reads the environment variable previously selected via `DISPLAY ... UPON ENVIRONMENT-NAME` into `f`.
 * @param f Destination `cob_field`.
 */
void cob_accept_environment(cob_field *f);

/**
 * @brief Sets runtime environment variable `name` to string contents of `value`.
 * @param name Environment variable name field.
 * @param value Environment variable value field.
 */
void cob_set_environment(const cob_field *name, const cob_field *value);

/**
 * @brief Resolves dynamic COBOL or C entry symbol `name`, returning `NULL` (and recording an error) on miss.
 * @param name NUL-terminated target program or entry symbol name.
 * @return Resolved function/entry address as `void *`, or `NULL` if unresolved.
 */
void *cob_resolve(const char *name);

/**
 * @brief Raises the fatal unresolved-`CALL` runtime error handler after a failed `cob_resolve`.
 * @return Non-zero failure code (normally terminates run unit unless trapped).
 */
int cob_call_error(void);

/**
 * @brief Cancels dynamically loaded or active COBOL program `name`, resetting its Working-Storage on next call.
 * @param name NUL-terminated target program name.
 */
void cob_cancel(const char *name);

/**
 * @brief Cancels the COBOL program whose name is stored in `f` (`CANCEL identifier`).
 * @param f Field containing the target program name.
 */
void cob_cancel_field(const cob_field *f);

/**
 * @brief Resolves and invokes COBOL or C entry `name` with `argc` pointer arguments `argv`.
 * @param name NUL-terminated target entry name.
 * @param argc Number of arguments in `argv`.
 * @param argv Array of `argc` raw argument pointers.
 * @return Integer `RETURN-CODE` returned by the callee.
 */
int cob_call(const char *name, int argc, void *const *argv);

/**
 * @brief Resolves and invokes the program named in field `f` (using optional cached `call_handle`).
 * @param f Field containing the target program name.
 * @param call_handle Optional pre-resolved handle slot (`NULL` to resolve dynamically).
 * @param argc Number of arguments in `argv`.
 * @param argv Array of `argc` raw argument pointers.
 * @return Integer `RETURN-CODE` returned by the callee.
 */
int cob_call_field(const cob_field *f, const void *call_handle, int argc, void *const *argv);

/**
 * @brief C-host dispatcher backing `cob_call` and `cob_call_cobol` with automatic module frame setup.
 * @param name NUL-terminated target entry name.
 * @param argc Number of arguments in `argv`.
 * @param argv Array of `argc` raw argument pointers.
 * @return Integer `RETURN-CODE` returned by the callee.
 */
int cob_call_c_host(const char *name, int argc, void *const *argv);

/**
 * @brief Invokes COBOL program or function `name` and returns its integer return code (`cob_func` alias).
 * @param name NUL-terminated target entry name.
 * @param argc Number of arguments in `argv`.
 * @param argv Array of `argc` raw argument pointers.
 * @return Integer `RETURN-CODE` returned by the callee.
 */
int cob_func(const char *name, int argc, void *const *argv);

/**
 * @brief Invokes already-resolved function pointer `func` with `argc` `uintptr_t` arguments `argv`.
 * @param func Resolved function entry pointer.
 * @param argc Number of arguments in `argv` (`0..64`).
 * @param argv Array of `argc` pointer/integer-sized arguments.
 * @return Integer `RETURN-CODE` returned by `func`.
 */
int cob_call_entry_vec(const void *func, int argc, const uintptr_t *argv);

/**
 * @brief Pushes a non-local `setjmp` recovery frame so C callers survive `STOP RUN` / fatal exceptions.
 * @param jmp_env Opaque pointer to caller's `jmp_buf` / `sigjmp_buf` (`NULL` on WebAssembly).
 * @param jmp_fn Trampoline invoking `longjmp` / `siglongjmp` on `jmp_env` (`NULL` on WebAssembly).
 */
void cob_enter_exception_check(void *jmp_env, void (*jmp_fn)(void *, int));

/**
 * @brief Invokes `name` inside an active `cob_enter_exception_check` protected region.
 * @param name NUL-terminated target entry name.
 * @param argc Number of arguments in `argv`.
 * @param argv Array of `argc` raw argument pointers.
 * @return Integer `RETURN-CODE` returned by `name`.
 */
int cob_call_checked_inner(const char *name, int argc, void *const *argv);

/**
 * @brief Pops a normal-completion `cob_enter_exception_check` frame and forwards `call_rc`.
 * @param call_rc Return code produced by `cob_call_checked_inner`.
 * @return Normalized return status code (`call_rc` or latched exception code).
 */
int cob_finish_exception_check(int call_rc);

/**
 * @brief Cleans up runtime state after a non-local jump (`jmp_code != 0`) back to `cob_call_with_exception_check`.
 * @param jmp_code Non-zero jump code delivered by `longjmp` / `siglongjmp`.
 * @return Normalized non-zero exception/exit status code.
 */
int cob_leave_exception_check(int jmp_code);

#if defined(_WIN32)
/**
 * @brief Windows SEH / fiber-protected implementation of `cob_call_with_exception_check`.
 * @param name NUL-terminated target entry name.
 * @param argc Number of arguments in `argv`.
 * @param argv Array of `argc` raw argument pointers.
 * @return Callee return code, or latched exit/exception status if aborted.
 */
int cob_call_with_exception_check_win32(const char *name, int argc, void *const *argv);

/**
 * @brief Invokes COBOL entry `name` while trapping fatal runtime exceptions and `STOP RUN` on Windows.
 * @param name NUL-terminated target entry name.
 * @param argc Number of arguments in `argv`.
 * @param argv Mutable array of `argc` argument pointers.
 * @return Callee return code, or latched exit/exception status.
 */
__COB_INLINE_API int
cob_call_with_exception_check(const char *name, const int argc, void **argv)
{
    return cob_call_with_exception_check_win32(name, argc, (void *const *)argv);
}
#elif defined(__wasm__)
/**
 * @brief Invokes COBOL entry `name` under WebAssembly exception-checked status latching.
 * @param name NUL-terminated target entry name.
 * @param argc Number of arguments in `argv`.
 * @param argv Mutable array of `argc` argument pointers.
 * @return Callee return code, or latched exit/exception status.
 */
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

/**
 * @brief Internal bridge jumping back to `*(__cob_jmp_buf_t *)env_ptr` with status `code`.
 * @param env_ptr Pointer to the caller's saved `__cob_jmp_buf_t`.
 * @param code Non-zero jump status code.
 */
__COB_INLINE_API void
__cob_siglongjmp_bridge(void *env_ptr, int code)
{
    __COB_LONGJMP(*(__cob_jmp_buf_t *)env_ptr, code);
}

/**
 * @brief Invokes COBOL entry `name` while trapping fatal runtime exceptions and `STOP RUN` via `sigsetjmp`.
 * @param name NUL-terminated target entry name.
 * @param argc Number of arguments in `argv`.
 * @param argv Mutable array of `argc` argument pointers.
 * @return Callee return code, or latched exit/exception status if intercepted.
 */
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

/**
 * @brief Variadic helper packing up to 64 `void *` arguments and calling `cob_call_c_host(name, n, args)`.
 * @param name NUL-terminated target COBOL entry name.
 * @param argc Count of variadic `void *` arguments passed (`clamped to 0..64`).
 * @return Integer `RETURN-CODE` returned by `name`.
 */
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

/**
 * @brief Variadic helper packing up to 64 `uintptr_t` arguments and calling `cob_call_entry_vec(func, n, args)`.
 * @param func Resolved function entry pointer.
 * @param argc Count of variadic pointer/integer arguments passed (`clamped to 0..64`).
 * @return Integer `RETURN-CODE` returned by `func`.
 */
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

/**
 * @brief Allocates `size` zero-initialized bytes from the COBOL runtime heap (aborting run unit on OOM).
 * @param size Byte count to allocate.
 * @return Zero-initialized heap pointer (never `NULL` for valid allocations).
 */
void *cob_malloc(size_t size);

/**
 * @brief Releases heap memory `ptr` previously allocated by `cob_malloc` or `cob_getenv` (`NULL` is a no-op).
 * @param ptr Heap pointer to free (`NULL` permitted).
 */
void cob_free(void *ptr);

/**
 * @brief Allocates `size` zeroed bytes for a `BASED` data item and writes the address into `*baseptr`.
 * @param size Byte size to allocate.
 * @param baseptr Output pointer slot receiving the allocated base address.
 * @return Allocated base pointer (`*baseptr`).
 */
void *cob_alloc_base(size_t size, void **baseptr);

/**
 * @brief Returns the number of parameters passed to the active COBOL module (`PROCEDURE DIVISION USING`).
 * @return Active parameter count (`>= 0`), or `-1` if no module frame is active.
 */
int cob_get_num_params(void);

/**
 * @brief Copies the active COBOL program name and 1-based source line number into caller buffers.
 * @param prog_out Output character buffer for program name (may be `NULL`).
 * @param line_out Output integer slot for current source line number (may be `NULL`).
 * @return `0` when an active module exists, or non-zero if no module is active.
 */
int cob_get_name_line(char *prog_out, int *line_out);

/**
 * @brief Returns the `COB_TYPE_*` category code of 1-based procedure parameter `num`.
 * @param num 1-based parameter ordinal.
 * @return `COB_TYPE_*` tag, or `-1` if `num` is out of range or `OMITTED`.
 */
int cob_get_param_type(int num);

/**
 * @brief Returns the decimal digit count of 1-based procedure parameter `num`.
 * @param num 1-based parameter ordinal.
 * @return Digit count (`>= 0`), or `-1` if `num` is invalid.
 */
int cob_get_param_digits(int num);

/**
 * @brief Returns the decimal scale of 1-based procedure parameter `num`.
 * @param num 1-based parameter ordinal.
 * @return Signed decimal scale, or `0` / `-1` if `num` is invalid.
 */
int cob_get_param_scale(int num);

/**
 * @brief Returns the storage byte length of 1-based procedure parameter `num`.
 * @param num 1-based parameter ordinal.
 * @return Storage size in bytes, or `-1` if `num` is out of range or `OMITTED`.
 */
int cob_get_param_size(int num);

/**
 * @brief Returns `1` if 1-based procedure parameter `num` carries a signed numeric attribute, `0` if unsigned.
 * @param num 1-based parameter ordinal.
 * @return `1` when signed, `0` when unsigned, or `-1` if invalid.
 */
int cob_get_param_sign(int num);

/**
 * @brief Queries whether 1-based procedure parameter `num` was passed `BY CONTENT` / read-only constant.
 * @param num 1-based parameter ordinal.
 * @return `1` when constant (`BY CONTENT`), `0` when mutable (`BY REFERENCE`), or `-1` if invalid.
 */
int cob_get_param_constant(int num);

/**
 * @brief Queries whether 1-based procedure parameter `num` specifies `JUSTIFIED RIGHT`.
 * @param num 1-based parameter ordinal.
 * @return `1` when right-justified, `0` otherwise, or `-1` if invalid.
 */
int cob_get_param_right(int num);

/**
 * @brief Reads the signed 64-bit integer value of 1-based numeric parameter `num`.
 * @param num 1-based parameter ordinal.
 * @return Signed 64-bit integer value (or `0` when invalid).
 */
cob_s64_t cob_get_s64_param(int num);

/**
 * @brief Writes signed 64-bit integer `val` into 1-based numeric parameter `num`.
 * @param num 1-based parameter ordinal.
 * @param val Signed 64-bit integer value to store.
 * @return `0` on success, or non-zero if `num` is invalid or read-only.
 */
int cob_put_s64_param(int num, cob_s64_t val);

/**
 * @brief Copies 1-based alphanumeric parameter `num` (trimmed of trailing spaces) as a C string.
 * @param num 1-based parameter ordinal.
 * @param charbuf Caller destination buffer (`NULL` allocates a heap buffer of required size).
 * @param len Capacity of `charbuf` in bytes when `charbuf != NULL`.
 * @return Pointer to NUL-terminated string (`charbuf` or newly `cob_malloc`-allocated buffer), or `NULL` on error.
 */
char *cob_get_picx_param(int num, void *charbuf, size_t len);

/**
 * @brief Stores NUL-terminated C string `str` into 1-based alphanumeric parameter `num` with space padding.
 * @param num 1-based parameter ordinal.
 * @param str Source NUL-terminated string.
 */
void cob_put_picx_param(int num, const char *str);

/**
 * @brief Copies raw bytes of 1-based group/alphanumeric parameter `num` into `buf` (or a newly allocated buffer).
 * @param num 1-based parameter ordinal.
 * @param buf Destination byte buffer (`NULL` allocates a new heap buffer).
 * @param len Maximum number of bytes to copy when `buf != NULL`.
 * @return Pointer to destination byte buffer, or `NULL` if `num` is invalid.
 */
void *cob_get_grp_param(int num, void *buf, size_t len);

/**
 * @brief Copies `len` raw bytes from `buf` into 1-based group parameter `num` (space-padding trailing bytes).
 * @param num 1-based parameter ordinal.
 * @param buf Source raw byte buffer.
 * @param len Number of bytes in `buf`.
 */
void cob_put_grp_param(int num, const void *buf, size_t len);

/**
 * @brief Returns the underlying `cob_field *` descriptor for 1-based parameter `num`.
 * @param num 1-based parameter ordinal.
 * @param caller_name Optional NUL-terminated C caller name for diagnostic hints (`NULL` permitted).
 * @return Pointer to parameter `cob_field`, or `NULL` if `num` is out of range or `OMITTED`.
 */
cob_field *cob_get_param_field(int num, const char *caller_name);

/**
 * @brief Returns the `COB_TYPE_*` category tag of field `f`.
 * @param f Target `cob_field` descriptor.
 * @return `COB_TYPE_*` tag, or `-1` if `f == NULL`.
 */
int cob_get_field_type(const cob_field *f);

/**
 * @brief Returns the total decimal digit capacity of field `f`.
 * @param f Target `cob_field` descriptor.
 * @return Digit count (`>= 0`), or `-1` if `f == NULL`.
 */
int cob_get_field_digits(const cob_field *f);

/**
 * @brief Returns the signed decimal scale of field `f`.
 * @param f Target `cob_field` descriptor.
 * @return Signed scale factor, or `0` if `f == NULL`.
 */
int cob_get_field_scale(const cob_field *f);

/**
 * @brief Returns the storage byte length of field `f`.
 * @param f Target `cob_field` descriptor.
 * @return Byte size of `f`, or `-1` if `f == NULL`.
 */
int cob_get_field_size(const cob_field *f);

/**
 * @brief Queries whether field `f` has a signed numeric attribute (`COB_FLAG_HAVE_SIGN`).
 * @param f Target `cob_field` descriptor.
 * @return `1` when signed, `0` when unsigned, or `-1` if `f == NULL`.
 */
int cob_get_field_sign(const cob_field *f);

/**
 * @brief Queries whether field `f` is marked read-only constant.
 * @param f Target `cob_field` descriptor.
 * @return `1` when constant, `0` when mutable, or `-1` if `f == NULL`.
 */
int cob_get_field_constant(const cob_field *f);

/**
 * @brief Formats `f` as a NUL-terminated human-readable string into caller buffer `buffer` of capacity `size`.
 * @param f Source `cob_field` descriptor.
 * @param buffer Destination character buffer.
 * @param size Capacity of `buffer` in bytes (including trailing NUL).
 * @return `buffer` on success, or `NULL` if arguments are invalid.
 */
const char *cob_get_field_str(const cob_field *f, char *buffer, size_t size);

/**
 * @brief Formats `f` into an internal thread-local NUL-terminated scratch buffer.
 * @param f Source `cob_field` descriptor.
 * @return Pointer to internal NUL-terminated string representation, or `NULL` if `f == NULL`.
 */
const char *cob_get_field_str_buffered(const cob_field *f);

/**
 * @brief Parses NUL-terminated string `str` and stores the value into `f` using COBOL `MOVE` semantics.
 * @param f Target `cob_field` descriptor (cast internally to mutable storage).
 * @param str Source NUL-terminated string representation.
 * @return `0` on success, or non-zero if `f` or `str` is invalid.
 */
int cob_put_field_str(const cob_field *f, const char *str);

/**
 * @brief Evaluates debugger symbol expression `expr` in module `mod_name` and formats its value into `buf`.
 * @param mod_name Target module name (`NULL` selects the current active module).
 * @param expr NUL-terminated COBOL data-item or subscripted reference expression.
 * @param buflen Capacity of `buf` in bytes.
 * @param buf Output buffer receiving the NUL-terminated formatted value.
 * @return `0` on success, or non-zero if the symbol is not found.
 */
int cob_get_field_value(const char *mod_name, const char *expr, size_t buflen, char *buf);

/**
 * @brief Updates debugger symbol expression `expr` in module `mod_name` from formatted text `buf`.
 * @param mod_name Target module name (`NULL` selects the current active module).
 * @param expr NUL-terminated COBOL data-item or subscripted reference expression.
 * @param buflen Byte length of `buf`.
 * @param buf Source value text buffer.
 * @return `0` on success, or non-zero if the symbol cannot be resolved or modified.
 */
int cob_put_field_value(const char *mod_name, const char *expr, size_t buflen, const char *buf);

/**
 * @brief Registers a data-change watchpoint on symbol expression `expr` in module `mod_name`.
 * @param mod_name Target module name (`NULL` selects the current active module).
 * @param expr NUL-terminated COBOL data-item expression to watch.
 * @return `0` on success, or non-zero if the symbol is not found.
 */
int cob_watch_field_value(const char *mod_name, const char *expr);

/**
 * @brief Polls registered watchpoints and writes the first modified module/field name into caller buffers.
 * @param mod_out Output character buffer receiving the triggered module name (may be `NULL`).
 * @param fld_out Output character buffer receiving the triggered field expression (may be `NULL`).
 * @return `1` if a watched field changed since the last check, or `0` if unchanged.
 */
int cob_watch_check(char *mod_out, char *fld_out);

/**
 * @brief Computes bitwise `dst[i] &= src[i]` across `length` bytes (`CBL_AND`).
 * @param src Source byte buffer.
 * @param dst In/out destination byte buffer.
 * @param length Number of bytes to process.
 * @return `0` on success, or non-zero if pointers are invalid.
 */
int CBL_AND(const uint8_t *src, uint8_t *dst, size_t length);

/**
 * @brief Computes bitwise `dst[i] |= src[i]` across `length` bytes (`CBL_OR`).
 * @param src Source byte buffer.
 * @param dst In/out destination byte buffer.
 * @param length Number of bytes to process.
 * @return `0` on success, or non-zero if pointers are invalid.
 */
int CBL_OR(const uint8_t *src, uint8_t *dst, size_t length);

/**
 * @brief Computes bitwise `dst[i] = ~(dst[i] | src[i])` across `length` bytes (`CBL_NOR`).
 * @param src Source byte buffer.
 * @param dst In/out destination byte buffer.
 * @param length Number of bytes to process.
 * @return `0` on success, or non-zero if pointers are invalid.
 */
int CBL_NOR(const uint8_t *src, uint8_t *dst, size_t length);

/**
 * @brief Computes bitwise `dst[i] ^= src[i]` across `length` bytes (`CBL_XOR`).
 * @param src Source byte buffer.
 * @param dst In/out destination byte buffer.
 * @param length Number of bytes to process.
 * @return `0` on success, or non-zero if pointers are invalid.
 */
int CBL_XOR(const uint8_t *src, uint8_t *dst, size_t length);

/**
 * @brief Computes bitwise implication `dst[i] = (~src[i]) | dst[i]` across `length` bytes (`CBL_IMP`).
 * @param src Source antecedent byte buffer.
 * @param dst In/out consequent/destination byte buffer.
 * @param length Number of bytes to process.
 * @return `0` on success, or non-zero if pointers are invalid.
 */
int CBL_IMP(const uint8_t *src, uint8_t *dst, size_t length);

/**
 * @brief Computes bitwise non-implication `dst[i] = src[i] & (~dst[i])` across `length` bytes (`CBL_NIMP`).
 * @param src Source byte buffer.
 * @param dst In/out destination byte buffer.
 * @param length Number of bytes to process.
 * @return `0` on success, or non-zero if pointers are invalid.
 */
int CBL_NIMP(const uint8_t *src, uint8_t *dst, size_t length);

/**
 * @brief Computes bitwise equivalence `dst[i] = ~(src[i] ^ dst[i])` across `length` bytes (`CBL_EQ`).
 * @param src Source byte buffer.
 * @param dst In/out destination byte buffer.
 * @param length Number of bytes to process.
 * @return `0` on success, or non-zero if pointers are invalid.
 */
int CBL_EQ(const uint8_t *src, uint8_t *dst, size_t length);

/**
 * @brief Computes bitwise complement `dst[i] = ~dst[i]` across `length` bytes (`CBL_NOT`).
 * @param dst In/out byte buffer to invert.
 * @param length Number of bytes to process.
 * @return `0` on success, or non-zero if `dst == NULL`.
 */
int CBL_NOT(uint8_t *dst, size_t length);

/**
 * @brief Converts ASCII lowercase letters in `buf[0..length)` to uppercase in place (`CBL_TOUPPER`).
 * @param buf In/out character byte buffer.
 * @param length Number of bytes to convert.
 * @return `0` on success, or non-zero if `buf == NULL`.
 */
int CBL_TOUPPER(uint8_t *buf, size_t length);

/**
 * @brief Converts ASCII uppercase letters in `buf[0..length)` to lowercase in place (`CBL_TOLOWER`).
 * @param buf In/out character byte buffer.
 * @param length Number of bytes to convert.
 * @return `0` on success, or non-zero if `buf == NULL`.
 */
int CBL_TOLOWER(uint8_t *buf, size_t length);

/**
 * @brief Suspends execution for the nanosecond count encoded at `nanos_ptr` (`CBL_OC_NANOSLEEP`).
 * @param nanos_ptr Pointer to COBOL numeric or 64-bit integer nanosecond duration.
 * @return `0` on completion, or non-zero if interrupted or invalid.
 */
int CBL_OC_NANOSLEEP(const uint8_t *nanos_ptr);

/**
 * @brief Forks the active COBOL run unit (or spawns a deterministic WASI child replica) (`CBL_GC_FORK`).
 * @return `0` in the child process, positive child PID in the parent, or negative status on error.
 */
int CBL_GC_FORK(void);

/**
 * @brief Waits for child process PID encoded at `pid_ptr` and returns its exit status (`CBL_GC_WAITPID`).
 * @param pid_ptr Pointer to 4-byte child PID parameter.
 * @return Child exit code (`>= 0`), or negative error status.
 */
int CBL_GC_WAITPID(const uint8_t *pid_ptr);

/**
 * @brief Writes the host pointer/address for C standard variable `name` (`stdin`, `stdout`, `stderr`, `errno`, `tzname`) into `*out_ptr`.
 * @param out_ptr Output pointer slot receiving the hosted C symbol address.
 * @param name NUL-terminated or space-padded hosted symbol name.
 * @return `0` when `name` is recognized, or non-zero otherwise.
 */
int CBL_GC_HOSTED(void *out_ptr, const char *name);

/**
 * @brief Alias of `CBL_GC_HOSTED` providing OpenCOBOL `CBL_OC_HOSTED` compatibility.
 * @param out_ptr Output pointer slot receiving the hosted C symbol address.
 * @param name NUL-terminated or space-padded hosted symbol name.
 * @return `0` when `name` is recognized, or non-zero otherwise.
 */
int CBL_OC_HOSTED(void *out_ptr, const char *name);

/**
 * @brief Parses the next short or long command-line option according to `so` and `lo` (`CBL_GC_GETOPT`).
 * @param so Short-option specification string buffer.
 * @param lo Long-option table buffer (`NULL` when unused).
 * @param longind Output 4-byte index of matched long option (`NULL` permitted).
 * @param long_only Non-zero to enable `getopt_long_only` single-dash long-option matching.
 * @param ret_char Output buffer receiving the matched option character or code.
 * @param opt_val Output buffer receiving any option argument string.
 * @return Option status code (`-1` at end of options, `0`..`255` or status code).
 */
int CBL_GC_GETOPT(
    const uint8_t *so,
    const uint8_t *lo,
    uint8_t *longind,
    int32_t long_only,
    uint8_t *ret_char,
    uint8_t *opt_val
);

/**
 * @brief Registers or deregisters a run-unit termination callback (`CBL_EXIT_PROC`).
 * @param flag Action selector byte (`0` install, `1` remove, `2`/`3` priority variants).
 * @param proc_param Pointer to 2-pointer block `{ priority, function_ptr }`.
 * @return `0` on success, or non-zero on invalid flag or full table.
 */
int CBL_EXIT_PROC(const uint8_t *flag, void *proc_param);

/**
 * @brief Registers or deregisters a fatal runtime error callback (`CBL_ERROR_PROC`).
 * @param flag Action selector byte (`0` install, `1` remove).
 * @param proc_param Pointer to error procedure address block.
 * @return `0` on success, or non-zero on invalid argument.
 */
int CBL_ERROR_PROC(const uint8_t *flag, void *proc_param);

/**
 * @brief Queries call-stack module metadata (`CBL_GET_PROGRAM_INFO`).
 * @param func Function selector (`0` current program, `1` caller, etc.).
 * @param param_block Output parameter block structure.
 * @param name_buf Output buffer receiving the program name.
 * @param name_len In/out buffer capacity and written length in bytes.
 * @return `0` on success, or non-zero on invalid function code.
 */
int CBL_GET_PROGRAM_INFO(uint32_t func, void *param_block, char *name_buf, uint32_t *name_len);

/**
 * @brief Returns the current host (or virtual guest) process identifier (`C_GETPID`).
 * @return Positive process ID.
 */
int C_GETPID(void);

/**
 * @brief Replaces non-printable bytes in `buf` with replacement byte `*repl_ptr` (default `'.'`) (`C_PRINTABLE`).
 * @param buf In/out character buffer (length inferred from active parameter metadata or NUL).
 * @param repl_ptr Optional pointer to single replacement byte (`NULL` defaults to `'.'`).
 * @return `0` on success, or non-zero if `buf == NULL`.
 */
int C_PRINTABLE(uint8_t *buf, const uint8_t *repl_ptr);

/**
 * @brief Executes shell command string `cmd` via the host OS or WASI subprocess bridge (`SYSTEM`).
 * @param cmd NUL-terminated or active-parameter-bounded shell command string.
 * @return Command exit status code.
 */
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

/**
 * @struct __cob_fcd3
 * @brief Standard `EXTFH` File Control Description version 3 (`FCD3`, 216 bytes on 64-bit, 180 bytes on 32-bit).
 */
typedef struct __cob_fcd3 {
    /** @brief Two-character COBOL `FILE STATUS` return bytes (`'0'`,`'0'` on success). */
    unsigned char fileStatus[2];
    /** @brief Big-endian `COMP-X` 16-bit byte size of this `FCD3` structure. */
    unsigned char fcdLen[2];
    /** @brief `FCD` layout version number (`1` for `FCD3`). */
    unsigned char fcdVer;
    /** @brief File organization code (`ORG_LINE_SEQ`, `ORG_SEQ`, `ORG_INDEXED`, `ORG_RELATIVE`). */
    unsigned char fileOrg;
    /** @brief Access mode and dynamic/random indicator flags (`0` seq, `4` random, `8` dynamic). */
    unsigned char accessFlags;
    /** @brief Current open state (`OPEN_INPUT`, `OPEN_OUTPUT`, `OPEN_IO`, `OPEN_EXTEND`, `OPEN_NOT_OPEN`). */
    unsigned char openMode;
    /** @brief Record format mode (`0` fixed, `1` variable). */
    unsigned char recordMode;
    /** @brief Physical file container format selector. */
    unsigned char fileFormat;
    /** @brief Device/printer carriage-control classification flag. */
    unsigned char deviceFlag;
    /** @brief Requested per-operation record lock action. */
    unsigned char lockAction;
    /** @brief Data compression algorithm selector (`0` uncompressed). */
    unsigned char compType;
    /** @brief Block buffering factor. */
    unsigned char blocking;
    /** @brief Index page cache slot count hint. */
    unsigned char idxCacheSz;
    /** @brief Index page fill-percentage hint. */
    unsigned char percent;
    /** @brief Big-endian `COMP-X` 16-bit physical block size in bytes. */
    unsigned char blockSize[2];
    /** @brief Configuration bitflags byte 1. */
    unsigned char flags1;
    /** @brief Configuration bitflags byte 2. */
    unsigned char flags2;
    /** @brief Mainframe MVS compatibility bitflags. */
    unsigned char mvsFlags;
    /** @brief Extended file-status dialect selector. */
    unsigned char fstatusType;
    /** @brief Miscellaneous `OTH_*` attribute bitflags (`OTH_OPTIONAL`, `OTH_LINE_ADVANCE`, etc.). */
    unsigned char otherFlags;
    /** @brief Transaction logging / recovery indicator byte. */
    unsigned char transLog;
    /** @brief Supported record/file lock type bitmask. */
    unsigned char lockTypes;
    /** @brief Filesystem driver flags. */
    unsigned char fsFlags;
    /** @brief Extended configuration flags byte 1. */
    unsigned char confFlags;
    /** @brief Miscellaneous runtime flags. */
    unsigned char miscFlags;
    /** @brief Extended configuration flags byte 2. */
    unsigned char confFlags2;
    /** @brief Active `LOCK MODE` flags (`MANUAL`, `AUTOMATIC`, `EXCLUSIVE`, `MULTIPLE`). */
    unsigned char lockMode;
    /** @brief Fileshare V2 protocol flags. */
    unsigned char fsv2Flags;
    /** @brief Index cache arena identifier. */
    unsigned char idxCacheArea;
    /** @brief Internal EXTFH state flags byte 1. */
    unsigned char intFlags1;
    /** @brief Internal EXTFH state flags byte 2. */
    unsigned char intFlags2;
    /** @brief Reserved alignment padding block 3 (14 bytes). */
    unsigned char res3[14];
    /** @brief Big-endian 16-bit National Language Support locale identifier. */
    unsigned char nlsId[2];
    /** @brief Big-endian 16-bit Fileshare V2 file identifier. */
    unsigned char fsv2FileId[2];
    /** @brief Big-endian 16-bit open retry count. */
    unsigned char retryOpenCount[2];
    /** @brief Big-endian `COMP-X` 16-bit byte length of `fnamePtr`. */
    unsigned char fnameLen[2];
    /** @brief Big-endian `COMP-X` 16-bit byte length of `idxNamePtr`. */
    unsigned char idxNameLen[2];
    /** @brief Big-endian 16-bit lock contention retry count. */
    unsigned char retryCount[2];
    /** @brief Big-endian `COMP-X` 16-bit active key-of-reference index (`0` = primary key). */
    unsigned char refKey[2];
    /** @brief Big-endian 16-bit printer line counter. */
    unsigned char lineCount[2];
    /** @brief `SORT`/`MERGE` `USING` file count. */
    unsigned char useFiles;
    /** @brief `SORT`/`MERGE` `GIVING` file count. */
    unsigned char giveFiles;
    /** @brief Big-endian `COMP-X` 16-bit effective key prefix length for `START`. */
    unsigned char effKeyLen[2];
    /** @brief Reserved padding block 4 (20 bytes). */
    unsigned char res4[20];
    /** @brief Big-endian `COMP-X` 32-bit current record byte length. */
    unsigned char curRecLen[4];
    /** @brief Big-endian `COMP-X` 32-bit minimum record byte length. */
    unsigned char minRecLen[4];
    /** @brief Big-endian `COMP-X` 32-bit maximum record byte length. */
    unsigned char maxRecLen[4];
    /** @brief Big-endian 32-bit Fileshare V2 session identifier. */
    unsigned char fsv2SessionId[4];
    /** @brief Reserved padding block 5 (24 bytes). */
    unsigned char res5[24];
    /** @brief Big-endian `COMP-X` 64-bit relative byte address (`RBA`). */
    unsigned char relByteAdrs[8];
    /** @brief Big-endian `COMP-X` 64-bit active `RELATIVE KEY` / maximum relative record number. */
    unsigned char maxRelKey[8];
    /** @brief Opaque runtime file handle slot owned by `EXTFH`. */
    void *fileHandle;
    /** @brief Pointer to the caller's record data buffer (`curRecLen` / `maxRecLen` bytes). */
    char *recPtr;
    /** @brief Pointer to the external filename buffer (`fnameLen` bytes). */
    char *fnamePtr;
    /** @brief Pointer to the optional separate index filename buffer (`idxNameLen` bytes). */
    char *idxNamePtr;
    /** @brief Pointer to the `KDB` Key Definition Block describing indexed keys. */
    void *kdbPtr;
    /** @brief Pointer to custom collating sequence table (`NULL` for native ASCII/EBCDIC). */
    void *colPtr;
    /** @brief Opaque pointer to the owning runtime `cob_file` descriptor. */
    void *fileDef;
    /** @brief Optional DFSORT interface control address. */
    void *dfSortAddr;
    /** @brief Reserved pointer slot (`NULL`). */
    void *reservedPtr;
} FCD3;

/**
 * @brief Built-in External File Handler (`EXTFH`) executing big-endian 2-byte `opcode` on `fcd`.
 * @param opcode Pointer to big-endian 2-byte `OP_*` operation code.
 * @param fcd In/out `FCD3` File Control Description block.
 * @return `0` (updating `fcd->fileStatus` with the 2-byte COBOL status code).
 */
int EXTFH(unsigned char *opcode, FCD3 *fcd);

/**
 * @brief Registers a custom `-fcallfh` External File Handler callback intercepting file operations.
 * @param handler Custom `EXTFH`-compatible callback function (`NULL` restores default `EXTFH`).
 */
void coblang_rt_register_callfh(int (*handler)(unsigned char *, FCD3 *));

#ifdef __cplusplus
}
#endif

#if defined(_MSC_VER)
#pragma warning(pop)
#endif

#endif /* COBLANG_RT_LIBCOB_H */
