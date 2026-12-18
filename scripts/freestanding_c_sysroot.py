#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Clean-room freestanding C companion sysroot builder for `wasm32-unknown-unknown` and `wasm64-unknown-unknown`.

Generates minimal, standards-compliant ISO C17 / POSIX companion headers
(`<errno.h>`, `<stdio.h>`, `<stdlib.h>`, `<string.h>`, `<signal.h>`, `<dlfcn.h>`,
`<pthread.h>`, `<unistd.h>`) and compiles `crt1-command.o`, `crt1-reactor.o`, and
`libc.a` for both 32-bit `wasm32-unknown-unknown` and 64-bit `Memory64`
`wasm64-unknown-unknown` using `clang -ffreestanding -fno-builtin` and `llvm-ar`.
"""

from __future__ import annotations

import argparse
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Callable, Mapping, Sequence

FREESTANDING_WASM_TARGETS: tuple[str, ...] = (
    "wasm32-unknown-unknown",
    "wasm64-unknown-unknown",
)

ERRNO_H: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
#ifndef COBLANG_FREESTANDING_ERRNO_H
#define COBLANG_FREESTANDING_ERRNO_H

#ifdef __cplusplus
extern "C" {
#endif

extern int *__errno_location(void);
#define errno (*__errno_location())

#define EPERM        1
#define ENOENT       2
#define ESRCH        3
#define EINTR        4
#define EIO          5
#define ENXIO        6
#define E2BIG        7
#define ENOEXEC      8
#define EBADF        9
#define ECHILD      10
#define EAGAIN      11
#define ENOMEM      12
#define EACCES      13
#define EFAULT      14
#define EBUSY       16
#define EEXIST      17
#define EXDEV       18
#define ENODEV      19
#define ENOTDIR     20
#define EISDIR      21
#define EINVAL      22
#define ENFILE      23
#define EMFILE      24
#define ENOTTY      25
#define EFBIG       27
#define ENOSPC      28
#define ESPIPE      29
#define EROFS       30
#define EMLINK      31
#define EPIPE       32
#define EDOM        33
#define ERANGE      34
#define ENOSYS      38
#define ENOTEMPTY   39

#ifdef __cplusplus
}
#endif

#endif /* COBLANG_FREESTANDING_ERRNO_H */
"""

STDIO_H: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
#ifndef COBLANG_FREESTANDING_STDIO_H
#define COBLANG_FREESTANDING_STDIO_H

#include <stdarg.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define EOF (-1)
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
#define BUFSIZ 1024

typedef struct __coblang_freestanding_file {
    int fd;
    int eof_flag;
    int err_flag;
    int unget_byte;
} FILE;

extern FILE *coblang_rt_freestanding_stdio_stream(int which);
#define stdin  (coblang_rt_freestanding_stdio_stream(0))
#define stdout (coblang_rt_freestanding_stdio_stream(1))
#define stderr (coblang_rt_freestanding_stdio_stream(2))

int printf(const char *fmt, ...);
int fprintf(FILE *stream, const char *fmt, ...);
int sprintf(char *buf, const char *fmt, ...);
int snprintf(char *buf, size_t size, const char *fmt, ...);
int vprintf(const char *fmt, va_list ap);
int vfprintf(FILE *stream, const char *fmt, va_list ap);
int vsprintf(char *buf, const char *fmt, va_list ap);
int vsnprintf(char *buf, size_t size, const char *fmt, va_list ap);

int puts(const char *s);
int fputs(const char *s, FILE *stream);
int fputc(int c, FILE *stream);
int putc(int c, FILE *stream);
int putchar(int c);

int fgetc(FILE *stream);
int getc(FILE *stream);
int getchar(void);
int ungetc(int c, FILE *stream);
char *fgets(char *s, int size, FILE *stream);

FILE *fopen(const char *pathname, const char *mode);
int fclose(FILE *stream);
size_t fread(void *ptr, size_t size, size_t nmemb, FILE *stream);
size_t fwrite(const void *ptr, size_t size, size_t nmemb, FILE *stream);
int fseek(FILE *stream, long offset, int whence);
long ftell(FILE *stream);
void rewind(FILE *stream);
int fflush(FILE *stream);
int feof(FILE *stream);
int ferror(FILE *stream);
void clearerr(FILE *stream);
int fileno(FILE *stream);
void perror(const char *s);
int remove(const char *pathname);
int rename(const char *oldpath, const char *newpath);

#ifdef __cplusplus
}
#endif

#endif /* COBLANG_FREESTANDING_STDIO_H */
"""

STDLIB_H: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
#ifndef COBLANG_FREESTANDING_STDLIB_H
#define COBLANG_FREESTANDING_STDLIB_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define EXIT_SUCCESS 0
#define EXIT_FAILURE 1
#define RAND_MAX 0x7fffffff

void *malloc(size_t size);
void *calloc(size_t nmemb, size_t size);
void *realloc(void *ptr, size_t size);
void free(void *ptr);

void exit(int status) __attribute__((noreturn));
void _Exit(int status) __attribute__((noreturn));
void abort(void) __attribute__((noreturn));
char *getenv(const char *name);

int atoi(const char *nptr);
long atol(const char *nptr);
long long atoll(const char *nptr);
long strtol(const char *nptr, char **endptr, int base);
unsigned long strtoul(const char *nptr, char **endptr, int base);
long long strtoll(const char *nptr, char **endptr, int base);
unsigned long long strtoull(const char *nptr, char **endptr, int base);

int abs(int j);
long labs(long j);
long long llabs(long long j);
void qsort(void *base, size_t nmemb, size_t size, int (*compar)(const void *, const void *));

#ifdef __cplusplus
}
#endif

#endif /* COBLANG_FREESTANDING_STDLIB_H */
"""

STRING_H: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
#ifndef COBLANG_FREESTANDING_STRING_H
#define COBLANG_FREESTANDING_STRING_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

void *memcpy(void *dst, const void *src, size_t n);
void *memmove(void *dst, const void *src, size_t n);
void *memset(void *s, int c, size_t n);
int memcmp(const void *s1, const void *s2, size_t n);
void *memchr(const void *s, int c, size_t n);

