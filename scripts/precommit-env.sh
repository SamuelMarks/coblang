#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# @file scripts/precommit-env.sh
# @module Shared environment auto-detection for coblang pre-commit hooks (PATH, RUSTUP_HOME, LLVM/MLIR 20 & 23, caches).
# @exit Returns 0 after exporting resolved toolchain, target, and cache environment variables.

# @fn coblang_prepend_cargo_bin
# @brief Prepends <home_dir>/.cargo/bin to PATH when the directory exists and is not yet present.
# @arg $1 home_dir - User home directory path to probe for .cargo/bin.
# @return 0 always.
coblang_prepend_cargo_bin() {
    local cargo_bin="${1}/.cargo/bin"
    if [[ -d "${cargo_bin}" && ":${PATH:-}:" != *":${cargo_bin}:"* ]]; then
        export PATH="${cargo_bin}${PATH:+:${PATH}}"
    fi
}

# @fn coblang_configure_rustup_home
# @brief Resolves and exports RUSTUP_HOME from <home_dir>/.rustup without spawning Python.
# @arg $1 home_dir - User home directory path to probe for .rustup.
# @return 0 always.
coblang_configure_rustup_home() {
    local rustup_dir="${1}/.rustup"
    if [[ -z "${RUSTUP_HOME:-}" && -d "${rustup_dir}" ]]; then
        RUSTUP_HOME="$(cd "${rustup_dir}" && pwd -P)"
        export RUSTUP_HOME
    fi
}

# @fn coblang_matches_llvm23_prefix
# @brief Checks whether a candidate prefix directory contains an executable LLVM 23 llvm-config.
# @arg $1 cand_dir - Candidate LLVM 23 installation prefix.
# @return 0 when cand_dir/bin/llvm-config reports version 23.*, 1 otherwise.
coblang_matches_llvm23_prefix() {
    local cfg_bin="${1}/bin/llvm-config"
    local ver_out=""
    if [[ -x "${cfg_bin}" ]]; then
        ver_out="$("${cfg_bin}" --version 2>/dev/null || true)"
        if [[ "${ver_out}" == 23.* ]]; then
            return 0
        fi
    fi
    return 1
}

# @fn coblang_configure_llvm_prefixes
# @brief Populates MLIR_SYS_*_PREFIX, LLVM_SYS_*_PREFIX, and TABLEGEN_*_PREFIX for LLVM 20 or 23.
# @arg $1 want_ver - Requested COBLANG_LLVM_VERSION selector (empty, 20, or 23).
# @arg $2 cand20_csv - Colon-separated candidate LLVM 20 installation prefixes.
# @arg $3 cand23_csv - Colon-separated candidate LLVM 23 installation prefixes.
# @return 0 always.
coblang_configure_llvm_prefixes() {
    local want_ver="${1}"
    local cand20_csv="${2}"
    local cand23_csv="${3}"
    local cand=""
    local old_ifs="${IFS}"

    if [[ "${want_ver}" == "23" || "${want_ver}" == "llvm-23" || "${want_ver}" == "mlir-23" || -n "${MLIR_SYS_230_PREFIX:-}" || -n "${LLVM_SYS_231_PREFIX:-}" ]]; then
        if [[ -z "${MLIR_SYS_230_PREFIX:-}" ]]; then
            IFS=':'
            for cand in ${cand23_csv}; do
                IFS="${old_ifs}"
                if coblang_matches_llvm23_prefix "${cand}"; then
                    export MLIR_SYS_230_PREFIX="${cand}"
                    break
                fi
            done
            IFS="${old_ifs}"
        fi
        if [[ -n "${MLIR_SYS_230_PREFIX:-}" ]]; then
            export LLVM_SYS_231_PREFIX="${LLVM_SYS_231_PREFIX:-${MLIR_SYS_230_PREFIX}}"
            export TABLEGEN_230_PREFIX="${TABLEGEN_230_PREFIX:-${MLIR_SYS_230_PREFIX}}"
        fi
        return 0
    fi

    if [[ -z "${MLIR_SYS_200_PREFIX:-}" ]]; then
        IFS=':'
        for cand in ${cand20_csv}; do
            IFS="${old_ifs}"
            if [[ -d "${cand}" ]]; then
                export MLIR_SYS_200_PREFIX="${cand}"
                break
            fi
        done
        IFS="${old_ifs}"
    fi
    if [[ -n "${MLIR_SYS_200_PREFIX:-}" ]]; then
        export LLVM_SYS_201_PREFIX="${LLVM_SYS_201_PREFIX:-${MLIR_SYS_200_PREFIX}}"
        export TABLEGEN_200_PREFIX="${TABLEGEN_200_PREFIX:-${MLIR_SYS_200_PREFIX}}"
    elif [[ -z "${want_ver}" ]]; then
        IFS=':'
        for cand in ${cand23_csv}; do
            IFS="${old_ifs}"
            if coblang_matches_llvm23_prefix "${cand}"; then
                export MLIR_SYS_230_PREFIX="${cand}"
                export LLVM_SYS_231_PREFIX="${cand}"
                export TABLEGEN_230_PREFIX="${cand}"
                break
            fi
        done
        IFS="${old_ifs}"
    fi
}

