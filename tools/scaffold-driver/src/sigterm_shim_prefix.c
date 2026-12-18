/**
 * @file sigterm_shim_prefix.c
 * @brief Cross-platform header preamble and `CONTINUE AFTER` source-location table header
 * emitted ahead of `sigterm_shim_core.c` for `cobc -x` executable builds.
 */
#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#include <io.h>
#include <process.h>
#include <signal.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#define __COB_STRCASECMP _stricmp
#define __COB_STDERR_WRITE(buf, len) ((void)_write(2, (buf), (unsigned int)(len)))
#else
#define _DARWIN_C_SOURCE
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <unistd.h>
#ifdef __APPLE__
#include <crt_externs.h>
#endif
#define __COB_STRCASECMP strcasecmp
#define __COB_STDERR_WRITE(buf, len) do { ssize_t __wr = write(2, (buf), (len)); (void)__wr; } while (0)
#endif
#if defined(__i386__) && (defined(__GNUC__) || defined(__clang__))
#define __COB_SIG_ALIGN __attribute__((force_align_arg_pointer))
#else
#define __COB_SIG_ALIGN
#endif

/**
 * @struct __cob_ca_entry
 * @brief Source basename and 1-based line number of a `CONTINUE AFTER` statement.
 */
struct __cob_ca_entry {
    /** @brief Source file basename (`NULL` on the sentinel terminator row). */
    const char *file;
    /** @brief 1-based COBOL source line number (`0` on the sentinel terminator row). */
    int32_t line;
};

/** @brief Null-terminated table of `CONTINUE AFTER` statement locations in the linked executable. */
static const struct __cob_ca_entry __coblang_ca_tbl[] = {