size_t strlen(const char *s);
size_t strnlen(const char *s, size_t maxlen);
int strcmp(const char *s1, const char *s2);
int strncmp(const char *s1, const char *s2, size_t n);
char *strcpy(char *dst, const char *src);
char *strncpy(char *dst, const char *src, size_t n);
char *strcat(char *dst, const char *src);
char *strncat(char *dst, const char *src, size_t n);
char *strchr(const char *s, int c);
char *strrchr(const char *s, int c);
char *strstr(const char *haystack, const char *needle);
char *strdup(const char *s);
char *strerror(int errnum);

#ifdef __cplusplus
}
#endif

#endif /* COBLANG_FREESTANDING_STRING_H */
"""

SIGNAL_H: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
#ifndef COBLANG_FREESTANDING_SIGNAL_H
#define COBLANG_FREESTANDING_SIGNAL_H

#ifdef __cplusplus
extern "C" {
#endif

typedef int sig_atomic_t;
typedef void (*sighandler_t)(int);

#define SIGHUP    1
#define SIGINT    2
#define SIGQUIT   3
#define SIGILL    4
#define SIGTRAP   5
#define SIGABRT   6
#define SIGFPE    8
#define SIGKILL   9
#define SIGBUS   10
#define SIGSEGV  11
#define SIGPIPE  13
#define SIGALRM  14
#define SIGTERM  15

extern void __SIG_IGN(int);
extern void __SIG_ERR(int);

#define SIG_DFL ((sighandler_t)0)
#define SIG_IGN (&__SIG_IGN)
#define SIG_ERR (&__SIG_ERR)

sighandler_t signal(int sig, sighandler_t handler);
int raise(int sig);

#ifdef __cplusplus
}
#endif

#endif /* COBLANG_FREESTANDING_SIGNAL_H */
"""

DLFCN_H: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
#ifndef COBLANG_FREESTANDING_DLFCN_H
#define COBLANG_FREESTANDING_DLFCN_H

#ifdef __cplusplus
extern "C" {
#endif

#define RTLD_LOCAL   0
#define RTLD_LAZY    1
#define RTLD_NOW     2
#define RTLD_GLOBAL  256
#define RTLD_DEFAULT ((void *)0)

typedef long Lmid_t;
#define LM_ID_BASE  0L
#define LM_ID_NEWLM (-1L)

void *dlopen(const char *filename, int flags);
void *dlmopen(Lmid_t lmid, const char *filename, int flags);
void *dlsym(void *handle, const char *symbol);
int dlclose(void *handle);
char *dlerror(void);

#ifdef __cplusplus
}
#endif

#endif /* COBLANG_FREESTANDING_DLFCN_H */
"""

PTHREAD_H: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
#ifndef COBLANG_FREESTANDING_PTHREAD_H
#define COBLANG_FREESTANDING_PTHREAD_H

#ifdef __cplusplus
extern "C" {
#endif

typedef unsigned long pthread_t;
typedef struct { int __unused; } pthread_attr_t;
typedef struct { int __locked; } pthread_mutex_t;
typedef struct { int __unused; } pthread_mutexattr_t;

#define PTHREAD_MUTEX_INITIALIZER { 0 }

int pthread_create(
    pthread_t *thread,
    const pthread_attr_t *attr,
    void *(*start_routine)(void *),
    void *arg
);
int pthread_join(pthread_t thread, void **retval);
pthread_t pthread_self(void);

int pthread_mutex_init(pthread_mutex_t *mutex, const pthread_mutexattr_t *attr);
int pthread_mutex_destroy(pthread_mutex_t *mutex);
int pthread_mutex_lock(pthread_mutex_t *mutex);
int pthread_mutex_unlock(pthread_mutex_t *mutex);

#ifdef __cplusplus
}
#endif

#endif /* COBLANG_FREESTANDING_PTHREAD_H */
"""

UNISTD_H: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
#ifndef COBLANG_FREESTANDING_UNISTD_H
#define COBLANG_FREESTANDING_UNISTD_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef __PTRDIFF_TYPE__ ssize_t;

#define STDIN_FILENO  0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2

#define F_OK 0
#define X_OK 1
#define W_OK 2
#define R_OK 4

ssize_t read(int fd, void *buf, size_t count);
ssize_t write(int fd, const void *buf, size_t count);
int close(int fd);
int unlink(const char *pathname);

#ifdef __cplusplus
}
#endif

#endif /* COBLANG_FREESTANDING_UNISTD_H */
"""

CRT1_COMMAND_C: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
extern void __wasm_call_ctors(void);
extern int main(int argc, char **argv);
extern int coblang_rt_freestanding_invoke_main(int (*main_fn)(int, char **));
extern void coblang_rt_freestanding_exit(int code) __attribute__((noreturn));

__attribute__((export_name("_start")))
void _start(void) {
    __wasm_call_ctors();
    int rc = coblang_rt_freestanding_invoke_main(main);
    coblang_rt_freestanding_exit(rc);
}
"""

CRT1_REACTOR_C: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
extern void __wasm_call_ctors(void);

__attribute__((export_name("_initialize")))
void _initialize(void) {
    __wasm_call_ctors();
}
"""

FREESTANDING_LIBC_C: str = """\
/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
#include <errno.h>
#include <pthread.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern void *coblang_rt_freestanding_c_malloc(size_t size);
extern void *coblang_rt_freestanding_c_calloc(size_t nmemb, size_t size);
extern void *coblang_rt_freestanding_c_realloc(void *ptr, size_t new_size);
extern void coblang_rt_freestanding_c_free(void *ptr);
extern void coblang_rt_freestanding_exit(int code) __attribute__((noreturn));
extern int coblang_rt_freestanding_open(const char *pathname, const char *mode);
extern ssize_t coblang_rt_freestanding_read(int fd, void *buf, size_t count);
extern ssize_t coblang_rt_freestanding_write(int fd, const void *buf, size_t count);
extern int64_t coblang_rt_freestanding_seek(int fd, int64_t offset, int whence);
extern int coblang_rt_freestanding_close(int fd);
extern int coblang_rt_freestanding_unlink(const char *pathname);
extern int coblang_rt_freestanding_rename(const char *oldpath, const char *newpath);
extern char *coblang_rt_freestanding_getenv(const char *name);

void *memcpy(void *dst, const void *src, size_t n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    for (size_t i = 0; i < n; ++i) {
        d[i] = s[i];
    }
    return dst;
}