# @fn coblang_configure_brew_libs
# @brief Appends existing Homebrew/Unix library directories to LIBRARY_PATH when absent.
# @arg $1 brew_csv - Colon-separated candidate library directories.
# @return 0 always.
coblang_configure_brew_libs() {
    local brew_csv="${1}"
    local brew_lib=""
    local old_ifs="${IFS}"
    IFS=':'
    for brew_lib in ${brew_csv}; do
        IFS="${old_ifs}"
        if [[ -d "${brew_lib}" && ":${LIBRARY_PATH:-}:" != *":${brew_lib}:"* ]]; then
            export LIBRARY_PATH="${brew_lib}${LIBRARY_PATH:+:${LIBRARY_PATH}}"
        fi
    done
    IFS="${old_ifs}"
}

# @fn coblang_configure_cache_and_tmpdir
# @brief Configures COBLANG_PRECOMMIT_CACHE_DIR, CARGO_LLVM_COV_TARGET_DIR, and low-disk TMPDIR fallback.
# @arg $1 repo_root - Repository root directory path.
# @arg $2 shared_vol - Optional high-capacity volume path (e.g. /Volumes/SharedCargoTarget).
# @return 0 always.
coblang_configure_cache_and_tmpdir() {
    local repo_root="${1}"
    local shared_vol="${2}"
    local base_tgt="${CARGO_TARGET_DIR:-}"
    local tmp_probe="${TMPDIR:-/tmp}"
    local avail_kb=""

    if [[ -z "${base_tgt}" ]]; then
        local repo_df=""
        local repo_avail_kb=""
        repo_df="$(df -Pk "${repo_root}" 2>/dev/null || true)"
        repo_avail_kb="$(awk 'NR==2 {print $4}' <<< "${repo_df}")"
        if [[ -n "${repo_avail_kb}" && "${repo_avail_kb}" -ge 15728640 ]]; then
            base_tgt="${repo_root}/target"
            export CARGO_TARGET_DIR="${base_tgt}"
        elif [[ -d "${repo_root}/../shared-cargo-target/global-target" ]]; then
            base_tgt="$(cd "${repo_root}/../shared-cargo-target/global-target" && pwd)"
        else
            base_tgt="${repo_root}/target"
        fi
    fi
    export CARGO_LLVM_COV_TARGET_DIR="${CARGO_LLVM_COV_TARGET_DIR:-${base_tgt}/llvm-cov-coblang}"
    export COBLANG_PRECOMMIT_CACHE_DIR="${COBLANG_PRECOMMIT_CACHE_DIR:-${CARGO_LLVM_COV_TARGET_DIR}}"

    if [[ -d "${shared_vol}" && -w "${shared_vol}" ]]; then
        local df_out=""
        df_out="$(df -Pk "${tmp_probe}" 2>/dev/null || true)"
        avail_kb="$(awk 'NR==2 {print $4}' <<< "${df_out}")"
        if [[ -n "${avail_kb}" && "${avail_kb}" -lt 2097152 ]]; then
            export TMPDIR="${shared_vol}/coblang-precommit-tmp"
            mkdir -p "${TMPDIR}"
        fi
    fi
}

