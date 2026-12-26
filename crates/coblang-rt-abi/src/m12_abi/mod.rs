//! Audited clean-room C-ABI entrypoints for Milestone M12 (~120 ISO/`GnuCOBOL`/`gcobol`
//! intrinsic functions, `ALL` table-slice series evaluation, `MODULE-*` reflection stack,
//! `FUNCTION-ID` UDF registry/invocation, and function result reference modification).

/// Submodule `dispatch_math_dt_str` of `m12_abi`.
mod dispatch_math_dt_str;
/// Submodule `frame_stack` of `m12_abi`.
mod frame_stack;
/// Submodule `locale_and_charset` of `m12_abi`.
mod locale_and_charset;

use coblang_decimal::FixedDecimal;
use coblang_intrinsics::datetime::ClockSnapshot;
use coblang_intrinsics::meta_unicode::Uuid4Generator;
use coblang_intrinsics::stats::RandomGenerator;
use coblang_pic::DecimalPointKind;
use coblang_rt_core::exceptions::ExceptionCode;
use std::collections::BTreeMap;

pub use self::frame_stack::{
    coblang_rt_m12_apply_refmod, coblang_rt_m12_begin, coblang_rt_m12_enter_module,
    coblang_rt_m12_eval_bytes, coblang_rt_m12_eval_to_dec, coblang_rt_m12_invoke_udf,
    coblang_rt_m12_leave_module, coblang_rt_m12_pop_dec_arg, coblang_rt_m12_push_alg_probe,
    coblang_rt_m12_push_bytes_arg, coblang_rt_m12_push_keyword_arg,
    coblang_rt_m12_push_omitted_arg, coblang_rt_m12_register_udf, coblang_rt_m12_series_begin,
    coblang_rt_m12_series_end, coblang_rt_m12_set_context, current_module_caller_id,
    current_module_source_and_id, decode_pointer_slot_bytes, reset_m12_state,
};
pub use self::locale_and_charset::{
    coblang_rt_m12_format_display_dec, resolve_module_path_from_arg0_with_cwd,
    resolve_module_path_from_runtime_arg0,
};

/// C-ABI function pointer signature of a compiled `FUNCTION-ID` User-Defined Function.
pub type CobUdfEntryFn = unsafe extern "C" fn(
    argc: i32,
    argv_ptrs: *const *mut u8,
    argv_lens: *const usize,
    ret_ptr: *mut u8,
    ret_len: usize,
) -> i32;

/// Maximum pinned byte-slice ring slots retained across concurrent expression operands.
const ARENA_RING_SLOTS: usize = 256;

/// Maximum scan ceiling (`1 MiB`) when measuring NUL-terminated `CONTENT-OF` / `CONTENT-LENGTH` C strings.
const MAX_CSTR_SCAN_LEN: usize = 1 << 20;

/// Byte category tag passed to [`coblang_rt_m12_push_bytes_arg`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BytesArgTag {
    /// Alphanumeric / SBCS bytes (`0`).
    Alphanumeric,
    /// `USAGE NATIONAL` UTF-16BE bytes (`1`).
    NationalUtf16,
    /// `USAGE UTF-8` bytes (`2`).
    Utf8,
    /// `PIC U(n)` fixed-character UTF-8 storage (`cat_code == -(n as i32)`).
    Utf8FixedChars(u32),
    /// 8-byte `USAGE POINTER` storage slot (`3`).
    PointerSlot,
}

/// Staged argument item inside an [`M12EvalFrame`].
#[derive(Debug, Clone)]
enum StagedM12Arg {
    /// Scalar `FixedDecimal` argument.
    Decimal(FixedDecimal),
    /// Expanded `ALL` numeric table slice (`Vec<FixedDecimal>`).
    NumericSlice(Vec<FixedDecimal>),
    /// Scalar byte-string argument + encoding tag.
    Bytes(Vec<u8>, BytesArgTag),
    /// Expanded `ALL` alphanumeric/national table slice (`Vec<Vec<u8>>`).
    BytesSlice(Vec<Vec<u8>>),
    /// Raw C pointer address (`0` when `NULL`).
    RawPointer(usize),
    /// Canonical uppercase modifier keyword (`LEADING`, `TRAILING`, `SYSTEM-OFFSET`, etc.).
    Keyword(String),
    /// Explicit or trailing `OMITTED` argument.
    Omitted,
    /// Compile-time algebraic type probe (`digits`, `scale`, `signed`).
    AlgProbe {
        /// Digit count (`0` encodes IEEE binary float width in `scale`: `1`=f32, `2`=f64, `3`=f128).
        digits: i32,
        /// Decimal scale or float width selector.
        scale: i32,
        /// Non-zero when signed.
        signed: bool,
    },
}

