//! Audited clean-room C-ABI entrypoints for Part 5 `MOVE`, `INITIALIZE`, `FixedDecimal` arithmetic,
//! relational comparisons, `IS NUMERIC`/`ALPHABETIC` class checks, and `DISPLAY`/`HEX-OF` staging.

/// Submodule `decimal_cmp_and_bounds_abi` of `field_abi`.
mod decimal_cmp_and_bounds_abi;

/// Submodule `move_and_display_abi` of `field_abi`.
mod move_and_display_abi;

use std::sync::{Mutex, OnceLock};

pub use self::decimal_cmp_and_bounds_abi::{
    check_odo_slice, check_refmod_slice, check_sub_slice, coblang_rt_check_numeric,
    coblang_rt_check_odo, coblang_rt_check_refmod, coblang_rt_check_sub, coblang_rt_class_check,
    coblang_rt_class_custom, coblang_rt_cmp_alpha, coblang_rt_cmp_alpha_ex, coblang_rt_dec_cmp,
    coblang_rt_edit_i128_fast, coblang_rt_get_switch, coblang_rt_init_begin, coblang_rt_init_exec,
    coblang_rt_init_push_rep, coblang_rt_set_switch, coblang_rt_sort_table, dec_div_rem_slice,
    dec_push_ascii_slice, dec_store_slice, finalize_bound_disposition,
};

pub use self::move_and_display_abi::{
    AbiReadSlice, AbiWriteSlice, coblang_rt_dec_begin, coblang_rt_dec_binop,
    coblang_rt_dec_div_rem, coblang_rt_dec_neg, coblang_rt_dec_push_ascii,
    coblang_rt_dec_push_field, coblang_rt_dec_store, coblang_rt_disp_begin, coblang_rt_disp_flush,
    coblang_rt_disp_push_field, coblang_rt_disp_push_hex, coblang_rt_disp_push_raw,
    coblang_rt_move_desc, flush_staged_display_to, map_size_error_to_exception_code,
    read_raw_slice, reset_display_upon_streams, write_raw_slice,
};

/// Flushes the run-unit `DISPLAY` staging buffer into injectable `stdout`/`stderr` writers.
///
/// Per-run-unit state for `DISPLAY ... UPON PRINTER` and `DISPLAY ... UPON SYSPUNCH` streams.
#[derive(Default)]
struct DisplayUponStreams {
    /// Active `COB_DISPLAY_PRINT_PIPE` child process `(command, child)` awaiting `stdin` writes.
    #[cfg(not(target_family = "wasm"))]
    print_pipe: Option<(String, std::process::Child)>,
    /// Path of `COB_DISPLAY_PUNCH_FILE` already truncated during the active run unit.
    opened_punch_path: Option<String>,
    /// Whether the invalid `COB_DISPLAY_PUNCH_FILE` warning has already been emitted in this run unit.
    warned_invalid_punch: bool,
}

/// Process-wide mutex guarding [`DisplayUponStreams`].
static DISPLAY_UPON_STREAMS: OnceLock<Mutex<DisplayUponStreams>> = OnceLock::new();

/// Forwards bound-check diagnostics to `io::stderr()` while mirroring normalized `libcob:` lines into
/// `cob_call_with_exception_check` error state on platforms without `dup2` pipe tees (e.g. WASI).
struct StderrExceptionDiagTee {
    /// Accumulated diagnostic bytes written during the bound check.
    captured: Vec<u8>,
}