void *memmove(void *dst, const void *src, size_t n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    if (d == s || n == 0) {
        return dst;
    }
    if (d < s) {
        for (size_t i = 0; i < n; ++i) {
            d[i] = s[i];
        }
    } else {
        for (size_t i = n; i > 0; --i) {
            d[i - 1] = s[i - 1];
        }
    }
    return dst;
}

void *memset(void *s, int c, size_t n) {
    unsigned char *p = (unsigned char *)s;
    unsigned char v = (unsigned char)c;
    for (size_t i = 0; i < n; ++i) {
        p[i] = v;
    }
    return s;
}

int memcmp(const void *s1, const void *s2, size_t n) {
    const unsigned char *a = (const unsigned char *)s1;
    const unsigned char *b = (const unsigned char *)s2;
    for (size_t i = 0; i < n; ++i) {
        if (a[i] != b[i]) {
            return (int)a[i] - (int)b[i];
        }
    }
    return 0;
}

void *memchr(const void *s, int c, size_t n) {
    const unsigned char *p = (const unsigned char *)s;
    unsigned char target = (unsigned char)c;
    for (size_t i = 0; i < n; ++i) {
        if (p[i] == target) {
            return (void *)(uintptr_t)(p + i);
        }
    }
    return NULL;
}

size_t strlen(const char *s) {
    size_t len = 0;
    while (s[len] != '\\0') {
        ++len;
    }
    return len;
}

size_t strnlen(const char *s, size_t maxlen) {
    size_t len = 0;
    while (len < maxlen && s[len] != '\\0') {
        ++len;
    }
    return len;
}

int strcmp(const char *s1, const char *s2) {
    size_t i = 0;
    while (s1[i] != '\\0' && s1[i] == s2[i]) {
        ++i;
    }
    return (int)(unsigned char)s1[i] - (int)(unsigned char)s2[i];
}

int strncmp(const char *s1, const char *s2, size_t n) {
    for (size_t i = 0; i < n; ++i) {
        unsigned char a = (unsigned char)s1[i];
        unsigned char b = (unsigned char)s2[i];
        if (a != b || a == 0) {
            return (int)a - (int)b;
        }
    }
    return 0;
}

char *strcpy(char *dst, const char *src) {
    size_t i = 0;
    while ((dst[i] = src[i]) != '\\0') {
        ++i;
    }
    return dst;
}

char *strncpy(char *dst, const char *src, size_t n) {
    size_t i = 0;
    while (i < n && src[i] != '\\0') {
        dst[i] = src[i];
        ++i;
    }
    while (i < n) {
        dst[i] = '\\0';
        ++i;
    }
    return dst;
}

char *strcat(char *dst, const char *src) {
    size_t dlen = strlen(dst);
    strcpy(dst + dlen, src);
    return dst;
}

char *strncat(char *dst, const char *src, size_t n) {
    size_t dlen = strlen(dst);
    size_t i = 0;
    while (i < n && src[i] != '\\0') {
        dst[dlen + i] = src[i];
        ++i;
    }
    dst[dlen + i] = '\\0';
    return dst;
}

char *strchr(const char *s, int c) {
    char ch = (char)c;
    for (; *s != '\\0'; ++s) {
        if (*s == ch) {
            return (char *)(uintptr_t)s;
        }
    }
    return ch == '\\0' ? (char *)(uintptr_t)s : NULL;
}

char *strrchr(const char *s, int c) {
    const char *last = NULL;
    char ch = (char)c;
    for (; *s != '\\0'; ++s) {
        if (*s == ch) {
            last = s;
        }
    }
    if (ch == '\\0') {
        return (char *)(uintptr_t)s;
    }
    return (char *)(uintptr_t)last;
}

char *strstr(const char *haystack, const char *needle) {
    if (*needle == '\\0') {
        return (char *)(uintptr_t)haystack;
    }
    size_t nlen = strlen(needle);
    for (; *haystack != '\\0'; ++haystack) {
        if (*haystack == *needle && strncmp(haystack, needle, nlen) == 0) {
            return (char *)(uintptr_t)haystack;
        }
    }
    return NULL;
}

char *strdup(const char *s) {
    size_t n = strlen(s) + 1;
    char *p = (char *)malloc(n);
    if (p != NULL) {
        memcpy(p, s, n);
    }
    return p;
}

char *strerror(int errnum) {
    switch (errnum) {
        case 0: return (char *)(uintptr_t)"Success";
        case ENOENT: return (char *)(uintptr_t)"No such file or directory";
        case EACCES: return (char *)(uintptr_t)"Permission denied";
        case EEXIST: return (char *)(uintptr_t)"File exists";
        case EINVAL: return (char *)(uintptr_t)"Invalid argument";
        case ENOMEM: return (char *)(uintptr_t)"Cannot allocate memory";
        case EBADF: return (char *)(uintptr_t)"Bad file descriptor";
        default: return (char *)(uintptr_t)"I/O error";
    }
}

void *malloc(size_t size) {
    return coblang_rt_freestanding_c_malloc(size);
}

void *calloc(size_t nmemb, size_t size) {
    return coblang_rt_freestanding_c_calloc(nmemb, size);
}

void *realloc(void *ptr, size_t size) {
    return coblang_rt_freestanding_c_realloc(ptr, size);
}

void free(void *ptr) {
    coblang_rt_freestanding_c_free(ptr);
}

void exit(int status) {
    coblang_rt_freestanding_exit(status);
}

void _Exit(int status) {
    coblang_rt_freestanding_exit(status);
}

void abort(void) {
    coblang_rt_freestanding_exit(134);
}

char *getenv(const char *name) {
    return coblang_rt_freestanding_getenv(name);
}

static int __cob_is_space(char c) {
    return c == ' ' || c == '\\t' || c == '\\n' || c == '\\r' || c == '\\f' || c == '\\v';
}

static int __cob_digit_val(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'z') return 10 + (c - 'a');
    if (c >= 'A' && c <= 'Z') return 10 + (c - 'A');
    return 36;
}

