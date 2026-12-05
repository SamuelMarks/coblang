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

static const struct { const char *file; int32_t line; } __coblang_ca_tbl[] = {
