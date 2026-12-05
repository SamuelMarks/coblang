#!/bin/sh
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# POSIX /bin/sh wrapper delegating to the cross-platform `benchmarks/run_benchmarks.py` launcher.

set -eu

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
exec python3 "${SCRIPT_DIR}/run_benchmarks.py" "$@"
