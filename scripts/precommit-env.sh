#!/usr/bin/env bash
# Shared environment auto-detection for coblang pre-commit hooks (PATH, RUSTUP_HOME, LLVM/MLIR 20 & 23).
set -euo pipefail

if [[ -d "$HOME/.cargo/bin" && ":$PATH:" != *":$HOME/.cargo/bin:"* ]]; then
    export PATH="$HOME/.cargo/bin:$PATH"
fi

if [[ -z "${RUSTUP_HOME:-}" && -e "$HOME/.rustup" ]]; then
    _coblang_rustup_home="$(python3 -c 'import os; print(os.path.realpath(os.path.expanduser("~/.rustup")))')"
    export RUSTUP_HOME="$_coblang_rustup_home"
    unset _coblang_rustup_home
fi

WANT_VER="${COBLANG_LLVM_VERSION:-}"
if [[ "$WANT_VER" == "23" || "$WANT_VER" == "llvm-23" || "$WANT_VER" == "mlir-23" || -n "${MLIR_SYS_230_PREFIX:-}" || -n "${LLVM_SYS_231_PREFIX:-}" ]]; then
    if [[ -z "${MLIR_SYS_230_PREFIX:-}" ]]; then
        for cand23 in "/opt/homebrew/opt/llvm@23" "/opt/homebrew/opt/llvm" "/usr/local/opt/llvm@23" "/usr/local/opt/llvm" "/usr/lib/llvm-23"; do
            if [[ -x "$cand23/bin/llvm-config" && "$("$cand23/bin/llvm-config" --version 2>/dev/null || true)" == 23.* ]]; then
                export MLIR_SYS_230_PREFIX="$cand23"
                break
            fi
        done
    fi
    if [[ -z "${LLVM_SYS_231_PREFIX:-}" && -n "${MLIR_SYS_230_PREFIX:-}" ]]; then
        export LLVM_SYS_231_PREFIX="$MLIR_SYS_230_PREFIX"
    fi
    if [[ -z "${TABLEGEN_230_PREFIX:-}" && -n "${MLIR_SYS_230_PREFIX:-}" ]]; then
        export TABLEGEN_230_PREFIX="$MLIR_SYS_230_PREFIX"
    fi
else
    if [[ -z "${MLIR_SYS_200_PREFIX:-}" ]]; then
        for cand20 in "/opt/homebrew/opt/llvm@20" "/usr/local/opt/llvm@20" "/usr/lib/llvm-20"; do
            if [[ -d "$cand20" ]]; then
                export MLIR_SYS_200_PREFIX="$cand20"
                break
            fi
        done
    fi
    if [[ -z "${LLVM_SYS_201_PREFIX:-}" && -n "${MLIR_SYS_200_PREFIX:-}" ]]; then
        export LLVM_SYS_201_PREFIX="$MLIR_SYS_200_PREFIX"
    fi
    if [[ -z "${TABLEGEN_200_PREFIX:-}" && -n "${MLIR_SYS_200_PREFIX:-}" ]]; then
        export TABLEGEN_200_PREFIX="$MLIR_SYS_200_PREFIX"
    fi
    if [[ -z "${MLIR_SYS_200_PREFIX:-}" && -z "$WANT_VER" ]]; then
        for cand23 in "/opt/homebrew/opt/llvm@23" "/opt/homebrew/opt/llvm" "/usr/local/opt/llvm@23" "/usr/local/opt/llvm" "/usr/lib/llvm-23"; do
            if [[ -x "$cand23/bin/llvm-config" && "$("$cand23/bin/llvm-config" --version 2>/dev/null || true)" == 23.* ]]; then
                export MLIR_SYS_230_PREFIX="$cand23"
                export LLVM_SYS_231_PREFIX="$cand23"
                export TABLEGEN_230_PREFIX="$cand23"
                break
            fi
        done
    fi
fi

for brew_lib in "/opt/homebrew/lib" "/usr/local/lib"; do
    if [[ -d "$brew_lib" && ":${LIBRARY_PATH:-}:" != *":$brew_lib:"* ]]; then
        export LIBRARY_PATH="$brew_lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
    fi
done

_coblang_tmp_probe="${TMPDIR:-/tmp}"
if [[ -d "/Volumes/SharedCargoTarget" && -w "/Volumes/SharedCargoTarget" ]]; then
    _coblang_tmp_avail_kb="$(df -Pk "$_coblang_tmp_probe" 2>/dev/null | awk 'NR==2 {print $4}')"
    if [[ -n "$_coblang_tmp_avail_kb" && "$_coblang_tmp_avail_kb" -lt 15728640 ]]; then
        export TMPDIR="/Volumes/SharedCargoTarget/coblang-precommit-tmp"
        mkdir -p "$TMPDIR"
    fi
    unset _coblang_tmp_avail_kb
fi
unset _coblang_tmp_probe