unsigned long long strtoull(const char *nptr, char **endptr, int base) {
    const char *p = nptr;
    while (__cob_is_space(*p)) ++p;
    int neg = 0;
    if (*p == '-') { neg = 1; ++p; }
    else if (*p == '+') { ++p; }
    if ((base == 0 || base == 16) && p[0] == '0' && (p[1] == 'x' || p[1] == 'X')) {
        base = 16;
        p += 2;
    } else if (base == 0) {
        base = (p[0] == '0') ? 8 : 10;
    }
    unsigned long long acc = 0;
    int any = 0;
    while (*p != '\\0') {
        int d = __cob_digit_val(*p);
        if (d >= base) break;
        acc = acc * (unsigned long long)base + (unsigned long long)d;
        any = 1;
        ++p;
    }
    if (endptr != NULL) {
        *endptr = (char *)(uintptr_t)(any ? p : nptr);
    }
    return neg ? (0ULL - acc) : acc;
}

long long strtoll(const char *nptr, char **endptr, int base) {
    const char *p = nptr;
    while (__cob_is_space(*p)) ++p;
    int neg = 0;
    if (*p == '-') { neg = 1; ++p; }
    else if (*p == '+') { ++p; }
    char *end_u = NULL;
    unsigned long long mag = strtoull(p, &end_u, base);
    if (endptr != NULL) {
        *endptr = (end_u == p) ? (char *)(uintptr_t)nptr : end_u;
    }
    return neg ? -(long long)mag : (long long)mag;
}

long strtol(const char *nptr, char **endptr, int base) {
    return (long)strtoll(nptr, endptr, base);
}

unsigned long strtoul(const char *nptr, char **endptr, int base) {
    return (unsigned long)strtoull(nptr, endptr, base);
}

int atoi(const char *nptr) { return (int)strtol(nptr, NULL, 10); }
long atol(const char *nptr) { return strtol(nptr, NULL, 10); }
long long atoll(const char *nptr) { return strtoll(nptr, NULL, 10); }

int abs(int j) { return j < 0 ? -j : j; }
long labs(long j) { return j < 0 ? -j : j; }
long long llabs(long long j) { return j < 0 ? -j : j; }

void qsort(void *base, size_t nmemb, size_t size, int (*compar)(const void *, const void *)) {
    if (nmemb < 2 || size == 0) return;
    unsigned char *arr = (unsigned char *)base;
    for (size_t i = 1; i < nmemb; ++i) {
        size_t j = i;
        while (j > 0 && compar(arr + (j - 1) * size, arr + j * size) > 0) {
            unsigned char *a = arr + (j - 1) * size;
            unsigned char *b = arr + j * size;
            for (size_t k = 0; k < size; ++k) {
                unsigned char t = a[k];
                a[k] = b[k];
                b[k] = t;
            }
            --j;
        }
    }
}

typedef struct {
    char *dst;
    size_t cap;
    size_t len;
} __cob_fmt_sink;

static void __cob_sink_putc(__cob_fmt_sink *s, char c) {
    if (s->dst != NULL && s->cap > 0 && s->len + 1 < s->cap) {
        s->dst[s->len] = c;
    }
    s->len += 1;
}

static void __cob_sink_pad(__cob_fmt_sink *s, char pad, int count) {
    for (int i = 0; i < count; ++i) {
        __cob_sink_putc(s, pad);
    }
}

static void __cob_fmt_uint(
    __cob_fmt_sink *sink,
    unsigned long long val,
    unsigned int base,
    int upper,
    char sign_ch,
    const char *alt_prefix,
    int left_adj,
    int zero_pad,
    int width,
    int prec
) {
    char rev[64];
    int n = 0;
    const char *digits = upper ? "0123456789ABCDEF" : "0123456789abcdef";
    if (!(val == 0 && prec == 0)) {
        do {
            rev[n++] = digits[val % base];
            val /= base;
        } while (val != 0 && n < 64);
    }
    int zero_prec = (prec > n) ? (prec - n) : 0;
    int pfx_len = (sign_ch != '\\0' ? 1 : 0) + (int)strlen(alt_prefix);
    int body_len = pfx_len + zero_prec + n;
    int pad_len = (width > body_len) ? (width - body_len) : 0;
    if (!left_adj && (!zero_pad || prec >= 0)) {
        __cob_sink_pad(sink, ' ', pad_len);
    }
    if (sign_ch != '\\0') {
        __cob_sink_putc(sink, sign_ch);
    }
    for (size_t i = 0; alt_prefix[i] != '\\0'; ++i) {
        __cob_sink_putc(sink, alt_prefix[i]);
    }
    if (!left_adj && zero_pad && prec < 0) {
        __cob_sink_pad(sink, '0', pad_len);
    }
    __cob_sink_pad(sink, '0', zero_prec);
    while (n > 0) {
        __cob_sink_putc(sink, rev[--n]);
    }
    if (left_adj) {
        __cob_sink_pad(sink, ' ', pad_len);
    }
}