/// In-progress `ALL` table-slice collector on an [`M12EvalFrame`].
#[derive(Debug, Clone)]
enum ActiveSeriesCollector {
    /// Collecting `FixedDecimal` elements.
    Numeric(Vec<FixedDecimal>),
    /// Collecting byte-slice elements.
    Bytes(Vec<Vec<u8>>),
}

/// Active `NATIONAL` character-set encoding on an [`M12EvalFrame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NationalCharsetMode {
    /// Standard UTF-16 `NATIONAL` encoding.
    Utf16,
    /// `SPECIAL-NAMES. LOCALE` IBM-1140 EBCDIC `NATIONAL` mode.
    Ibm1140Ebcdic,
}

/// Single re-entrant intrinsic evaluation frame on [`M12ThreadState::frames`].
#[derive(Debug)]
struct M12EvalFrame {
    /// Positive `IntrinsicId::to_abi_code()`, or negative extension code (`-1..-5`).
    abi_code: i32,
    /// Active `DECIMAL-POINT` mode (`Period` vs `Comma`).
    dec_point: DecimalPointKind,
    /// Active currency sign string (default `"$"`).
    currency_sign: String,
    /// Optional 256-entry custom collation rank table (`ranks[byte] = rank`).
    collating_ranks: Option<[u8; 256]>,
    /// Formatted ISO exception location `"<unit>; <proc>; <line>"`.
    location: String,
    /// Staged arguments in positional order.
    args: Vec<StagedM12Arg>,
    /// Recycled byte-argument buffers avoiding per-call heap allocations.
    spare_bufs: Vec<Vec<u8>>,
    /// Open `ALL` table-slice collector, if currently inside `series_begin..series_end`.
    open_series: Option<ActiveSeriesCollector>,
    /// Whether ISO/IEC 1989:2023 / `gcobol` dialect mode is active for this call.
    iso2023_mode: bool,
    /// Active `NATIONAL` character-set mode (`Utf16` vs `Ibm1140Ebcdic`).
    nat_charset: NationalCharsetMode,
    /// Whether `DISPLAY` requested UTF-16LE output byte order for a `NATIONAL` intrinsic result.
    display_nat_le: bool,
}

/// Active `(module_id, root_module_id, source_file)` entry on the run-unit call stack for `MODULE-*` intrinsics.
#[derive(Debug, Clone)]
struct ActiveModuleEntry {
    /// Original `PROGRAM-ID` / `FUNCTION-ID` spelling of this nested/root unit.
    module_id: String,
    /// Outermost compilation-unit `PROGRAM-ID` enclosing `module_id` (`CURRENT` vs `NESTED`).
    root_module_id: String,
    /// Basename of compilation source file.
    source_file: String,
}

/// Monotonic epoch incremented on `reset_m12_state` so foreign threads lazily clear stale `M12ThreadState`.
static M12_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Thread-local Milestone M12 evaluation frames, `MODULE-*` call stack, and pinned byte-slice arena ring.
struct M12ThreadState {
    /// Observed [`M12_EPOCH`] generation.
    epoch: u64,
    /// Nested intrinsic evaluation frames.
    frames: Vec<M12EvalFrame>,
    /// Pooled frame allocations recycled across sequential intrinsic evaluations.
    spare_frames: Vec<M12EvalFrame>,
    /// Active per-thread call stack of `(module_id, root_module_id, source_file)` frames.
    module_stack: Vec<ActiveModuleEntry>,
    /// Pinned byte-slice ring keeping returned `*const u8` pointers valid across multi-operand statements.
    arena_ring: Vec<Vec<u8>>,
    /// Next overwrite cursor in `arena_ring` (`0..ARENA_RING_SLOTS`).
    arena_cursor: usize,
}

thread_local! {
    /// Thread-local M12 intrinsic evaluation stack and result arena.
    static M12_TLS: std::cell::RefCell<Option<M12ThreadState>> =
        const { std::cell::RefCell::new(None) };
}

/// Process-wide Milestone M12 PRNG/UUID4 state and UDF registry.
struct M12ProcessState {
    /// Deterministic `FUNCTION RANDOM` state.
    rng: RandomGenerator,
    /// `FUNCTION UUID4` entropy state.
    uuid_gen: Uuid4Generator,
    /// Mapping from nested `PROGRAM-ID` to outermost enclosing compilation-unit `PROGRAM-ID`.
    nested_root_map: BTreeMap<String, String>,
    /// Static/in-process UDF symbol table mapping uppercase external name to `CobUdfEntryFn`.
    udf_registry: BTreeMap<String, CobUdfEntryFn>,
    /// Fixed run-unit compile timestamp snapshot backing `WHEN-COMPILED` and `MODULE-DATE`/`TIME`.
    compile_clock: ClockSnapshot,
}

/// Result alias for M12 byte-returning intrinsic helpers.
type M12BytesEvalResult<T> = Result<T, (ExceptionCode, Vec<u8>)>;
