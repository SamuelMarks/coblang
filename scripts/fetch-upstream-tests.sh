#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# POSIX wrapper delegating to the cross-platform `scripts/fetch_upstream_tests.py` verifier.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
exec python3 "$ROOT_DIR/scripts/fetch_upstream_tests.py" "$@"