int vsnprintf(char *buf, size_t size, const char *fmt, va_list ap) {
    __cob_fmt_sink sink = { buf, size, 0 };
    const char *p = fmt;
    while (*p != '\\0') {
        if (*p != '%') {
            __cob_sink_putc(&sink, *p++);
            continue;
        }
        ++p;
        if (*p == '%') {
            __cob_sink_putc(&sink, *p++);
            continue;
        }
        int left_adj = 0, plus_sign = 0, space_sign = 0, alt_form = 0, zero_pad = 0;
        for (;;) {
            if (*p == '-') { left_adj = 1; ++p; }
            else if (*p == '+') { plus_sign = 1; ++p; }
            else if (*p == ' ') { space_sign = 1; ++p; }
            else if (*p == '#') { alt_form = 1; ++p; }
            else if (*p == '0') { zero_pad = 1; ++p; }
            else break;
        }
        int width = 0;
        if (*p == '*') {
            width = va_arg(ap, int);
            if (width < 0) { left_adj = 1; width = -width; }
            ++p;
        } else {
            while (*p >= '0' && *p <= '9') {
                width = width * 10 + (*p - '0');
                ++p;
            }
        }
        int prec = -1;
        if (*p == '.') {
            ++p;
            if (*p == '*') {
                prec = va_arg(ap, int);
                if (prec < 0) prec = -1;
                ++p;
            } else {
                prec = 0;
                while (*p >= '0' && *p <= '9') {
                    prec = prec * 10 + (*p - '0');
                    ++p;
                }
            }
        }
        int len_mod = 0; /* 1=hh, 2=h, 3=l, 4=ll, 5=z, 6=t */
        if (*p == 'h') {
            ++p;
            if (*p == 'h') { len_mod = 1; ++p; } else { len_mod = 2; }
        } else if (*p == 'l') {
            ++p;
            if (*p == 'l') { len_mod = 4; ++p; } else { len_mod = 3; }
        } else if (*p == 'z') {
            len_mod = 5; ++p;
        } else if (*p == 't') {
            len_mod = 6; ++p;
        }
        char spec = *p;
        if (spec == '\\0') break;
        ++p;
        if (spec == 'd' || spec == 'i') {
            long long sv = 0;
            if (len_mod == 4) sv = va_arg(ap, long long);
            else if (len_mod == 3) sv = va_arg(ap, long);
            else if (len_mod == 5 || len_mod == 6) sv = (long long)va_arg(ap, ssize_t);
            else sv = va_arg(ap, int);
            char sign_ch = '\\0';
            unsigned long long uv = 0;
            if (sv < 0) {
                sign_ch = '-';
                uv = 0ULL - (unsigned long long)sv;
            } else {
                uv = (unsigned long long)sv;
                if (plus_sign) sign_ch = '+';
                else if (space_sign) sign_ch = ' ';
            }
            __cob_fmt_uint(&sink, uv, 10, 0, sign_ch, "", left_adj, zero_pad, width, prec);
        } else if (spec == 'u' || spec == 'x' || spec == 'X' || spec == 'o') {
            unsigned long long uv = 0;
            if (len_mod == 4) uv = va_arg(ap, unsigned long long);
            else if (len_mod == 3) uv = va_arg(ap, unsigned long);
            else if (len_mod == 5) uv = (unsigned long long)va_arg(ap, size_t);
            else uv = va_arg(ap, unsigned int);
            unsigned int base = (spec == 'o') ? 8U : ((spec == 'u') ? 10U : 16U);
            const char *pfx = "";
            if (alt_form && uv != 0) {
                if (spec == 'x') pfx = "0x";
                else if (spec == 'X') pfx = "0X";
                else if (spec == 'o') pfx = "0";
            }
            __cob_fmt_uint(&sink, uv, base, spec == 'X', '\\0', pfx, left_adj, zero_pad, width, prec);
        } else if (spec == 'p') {
            uintptr_t pv = (uintptr_t)va_arg(ap, void *);
            __cob_fmt_uint(&sink, (unsigned long long)pv, 16, 0, '\\0', "0x", left_adj, 0, width, -1);
        } else if (spec == 'c') {
            char ch = (char)va_arg(ap, int);
            int pad = (width > 1) ? (width - 1) : 0;
            if (!left_adj) __cob_sink_pad(&sink, ' ', pad);
            __cob_sink_putc(&sink, ch);
            if (left_adj) __cob_sink_pad(&sink, ' ', pad);
        } else if (spec == 's') {
            const char *sv = va_arg(ap, const char *);
            if (sv == NULL) sv = "(null)";
            size_t slen = (prec >= 0) ? strnlen(sv, (size_t)prec) : strlen(sv);
            int pad = (width > (int)slen) ? (width - (int)slen) : 0;
            if (!left_adj) __cob_sink_pad(&sink, ' ', pad);
            for (size_t i = 0; i < slen; ++i) {
                __cob_sink_putc(&sink, sv[i]);
            }
            if (left_adj) __cob_sink_pad(&sink, ' ', pad);
        }
    }
    if (buf != NULL && size > 0) {
        size_t term = (sink.len < size) ? sink.len : (size - 1);
        buf[term] = '\\0';
    }
    return (int)sink.len;
}

int snprintf(char *buf, size_t size, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int r = vsnprintf(buf, size, fmt, ap);
    va_end(ap);
    return r;
}

int vsprintf(char *buf, const char *fmt, va_list ap) {
    return vsnprintf(buf, (size_t)-1 >> 1, fmt, ap);
}

int sprintf(char *buf, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int r = vsprintf(buf, fmt, ap);
    va_end(ap);
    return r;
}

int vfprintf(FILE *stream, const char *fmt, va_list ap) {
    char stack_buf[2048];
    va_list ap_copy;
    va_copy(ap_copy, ap);
    int needed = vsnprintf(stack_buf, sizeof(stack_buf), fmt, ap);
    if (needed < 0) {
        va_end(ap_copy);
        return -1;
    }
    if ((size_t)needed < sizeof(stack_buf)) {
        va_end(ap_copy);
        size_t wr = fwrite(stack_buf, 1, (size_t)needed, stream);
        return (wr == (size_t)needed) ? needed : -1;
    }
    size_t cap = (size_t)needed + 1;
    char *heap_buf = (char *)malloc(cap);
    if (heap_buf == NULL) {
        va_end(ap_copy);
        return -1;
    }
    vsnprintf(heap_buf, cap, fmt, ap_copy);
    va_end(ap_copy);
    size_t wr = fwrite(heap_buf, 1, (size_t)needed, stream);
    free(heap_buf);
    return (wr == (size_t)needed) ? needed : -1;
}

int fprintf(FILE *stream, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int r = vfprintf(stream, fmt, ap);
    va_end(ap);
    return r;
}

int vprintf(const char *fmt, va_list ap) {
    return vfprintf(stdout, fmt, ap);
}

int printf(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int r = vfprintf(stdout, fmt, ap);
    va_end(ap);
    return r;
}

size_t fwrite(const void *ptr, size_t size, size_t nmemb, FILE *stream) {
    if (stream == NULL || size == 0 || nmemb == 0) return 0;
    size_t total = size * nmemb;
    ssize_t wr = coblang_rt_freestanding_write(stream->fd, ptr, total);
    if (wr < 0) {
        stream->err_flag = 1;
        return 0;
    }
    return (size_t)wr / size;
}

size_t fread(void *ptr, size_t size, size_t nmemb, FILE *stream) {
    if (stream == NULL || size == 0 || nmemb == 0) return 0;
    size_t total = size * nmemb;
    unsigned char *dst = (unsigned char *)ptr;
    size_t got = 0;
    if (stream->unget_byte >= 0 && total > 0) {
        dst[0] = (unsigned char)stream->unget_byte;
        stream->unget_byte = -1;
        got = 1;
    }
    while (got < total) {
        ssize_t rd = coblang_rt_freestanding_read(stream->fd, dst + got, total - got);
        if (rd < 0) {
            stream->err_flag = 1;
            break;
        }
        if (rd == 0) {
            stream->eof_flag = 1;
            break;
        }
        got += (size_t)rd;
    }
    return got / size;
}

