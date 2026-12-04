#!/bin/sh
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# POSIX /bin/sh benchmark runner comparing release-optimized `coblang` (-O2 / -O3)
# against the two GNU COBOL compilers (`cobc` GnuCOBOL and `gcobol` GCC COBOL) and
# surgically updating ONLY the marker-delimited table in `BENCHMARKS.md`.
#
# Usage:
#   ./benchmarks/run_benchmarks.sh [--warmup <N>] [--runs <N>] [--filter <substr>]

set -eu

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH='' cd -- "${SCRIPT_DIR}/.." && pwd)
cd -- "${REPO_ROOT}"

if [ -d "${HOME}/.cargo/bin" ]; then
    PATH="${HOME}/.cargo/bin:${PATH}"
    export PATH
fi

# Auto-detect LLVM/MLIR 20 or 23 installation prefix when not explicitly exported.
if [ -z "${MLIR_SYS_200_PREFIX:-}" ] && [ -z "${MLIR_SYS_230_PREFIX:-}" ]; then
    for cand20 in "/opt/homebrew/opt/llvm@20" "/usr/local/opt/llvm@20" "/usr/lib/llvm-20"; do
        if [ -d "${cand20}" ]; then
            MLIR_SYS_200_PREFIX="${cand20}"
            LLVM_SYS_201_PREFIX="${cand20}"
            TABLEGEN_200_PREFIX="${cand20}"
            export MLIR_SYS_200_PREFIX LLVM_SYS_201_PREFIX TABLEGEN_200_PREFIX
            break
        fi
    done
fi
if [ -z "${MLIR_SYS_200_PREFIX:-}" ] && [ -z "${MLIR_SYS_230_PREFIX:-}" ]; then
    for cand23 in "/opt/homebrew/opt/llvm@23" "/opt/homebrew/opt/llvm" "/usr/local/opt/llvm@23" "/usr/local/opt/llvm" "/usr/lib/llvm-23"; do
        if [ -x "${cand23}/bin/llvm-config" ] && "${cand23}/bin/llvm-config" --version 2>/dev/null | grep -q '^23\.'; then
            MLIR_SYS_230_PREFIX="${cand23}"
            LLVM_SYS_231_PREFIX="${cand23}"
            TABLEGEN_230_PREFIX="${cand23}"
            export MLIR_SYS_230_PREFIX LLVM_SYS_231_PREFIX TABLEGEN_230_PREFIX
            break
        fi
    done
fi

for brew_lib in "/opt/homebrew/lib" "/usr/local/lib"; do
    if [ -d "${brew_lib}" ]; then
        case ":${LIBRARY_PATH:-}:" in
            *":${brew_lib}:"*) ;;
            *) LIBRARY_PATH="${brew_lib}${LIBRARY_PATH:+:${LIBRARY_PATH}}"; export LIBRARY_PATH ;;
        esac
    fi
done

if ! command -v cobc >/dev/null 2>&1 && ! command -v gcobol >/dev/null 2>&1; then
    printf '%s\n' "error: at least one GNU COBOL compiler ('cobc' GnuCOBOL or 'gcobol' GCC COBOL) is required on PATH." >&2
    exit 1
fi

if ! command -v hyperfine >/dev/null 2>&1; then
    printf '%s\n' "error: 'hyperfine' is required on PATH (e.g. 'cargo install hyperfine' or 'brew install hyperfine')." >&2
    exit 1
fi

printf '%s\n' "==> Building release-optimized coblang, libcoblang_rt, and coblang-bench..."
cargo build --release --locked -p coblang-scaffold-driver -p coblang-rt-abi -p coblang-bench-runner

TARGET_DIR=$(cargo metadata --no-deps --format-version 1 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
RELEASE_DIR="${TARGET_DIR}/release"
COBLANG_RT_LIB_DIR="${RELEASE_DIR}"
export COBLANG_RT_LIB_DIR

mkdir -p "${TARGET_DIR}/benchmarks-work"
: > "${TARGET_DIR}/benchmarks-work/.metadata_never_index"

printf '%s\n' "==> Running benchmark suite and updating table in BENCHMARKS.md..."
exec "${RELEASE_DIR}/coblang-bench" \
    --suite-dir "${REPO_ROOT}/benchmarks/suite" \
    --markdown-out "${REPO_ROOT}/BENCHMARKS.md" \
    --work-dir "${TARGET_DIR}/benchmarks-work" \
    --coblang-bin "${RELEASE_DIR}/coblang" \
    --rt-lib-dir "${RELEASE_DIR}" \
    "$@"