# @fn coblang_env_session_cache_path
# @brief Computes the session cache file path keyed by uname and input toolchain selector variables.
# @arg $1 cache_dir - Directory storing session env cache files.
# @return 0 after printing the resolved cache file path to stdout.
coblang_env_session_cache_path() {
    local cache_dir="${1}"
    local os_sys=""
    local os_arch=""
    local raw_key=""
    local cksum_out=""
    local cksum_hash=""
    os_sys="$(uname -s)"
    os_arch="$(uname -m)"
    raw_key="v3|${os_sys}-${os_arch}|h=${HOME:-}|p=${PATH:-}|ru=${RUSTUP_TOOLCHAIN:-}|v=${COBLANG_LLVM_VERSION:-}|t=${CARGO_TARGET_DIR:-}|c=${CARGO_LLVM_COV_TARGET_DIR:-}|m20=${MLIR_SYS_200_PREFIX:-}|m23=${MLIR_SYS_230_PREFIX:-}|sv=${COBLANG_SHARED_CARGO_VOL:-}"
    cksum_out="$(cksum <<< "${raw_key}")"
    cksum_hash="${cksum_out%% *}"
    printf '%s/precommit-env-%s.sh\n' "${cache_dir}" "${cksum_hash}"
}

# @fn coblang_write_env_session_cache
# @brief Atomically persists resolved toolchain and target environment exports into <cache_file>.
# @arg $1 cache_file - Destination session cache file path.
# @return 0 always.
coblang_write_env_session_cache() {
    local cache_file="${1}"
    local cache_parent=""
    local tmp_file="${cache_file}.$$.tmp"
    local var_name=""
    cache_parent="$(dirname "${cache_file}")"
    mkdir -p "${cache_parent}"
    : > "${tmp_file}"
    for var_name in PATH RUSTUP_HOME MLIR_SYS_200_PREFIX LLVM_SYS_201_PREFIX TABLEGEN_200_PREFIX MLIR_SYS_230_PREFIX LLVM_SYS_231_PREFIX TABLEGEN_230_PREFIX LIBRARY_PATH CARGO_TARGET_DIR CARGO_LLVM_COV_TARGET_DIR COBLANG_PRECOMMIT_CACHE_DIR TMPDIR; do
        if [[ -n "${!var_name:-}" ]]; then
            printf 'export %s=%q\n' "${var_name}" "${!var_name}" >> "${tmp_file}"
        fi
    done
    mv -f "${tmp_file}" "${cache_file}"
}

# @fn coblang_init_precommit_env
# @brief Runs the complete coblang pre-commit environment initialization sequence with session caching.
# @arg $1 script_path - Path to scripts/precommit-env.sh used to derive repo_root.
# @return 0 always.
coblang_init_precommit_env() {
    local script_dir=""
    local repo_root=""
    local session_cache_dir="${COBLANG_ENV_SESSION_CACHE_DIR:-${TMPDIR:-/tmp}/coblang-precommit-env-cache}"
    local session_cache_file=""
    local default_c20="/opt/homebrew/opt/llvm@20:/usr/local/opt/llvm@20:/usr/lib/llvm-20"
    local default_c23="/opt/homebrew/opt/llvm@23:/opt/homebrew/opt/llvm:/usr/local/opt/llvm@23:/usr/local/opt/llvm:/usr/lib/llvm-23"

    session_cache_file="$(coblang_env_session_cache_path "${session_cache_dir}")"
    if [[ "${COBLANG_NO_ENV_CACHE:-0}" != "1" && -r "${session_cache_file}" ]]; then
        # shellcheck source=/dev/null
        source "${session_cache_file}"
        return 0
    fi

    script_dir="$(cd "$(dirname "${1}")" && pwd)"
    repo_root="$(cd "${script_dir}/.." && pwd)"

    coblang_prepend_cargo_bin "${HOME}"
    coblang_configure_rustup_home "${HOME}"
    coblang_configure_llvm_prefixes "${COBLANG_LLVM_VERSION:-}" "${default_c20}" "${default_c23}"
    coblang_configure_brew_libs "/opt/homebrew/lib:/usr/local/lib"
    coblang_configure_cache_and_tmpdir "${repo_root}" "${COBLANG_SHARED_CARGO_VOL:-/Volumes/SharedCargoTarget}"

    if [[ "${COBLANG_NO_ENV_CACHE:-0}" != "1" ]]; then
        coblang_write_env_session_cache "${session_cache_file}"
    fi
}

if [[ "${COBLANG_SH_SOURCE_ONLY:-0}" != "1" ]]; then
    coblang_init_precommit_env "${COBLANG_PRECOMMIT_ENV_PATH:-${BASH_SOURCE[0]}}"
fi