int fputc(int c, FILE *stream) {
    unsigned char ch = (unsigned char)c;
    return (fwrite(&ch, 1, 1, stream) == 1) ? (int)ch : EOF;
}

int putc(int c, FILE *stream) { return fputc(c, stream); }
int putchar(int c) { return fputc(c, stdout); }

int fputs(const char *s, FILE *stream) {
    size_t len = strlen(s);
    if (len == 0) return 0;
    return (fwrite(s, 1, len, stream) == len) ? 0 : EOF;
}

int puts(const char *s) {
    if (fputs(s, stdout) == EOF) return EOF;
    return (fputc('\\n', stdout) == EOF) ? EOF : 0;
}

int fgetc(FILE *stream) {
    unsigned char ch = 0;
    return (fread(&ch, 1, 1, stream) == 1) ? (int)ch : EOF;
}

int getc(FILE *stream) { return fgetc(stream); }
int getchar(void) { return fgetc(stdin); }

int ungetc(int c, FILE *stream) {
    if (stream == NULL || c == EOF) return EOF;
    stream->unget_byte = c & 0xff;
    stream->eof_flag = 0;
    return stream->unget_byte;
}

char *fgets(char *s, int size, FILE *stream) {
    if (stream == NULL || s == NULL || size <= 0) return NULL;
    int pos = 0;
    while (pos + 1 < size) {
        int ch = fgetc(stream);
        if (ch == EOF) {
            if (pos == 0) return NULL;
            break;
        }
        s[pos++] = (char)ch;
        if (ch == '\\n') break;
    }
    s[pos] = '\\0';
    return s;
}

FILE *fopen(const char *pathname, const char *mode) {
    int fd = coblang_rt_freestanding_open(pathname, mode);
    if (fd < 0) return NULL;
    FILE *fp = (FILE *)malloc(sizeof(FILE));
    if (fp == NULL) {
        coblang_rt_freestanding_close(fd);
        return NULL;
    }
    fp->fd = fd;
    fp->eof_flag = 0;
    fp->err_flag = 0;
    fp->unget_byte = -1;
    return fp;
}

int fclose(FILE *stream) {
    if (stream == NULL) return EOF;
    int fd = stream->fd;
    if (fd >= 3) {
        coblang_rt_freestanding_close(fd);
        free(stream);
    }
    return 0;
}

int fseek(FILE *stream, long offset, int whence) {
    if (stream == NULL) return -1;
    int64_t r = coblang_rt_freestanding_seek(stream->fd, (int64_t)offset, whence);
    if (r < 0) return -1;
    stream->eof_flag = 0;
    stream->unget_byte = -1;
    return 0;
}

long ftell(FILE *stream) {
    if (stream == NULL) return -1L;
    return (long)coblang_rt_freestanding_seek(stream->fd, 0, SEEK_CUR);
}

void rewind(FILE *stream) {
    if (stream != NULL) {
        (void)fseek(stream, 0L, SEEK_SET);
        stream->err_flag = 0;
    }
}

int fflush(FILE *stream) {
    (void)stream;
    return 0;
}

int feof(FILE *stream) { return stream != NULL ? stream->eof_flag : 0; }
int ferror(FILE *stream) { return stream != NULL ? stream->err_flag : 0; }
void clearerr(FILE *stream) {
    if (stream != NULL) {
        stream->eof_flag = 0;
        stream->err_flag = 0;
    }
}
int fileno(FILE *stream) { return stream != NULL ? stream->fd : -1; }

void perror(const char *s) {
    if (s != NULL && *s != '\\0') {
        fprintf(stderr, "%s: %s\\n", s, strerror(errno));
    } else {
        fprintf(stderr, "%s\\n", strerror(errno));
    }
}

int remove(const char *pathname) {
    return coblang_rt_freestanding_unlink(pathname);
}

int rename(const char *oldpath, const char *newpath) {
    return coblang_rt_freestanding_rename(oldpath, newpath);
}

ssize_t read(int fd, void *buf, size_t count) {
    return coblang_rt_freestanding_read(fd, buf, count);
}

ssize_t write(int fd, const void *buf, size_t count) {
    return coblang_rt_freestanding_write(fd, buf, count);
}

int close(int fd) {
    return coblang_rt_freestanding_close(fd);
}

int unlink(const char *pathname) {
    return coblang_rt_freestanding_unlink(pathname);
}

int pthread_mutex_init(pthread_mutex_t *mutex, const pthread_mutexattr_t *attr) {
    (void)attr;
    if (mutex != NULL) mutex->__locked = 0;
    return 0;
}

int pthread_mutex_destroy(pthread_mutex_t *mutex) {
    if (mutex != NULL) mutex->__locked = 0;
    return 0;
}

int pthread_mutex_lock(pthread_mutex_t *mutex) {
    if (mutex != NULL) mutex->__locked = 1;
    return 0;
}

int pthread_mutex_unlock(pthread_mutex_t *mutex) {
    if (mutex != NULL) mutex->__locked = 0;
    return 0;
}
"""

FREESTANDING_HEADERS: tuple[tuple[str, str], ...] = (
    ("errno.h", ERRNO_H),
    ("stdio.h", STDIO_H),
    ("stdlib.h", STDLIB_H),
    ("string.h", STRING_H),
    ("signal.h", SIGNAL_H),
    ("dlfcn.h", DLFCN_H),
    ("pthread.h", PTHREAD_H),
    ("unistd.h", UNISTD_H),
)

CommandRunnerFn = Callable[[Sequence[str], dict[str, str], pathlib.Path], None]


def discover_llvm_tool(
    tool_stem: str,
    env: Mapping[str, str],
    wasi_sdk_dir: pathlib.Path | None = None,
) -> pathlib.Path:
    """Locates an LLVM tool (`clang` or `llvm-ar`) capable of `wasm32`/`wasm64` compilation.

    Args:
        tool_stem: Executable stem (`"clang"` or `"llvm-ar"`).
        env: Environment dictionary checked for `MLIR_SYS_*_PREFIX`, `LLVM_SYS_*_PREFIX`, and `PATH`.
        wasi_sdk_dir: Optional `wasi-sdk` directory checked as a fallback.

    Returns:
        Resolved executable `Path` to `tool_stem`.

    Raises:
        RuntimeError: If no matching `tool_stem` binary is found.
    """
    exe_name = f"{tool_stem}.exe" if os.name == "nt" else tool_stem
    prefixes: list[pathlib.Path] = []
    for key in (
        "LLVM_SYS_201_PREFIX",
        "MLIR_SYS_200_PREFIX",
        "LLVM_SYS_231_PREFIX",
        "MLIR_SYS_230_PREFIX",
    ):
        raw = env.get(key, "").strip()
        if raw:
            prefixes.append(pathlib.Path(raw) / "bin")
    for fixed in (
        "/opt/homebrew/opt/llvm@20/bin",
        "/opt/homebrew/opt/llvm@23/bin",
        "/opt/homebrew/opt/llvm/bin",
        "/usr/local/opt/llvm@20/bin",
        "/usr/lib/llvm-20/bin",
        "/usr/lib/llvm-23/bin",
        "C:/llvm-mlir-20-x64/bin",
        "C:/llvm-mlir-23-x64/bin",
        "C:/Program Files/LLVM/bin",
    ):
        prefixes.append(pathlib.Path(fixed))
    if wasi_sdk_dir is not None:
        prefixes.append(wasi_sdk_dir / "bin")
    for bin_dir in prefixes:
        cand = bin_dir / exe_name
        if cand.is_file():
            return cand
    found = shutil.which(tool_stem, path=env.get("PATH"))
    if found:
        return pathlib.Path(found)
    raise RuntimeError(f"required LLVM tool `{tool_stem}` not found on host")


def _default_runner(cmd: Sequence[str], env: dict[str, str], cwd: pathlib.Path) -> None:
    """Executes `cmd` in `cwd` and raises `RuntimeError` on non-zero exit status.

    Args:
        cmd: Subprocess argument sequence.
        env: Subprocess environment dictionary.
        cwd: Working directory.

    Raises:
        RuntimeError: If `cmd` exits with a non-zero return code.
    """
    proc = subprocess.run(
        list(cmd), cwd=cwd, env=env, capture_output=True, text=True, check=False
    )
    if proc.returncode != 0:
        detail = (proc.stdout + proc.stderr).strip()
        raise RuntimeError(
            f"freestanding sysroot command failed (exit {proc.returncode}): {' '.join(cmd)}\n{detail}"
        )


def stage_freestanding_c_sysroot(
    target_dir: pathlib.Path,
    target_triple: str,
    env: Mapping[str, str],
    wasi_sdk_dir: pathlib.Path | None = None,
    dry_run: bool = False,
    runner: CommandRunnerFn | None = None,
) -> pathlib.Path:
    """Stages clean-room C headers, `crt1-command.o`, `crt1-reactor.o`, and `libc.a` into `target_dir/sysroot`.

    Args:
        target_dir: Staged target directory (`<wasm-sysroot>/lib/coblang/<target_triple>`).
        target_triple: Either `"wasm32-unknown-unknown"` or `"wasm64-unknown-unknown"`.
        env: Subprocess environment mapping.
        wasi_sdk_dir: Optional `wasi-sdk` path used only as a fallback tool location.
        dry_run: When `True`, prints planned commands without invoking `clang` / `llvm-ar`.
        runner: Optional injected command runner for unit testing.

    Returns:
        Path to `target_dir / "sysroot"`.

    Raises:
        ValueError: If `target_triple` is not a freestanding `wasm*-unknown-unknown` triple.
        RuntimeError: If `clang` or `llvm-ar` discovery or compilation fails.
    """
    if target_triple not in FREESTANDING_WASM_TARGETS:
        raise ValueError(f"unsupported freestanding WASM target: {target_triple}")

    sysroot_dir = target_dir / "sysroot"
    inc_dir = sysroot_dir / "include" / target_triple
    lib_dir = sysroot_dir / "lib" / target_triple
    if dry_run:
        print(
            f"[dry-run] stage freestanding C sysroot for {target_triple} -> {sysroot_dir}"
        )
        return sysroot_dir

    clang_bin = discover_llvm_tool("clang", env, wasi_sdk_dir)
    ar_bin = discover_llvm_tool("llvm-ar", env, wasi_sdk_dir)
    exec_fn = _default_runner if runner is None else runner
    sub_env = dict(env)

    inc_dir.mkdir(parents=True, exist_ok=True)
    lib_dir.mkdir(parents=True, exist_ok=True)
    for header_name, header_body in FREESTANDING_HEADERS:
        (inc_dir / header_name).write_text(header_body, encoding="utf-8")

    common_cflags = [
        str(clang_bin),
        f"--target={target_triple}",
        "-O2",
        "-std=gnu17",
        "-ffreestanding",
        "-fno-builtin",
        "-mbulk-memory",
        "-msign-ext",
        "-mmutable-globals",
        "-mnontrapping-fptoint",
        "-msimd128",
        "-mtail-call",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-isystem",
        str(inc_dir),
    ]

    with tempfile.TemporaryDirectory() as tmp_raw:
        tmp = pathlib.Path(tmp_raw)
        crt_cmd_c = tmp / "crt1-command.c"
        crt_rea_c = tmp / "crt1-reactor.c"
        libc_c = tmp / "freestanding_libc.c"
        libc_o = tmp / "freestanding_libc.o"
        crt_cmd_c.write_text(CRT1_COMMAND_C, encoding="utf-8")
        crt_rea_c.write_text(CRT1_REACTOR_C, encoding="utf-8")
        libc_c.write_text(FREESTANDING_LIBC_C, encoding="utf-8")

        exec_fn(
            [
                *common_cflags,
                "-c",
                str(crt_cmd_c),
                "-o",
                str(lib_dir / "crt1-command.o"),
            ],
            sub_env,
            tmp,
        )
        exec_fn(
            [
                *common_cflags,
                "-c",
                str(crt_rea_c),
                "-o",
                str(lib_dir / "crt1-reactor.o"),
            ],
            sub_env,
            tmp,
        )
        exec_fn([*common_cflags, "-c", str(libc_c), "-o", str(libc_o)], sub_env, tmp)
        libc_a = lib_dir / "libc.a"
        if libc_a.exists():
            libc_a.unlink()
        exec_fn([str(ar_bin), "crs", str(libc_a), str(libc_o)], sub_env, tmp)

    return sysroot_dir


class FreestandingCSysrootSelfTests(unittest.TestCase):
    """Branch-complete unit and live-Clang verification tests for `freestanding_c_sysroot.py`."""

    def test_stage_both_wasm32_and_wasm64_with_real_clang(self) -> None:
        """Compiles `crt1-*.o`, `libc.a`, and an 8-header C companion smoke TU on `wasm32` & `wasm64`."""
        repo_root = pathlib.Path(__file__).resolve().parent.parent
        libcob_inc = repo_root / "crates" / "coblang-rt-abi" / "include"
        env = dict(os.environ)
        with tempfile.TemporaryDirectory() as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            dry = stage_freestanding_c_sysroot(
                tmp / "dry", "wasm32-unknown-unknown", env, dry_run=True
            )
            self.assertEqual(dry, tmp / "dry" / "sysroot")
            with self.assertRaises(ValueError):
                stage_freestanding_c_sysroot(tmp, "wasm32-wasip1", env)

            clang_bin = discover_llvm_tool("clang", env)
            smoke_c = tmp / "smoke.c"
            smoke_c.write_text(
                "#include <dlfcn.h>\n"
                "#include <errno.h>\n"
                "#include <pthread.h>\n"
                "#include <signal.h>\n"
                "#include <stdio.h>\n"
                "#include <stdlib.h>\n"
                "#include <string.h>\n"
                "#include <unistd.h>\n"
                "#include <libcob.h>\n"
                "int companion_check(const char *msg) {\n"
                "    char buf[64];\n"
                '    snprintf(buf, sizeof(buf), "%s:%d", msg, errno);\n'
                "    return (int)strlen(buf);\n"
                "}\n",
                encoding="utf-8",
            )

            for triple in FREESTANDING_WASM_TARGETS:
                tdir = tmp / triple
                sysroot = stage_freestanding_c_sysroot(tdir, triple, env)
                self.assertTrue((sysroot / "lib" / triple / "crt1-command.o").is_file())
                self.assertTrue((sysroot / "lib" / triple / "crt1-reactor.o").is_file())
                self.assertTrue((sysroot / "lib" / triple / "libc.a").is_file())
                # Re-run once to exercise existing `libc.a` unlink branch.
                stage_freestanding_c_sysroot(tdir, triple, env)
                out_o = tmp / f"smoke_{triple}.o"
                _default_runner(
                    [
                        str(clang_bin),
                        f"--target={triple}",
                        "-O2",
                        "-ffreestanding",
                        "-Wall",
                        "-Wextra",
                        "-Werror",
                        "-I",
                        str(libcob_inc),
                        "-isystem",
                        str(sysroot / "include" / triple),
                        "-c",
                        str(smoke_c),
                        "-o",
                        str(out_o),
                    ],
                    env,
                    tmp,
                )
                self.assertEqual(out_o.read_bytes()[:4], b"\0asm")

    def test_tool_discovery_and_runner_error_branches(self) -> None:
        """Exercises `discover_llvm_tool` prefix/wasi-sdk/missing branches and `_default_runner` failure."""
        with tempfile.TemporaryDirectory() as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            fake_bin = tmp / "llvm" / "bin"
            fake_bin.mkdir(parents=True)
            exe = "clang.exe" if os.name == "nt" else "clang"
            fake_clang = fake_bin / exe
            fake_clang.write_bytes(b"stub")
            resolved = discover_llvm_tool(
                "clang", {"LLVM_SYS_201_PREFIX": str(tmp / "llvm"), "PATH": ""}
            )
            self.assertEqual(resolved, fake_clang)

            sdk_dir = tmp / "wasi-sdk"
            (sdk_dir / "bin").mkdir(parents=True)
            custom_exe = (
                "custom-llvm-tool.exe" if os.name == "nt" else "custom-llvm-tool"
            )
            sdk_tool = sdk_dir / "bin" / custom_exe
            sdk_tool.write_bytes(b"stub")
            self.assertEqual(
                discover_llvm_tool(
                    "custom-llvm-tool", {"PATH": ""}, wasi_sdk_dir=sdk_dir
                ),
                sdk_tool,
            )
            path_bin_dir = tmp / "custom_path_bin"
            path_bin_dir.mkdir(parents=True, exist_ok=True)
            exe_ext = ".exe" if os.name == "nt" else ""
            path_tool = path_bin_dir / f"coblang-mock-path-tool{exe_ext}"
            path_tool.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            path_tool.chmod(0o755)
            self.assertEqual(
                discover_llvm_tool(
                    "coblang-mock-path-tool", {"PATH": str(path_bin_dir)}
                ),
                path_tool,
            )
            with self.assertRaises(RuntimeError):
                discover_llvm_tool("definitely-nonexistent-coblang-tool", {"PATH": ""})
            with self.assertRaises(RuntimeError):
                _default_runner(
                    [sys.executable, "-c", "import sys; sys.exit(3)"],
                    dict(os.environ),
                    tmp,
                )
            import contextlib
            import io

            with (
                contextlib.redirect_stderr(io.StringIO()),
                self.assertRaises(SystemExit),
            ):
                main([])
            dry_root = tmp / "cli_dry_out"
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(
                    main(["--output-dir", str(dry_root), "--dry-run"]),
                    0,
                )


def run_self_tests() -> int:
    """Runs `FreestandingCSysrootSelfTests` and returns `0` on pass or `1` on failure.

    Returns:
        Process exit status code.
    """
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(
        FreestandingCSysrootSelfTests
    )
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint for `scripts/freestanding_c_sysroot.py`.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit status (`0` on success).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run unit and live-Clang verification self-tests.",
    )
    parser.add_argument(
        "--output-dir",
        type=pathlib.Path,
        default=None,
        help="Root `wasm-sysroot` directory containing `lib/coblang/<triple>`.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned operations without invoking `clang` / `llvm-ar`.",
    )
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    if args.self_test:
        return run_self_tests()
    if args.output_dir is None:
        parser.error("--output-dir is required unless --self-test is passed")
    out_root = args.output_dir.resolve()
    env = dict(os.environ)
    for triple in FREESTANDING_WASM_TARGETS:
        tdir = out_root / "lib" / "coblang" / triple
        tdir.mkdir(parents=True, exist_ok=True)
        staged = stage_freestanding_c_sysroot(
            tdir, triple, env, dry_run=bool(args.dry_run)
        )
        print(f"staged freestanding C sysroot: {staged}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
