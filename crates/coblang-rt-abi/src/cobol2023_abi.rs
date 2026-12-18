//! C-ABI runtime for ISO-2023 `ASYNC` tasks and MCS queues.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_char;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use coblang_pic::{MoveSource, decode_numeric_field, execute_move, store_decimal_to_field};
use coblang_rt_core::desc_codec::decode_field_spec;
use coblang_rt_core::exceptions::ExceptionCode;

use crate::field_abi::{read_raw_slice, write_raw_slice};
use crate::m13_abi::note_runtime_exception;
use crate::xml_json_oo_abi::set_mcs_status_bytes;

/// Compiled C-ABI task callback signature (`() -> i32`) spawned by [`coblang_rt_async_spawn_fn`].
pub type AsyncTaskEntryFn = unsafe extern "C" fn() -> i32;

/// Outcome recorded when an asynchronous task completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AsyncTaskOutcome {
    /// Task exit/return status (`0` on normal completion).
    return_code: i32,
    /// `true` if the task panicked or failed abnormally.
    failed: bool,
}

/// Live state of an allocated `ASYNC-HANDLE` slot in [`AsyncRegistry`].
enum AsyncSlotState {
    /// Active native or `wasm32-wasip1-threads` OS worker thread.
    #[cfg(not(all(target_family = "wasm", not(target_feature = "atomics"))))]
    RunningThread(std::thread::JoinHandle<AsyncTaskOutcome>),
    /// Deferred cooperative task queued on single-threaded `wasm32`/`wasm64`.
    #[cfg(all(target_family = "wasm", not(target_feature = "atomics")))]
    PendingCoop(AsyncTaskEntryFn),
    /// Task already awaited by a prior `WAIT FOR` (`EC-ASYNC-COMPLETED` on re-wait).
    AlreadyAwaited,
    /// Fire-and-forget `DETACH`ed handle (`EC-ASYNC-INVALID-HANDLE` if passed to `WAIT FOR`).
    Detached(
        #[cfg(not(all(target_family = "wasm", not(target_feature = "atomics"))))]
        std::thread::JoinHandle<AsyncTaskOutcome>,
        #[cfg(all(target_family = "wasm", not(target_feature = "atomics")))] AsyncTaskEntryFn,
    ),
}

/// Process-wide registry of ISO/IEC 1989:2023 asynchronous execution tasks.
struct AsyncRegistry {
    /// Next non-zero monotonic `ASYNC-HANDLE` token (`>= 1`).
    next_handle: u64,
    /// Active, finished, awaited, and detached slots keyed by handle token.
    slots: BTreeMap<u64, AsyncSlotState>,
}

impl AsyncRegistry {
    /// Creates an empty [`AsyncRegistry`].
    const fn new() -> Self {
        Self {
            next_handle: 1,
            slots: BTreeMap::new(),
        }
    }
}

/// Returns the singleton [`AsyncRegistry`] mutex.
fn async_registry() -> &'static Mutex<AsyncRegistry> {
    /// Lazily initialized global async task registry.
    static REG: OnceLock<Mutex<AsyncRegistry>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(AsyncRegistry::new()))
}

/// Invokes `entry()` inside `catch_unwind` and converts panics into `AsyncTaskOutcome { failed: true }`.
///
/// # Arguments
///
/// * `entry` - Compiled C-ABI `() -> i32` task function pointer.
#[expect(
    unsafe_code,
    reason = "Invokes compiler-emitted C-ABI `() -> i32` async task helper."
)]
fn run_async_task_catching(entry: AsyncTaskEntryFn) -> AsyncTaskOutcome {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `entry` is a compiler-generated `() -> i32` C-ABI helper function.
        unsafe { entry() }
    }));
    res.map_or(
        AsyncTaskOutcome {
            return_code: -1,
            failed: true,
        },
        |rc| AsyncTaskOutcome {
            return_code: rc,
            failed: rc < 0,
        },
    )
}

/// Probes and resolves a `CALL ... ASYNC` target synchronously before task launch.
///
/// Returns a non-null C-ABI code pointer on success, or null after raising `EC-PROGRAM-NOT-FOUND`.
///
/// # Arguments
///
/// * `caller_cstr` - Nullable NUL-terminated caller `PROGRAM-ID` string.
/// * `target_ptr` - Target name bytes or raw code pointer.
/// * `target_len_or_mode` - `>= 0` byte length, `-1` `PROGRAM-POINTER`, or `-2` code pointer.
/// * `flags` - Bit `0`: caller has `ON EXCEPTION`; Bit `2`: external-only resolution.
///
/// # Safety
///
/// Pointers must satisfy `crate::cob_lifecycle_abi::probe_async_call_target`.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_async_probe_callee` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_async_probe_callee(
    caller_cstr: *const c_char,
    target_ptr: *const u8,
    target_len_or_mode: i64,
    flags: i32,
) -> *const u8 {
    // SAFETY: Caller upholds C-ABI pointer contracts.
    unsafe {
        crate::cob_lifecycle_abi::probe_async_call_target(
            caller_cstr,
            target_ptr,
            target_len_or_mode,
            flags,
        )
    }
}

/// Spawns an ISO/IEC 1989:2023 asynchronous task (`CALL ... ASYNC` or `PERFORM ... ASYNC`),
/// returning its non-zero 64-bit `ASYNC-HANDLE` token (`0` when `detached != 0` or `task_fn` is null).
///
/// # Arguments
///
/// * `task_fn` - Compiled C-ABI task helper `extern "C" fn() -> i32`.
/// * `detached` - Non-zero for `ASYNC DETACH` (joined automatically at run-unit exit).
///
/// # Safety
///
/// `task_fn` (when `Some`) must be a valid C-ABI `() -> i32` function pointer.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_async_spawn_fn` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_async_spawn_fn(
    task_fn: Option<AsyncTaskEntryFn>,
    detached: i32,
) -> u64 {
    let Some(entry) = task_fn else {
        note_runtime_exception(ExceptionCode::EcAsyncImp, "CALL", "", true);
        return 0;
    };
    let mut reg = async_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let handle = reg.next_handle;
    reg.next_handle = reg.next_handle.saturating_add(1);

    #[cfg(not(all(target_family = "wasm", not(target_feature = "atomics"))))]
    {
        let jh = std::thread::spawn(move || run_async_task_catching(entry));
        if detached != 0 {
            let _ignored = reg.slots.insert(handle, AsyncSlotState::Detached(jh));
            return 0;
        }
        let _ignored = reg.slots.insert(handle, AsyncSlotState::RunningThread(jh));
    }
    #[cfg(all(target_family = "wasm", not(target_feature = "atomics")))]
    {
        if detached != 0 {
            let _ignored = reg.slots.insert(handle, AsyncSlotState::Detached(entry));
            return 0;
        }
        let _ignored = reg.slots.insert(handle, AsyncSlotState::PendingCoop(entry));
    }
    handle
}

/// Awaits `count` `ASYNC-HANDLE` tokens for ISO/IEC 1989:2023 `WAIT FOR`.
///
/// Returns `0` on normal completion, `-1` on `EC-ASYNC-INVALID-HANDLE`, `-2` on `EC-ASYNC-COMPLETED`,
/// or `-3` on `EC-ASYNC-FAILED`.
///
/// # Arguments
///
/// * `handles_ptr` - Array of `count` 64-bit `ASYNC-HANDLE` tokens.
/// * `count` - Number of handles (`>= 1`).
/// * `has_on_exception` - Non-zero when the `WAIT` statement carries an inline `ON EXCEPTION` phrase.
/// * `out_completed` - Optional out-pointer receiving the number of completed tasks.
///
/// # Safety
///
/// `handles_ptr` must reference `count` readable `u64` values; non-null `out_completed` must be writable.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_async_wait` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_async_wait(
    handles_ptr: *const u64,
    count: usize,
    has_on_exception: i32,
    out_completed: *mut i64,
) -> i32 {
    if !out_completed.is_null() {
        // SAFETY: Caller guarantees non-null `out_completed` points to a writable `i64`.
        unsafe { *out_completed = 0 };
    }
    if handles_ptr.is_null() || count == 0 {
        note_runtime_exception(
            ExceptionCode::EcAsyncInvalidHandle,
            "WAIT",
            "",
            has_on_exception == 0,
        );
        return -1;
    }
    // SAFETY: Caller guarantees `handles_ptr` spans `count` readable `u64` words.
    let handles = unsafe { core::slice::from_raw_parts(handles_ptr, count) };
    let mark_pending = has_on_exception == 0;
    let mut completed = 0_i64;
    for &hid in handles {
        match await_single_handle(hid) {
            Ok(outcome) => {
                if outcome.failed {
                    note_runtime_exception(ExceptionCode::EcAsyncFailed, "WAIT", "", mark_pending);
                    return -3;
                }
                completed = completed.saturating_add(1);
            }
            Err(ec) => {
                note_runtime_exception(ec, "WAIT", "", mark_pending);
                return if ec == ExceptionCode::EcAsyncCompleted {
                    -2
                } else {
                    -1
                };
            }
        }
    }
    if !out_completed.is_null() {
        // SAFETY: Caller guarantees non-null `out_completed` points to a writable `i64`.
        unsafe { *out_completed = completed };
    }
    0
}

/// Extracts, runs/joins, and transitions a single `ASYNC-HANDLE` `hid` to `AlreadyAwaited`.
///
/// # Arguments
///
/// * `hid` - 64-bit `ASYNC-HANDLE` token.
///
/// # Errors
///
/// Returns `ExceptionCode::EcAsyncInvalidHandle` or `ExceptionCode::EcAsyncCompleted` if `hid` cannot be awaited.
fn await_single_handle(hid: u64) -> Result<AsyncTaskOutcome, ExceptionCode> {
    if hid == 0 {
        return Err(ExceptionCode::EcAsyncInvalidHandle);
    }
    let taken = {
        let removed = async_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .slots
            .remove(&hid);
        match removed {
            None => return Err(ExceptionCode::EcAsyncInvalidHandle),
            Some(AsyncSlotState::AlreadyAwaited) => {
                let _ignored = async_registry()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .slots
                    .insert(hid, AsyncSlotState::AlreadyAwaited);
                return Err(ExceptionCode::EcAsyncCompleted);
            }
            Some(st @ AsyncSlotState::Detached(_)) => {
                let _ignored = async_registry()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .slots
                    .insert(hid, st);
                return Err(ExceptionCode::EcAsyncInvalidHandle);
            }
            #[cfg(not(all(target_family = "wasm", not(target_feature = "atomics"))))]
            Some(AsyncSlotState::RunningThread(jh)) => jh,
            #[cfg(all(target_family = "wasm", not(target_feature = "atomics")))]
            Some(AsyncSlotState::PendingCoop(entry)) => entry,
        }
    };
    #[cfg(not(all(target_family = "wasm", not(target_feature = "atomics"))))]
    let outcome = taken.join().unwrap_or(AsyncTaskOutcome {
        return_code: -1,
        failed: true,
    });
    #[cfg(all(target_family = "wasm", not(target_feature = "atomics")))]
    let outcome = run_async_task_catching(taken);
    let _ignored = async_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .slots
        .insert(hid, AsyncSlotState::AlreadyAwaited);
    Ok(outcome)
}

/// Single queued message inside the ISO/IEC 1989:2023 Message Control System broker.
#[derive(Debug, Clone)]
struct McsEnvelope {
    /// Raw message payload bytes.
    payload: Vec<u8>,
    /// Associated conversation ID (`0` when stateless).
    conv_id: u64,
}

/// Active conversation entry inside [`McsBroker`].
#[derive(Debug, Clone)]
struct McsConversation {
    /// Endpoint tag bound when the conversation opened.
    endpoint: String,
    /// Whether `ENDING` has closed this conversation.
    closed: bool,
    /// Dedicated FIFO queue for messages sent on this conversation.
    queue: VecDeque<McsEnvelope>,
}

/// In-memory FIFO broker backing ISO/IEC 1989:2023 `SEND` and `RECEIVE` MCS operations.
struct McsBroker {
    /// Next non-zero conversation token (`>= 1`).
    next_conv_id: u64,
    /// Stateless/endpoint FIFO queues keyed by trimmed uppercase/verbatim endpoint tag.
    endpoints: BTreeMap<String, VecDeque<McsEnvelope>>,
    /// Active and closed conversations keyed by conversation ID.
    conversations: BTreeMap<u64, McsConversation>,
}

impl McsBroker {
    /// Creates an empty [`McsBroker`].
    const fn new() -> Self {
        Self {
            next_conv_id: 1,
            endpoints: BTreeMap::new(),
            conversations: BTreeMap::new(),
        }
    }

    /// Clears all queued messages and conversations.
    fn clear(&mut self) {
        self.next_conv_id = 1;
        self.endpoints.clear();
        self.conversations.clear();
    }
}

/// Returns the singleton `(Mutex<McsBroker>, Condvar)` pair.
fn mcs_broker() -> &'static (Mutex<McsBroker>, Condvar) {
    /// Lazily initialized MCS broker and arrival condvar.
    static BROKER: OnceLock<(Mutex<McsBroker>, Condvar)> = OnceLock::new();
    BROKER.get_or_init(|| (Mutex::new(McsBroker::new()), Condvar::new()))
}

/// Decodes a conversation handle field (numeric, binary, or alphanumeric digits) into a `u64` ID.
///
/// # Arguments
///
/// * `bytes` - Handle field storage bytes.
/// * `spec_bytes` - Serialized `RuntimeFieldSpec` bytes (empty falls back to ASCII/native-int parsing).
fn read_conv_handle_id(bytes: &[u8], spec_bytes: &[u8]) -> u64 {
    if !spec_bytes.is_empty()
        && let Ok(spec) = decode_field_spec(spec_bytes)
        && let Ok(dec) = decode_numeric_field(bytes, &spec.desc)
    {
        let (unscaled, _) = dec.rescale_scale_factor(
            coblang_common::ScaleFactor::ZERO,
            coblang_decimal::RoundingMode::Truncation,
        );
        return unscaled.to_string().parse::<u64>().unwrap_or(0);
    }
    if let Ok(arr) = <[u8; 8]>::try_from(bytes)
        && bytes.iter().any(|b| !b.is_ascii_graphic() && *b != b' ')
    {
        return u64::from_ne_bytes(arr);
    }
    String::from_utf8_lossy(bytes)
        .trim()
        .parse::<u64>()
        .unwrap_or(0)
}

/// Stores a `u64` conversation ID back into a conversation handle field.
///
/// # Arguments
///
/// * `dst` - Mutable handle field bytes.
/// * `spec_bytes` - Serialized `RuntimeFieldSpec` bytes.
/// * `conv_id` - Conversation token to store.
fn write_conv_handle_id(dst: &mut [u8], spec_bytes: &[u8], conv_id: u64) {
    if !spec_bytes.is_empty()
        && let Ok(spec) = decode_field_spec(spec_bytes)
    {
        if matches!(
            spec.desc.category(),
            coblang_hir::DataCategory::Numeric | coblang_hir::DataCategory::NumericEdited
        ) {
            let dec = coblang_decimal::FixedDecimal::from_i64(i64::try_from(conv_id).unwrap_or(0));
            let _ignored = store_decimal_to_field(
                &dec,
                dst,
                &spec.desc,
                coblang_decimal::RoundingMode::Truncation,
                coblang_decimal::HighOrderPolicy::ModuloTruncate,
            );
            return;
        }
        let txt = conv_id.to_string();
        let _ignored = execute_move(
            MoveSource::AlphanumericLiteral(txt.as_bytes()),
            dst,
            &spec.desc,
        );
        return;
    }
    if let Ok(slot) = <&mut [u8; 8]>::try_from(dst) {
        *slot = conv_id.to_ne_bytes();
    }
}

/// Executes ISO/IEC 1989:2023 MCS `SEND`, updating `MCS-STATUS` and raising `EC-MCS-*` on error.
///
/// Returns `0` on success or negative code when an exception was raised.
///
/// # Arguments
///
/// * `tag_ptr` - Destination endpoint tag bytes (null when omitted).
/// * `tag_len` - Byte length of `tag_ptr` (`0` when omitted).
/// * `msg_ptr` - Outgoing message payload bytes.
/// * `msg_len` - Byte length of `msg_ptr`.
/// * `conv_ptr` - Optional conversation handle storage pointer (null when omitted).
/// * `conv_len` - Byte length of `conv_ptr`.
/// * `conv_spec_ptr` - Serialized `RuntimeFieldSpec` for `conv_ptr` (null when omitted).
/// * `conv_spec_len` - Byte length of `conv_spec_ptr`.
/// * `flags` - Bits `0..=1`: `0=None`, `1=Keeping`, `2=Ending`; Bit `4`: `has_on_exception`.
///
/// # Safety
///
/// Non-null slice pointers must be valid for their given byte lengths (`conv_ptr` writable).
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_mcs_send` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_mcs_send(
    tag_ptr: *const u8,
    tag_len: usize,
    msg_ptr: *const u8,
    msg_len: usize,
    conv_ptr: *mut u8,
    conv_len: usize,
    conv_spec_ptr: *const u8,
    conv_spec_len: usize,
    flags: i32,
) -> i32 {
    let conv_action = flags & 0x03;
    let mark_pending = (flags & 0x10) == 0;
    // SAFETY: Validated via `read_raw_slice`.
    let tag_bytes = unsafe { read_raw_slice(tag_ptr, tag_len, "coblang_rt_mcs_send", "tag_ptr") }
        .unwrap_or(&[]);
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(msg_bytes) =
        (unsafe { read_raw_slice(msg_ptr, msg_len, "coblang_rt_mcs_send", "msg_ptr") })
    else {
        set_mcs_status_bytes(*b"30");
        note_runtime_exception(ExceptionCode::EcMcsImp, "SEND", "", mark_pending);
        return -1;
    };
    let tag = String::from_utf8_lossy(tag_bytes).trim().to_owned();
    let has_conv = !conv_ptr.is_null() && conv_len > 0;
    // SAFETY: Validated via `read_raw_slice`.
    let conv_spec =
        unsafe { read_raw_slice(conv_spec_ptr, conv_spec_len, "coblang_rt_mcs_send", "spec") }
            .unwrap_or(&[]);
    let cur_cid = if has_conv {
        // SAFETY: `conv_ptr` is non-null and spans `conv_len` bytes.
        let sl = unsafe { core::slice::from_raw_parts(conv_ptr.cast_const(), conv_len) };
        read_conv_handle_id(sl, conv_spec)
    } else {
        0
    };

    let out_cid = match enqueue_mcs_send(&tag, msg_bytes, has_conv, cur_cid, conv_action) {
        Ok(cid) => cid,
        Err((status, ec)) => {
            set_mcs_status_bytes(status);
            note_runtime_exception(ec, "SEND", "", mark_pending);
            return -1;
        }
    };
    if has_conv {
        // SAFETY: `has_conv` guarantees non-null `conv_ptr` with `conv_len > 0` writable bytes.
        let conv_dst = unsafe { core::slice::from_raw_parts_mut(conv_ptr, conv_len) };
        let stored_id = if conv_action == 2 { 0 } else { out_cid };
        write_conv_handle_id(conv_dst, conv_spec, stored_id);
    }
    set_mcs_status_bytes(*b"00");
    0
}

/// Enqueues an outgoing MCS message inside [`McsBroker`] and notifies any waiting `RECEIVE` consumer.
///
/// # Arguments
///
/// * `tag` - Trimmed destination endpoint tag.
/// * `payload` - Outgoing message bytes.
/// * `has_conv` - Whether a conversation handle operand was supplied.
/// * `cur_cid` - Incoming conversation ID (`0` opens a new conversation when `KEEPING` or `has_conv`).
/// * `conv_action` - `0 = None`, `1 = Keeping`, `2 = Ending`.
///
/// # Errors
///
/// Returns `(mcs_status, ExceptionCode)` if the tag or conversation handle is invalid.
fn enqueue_mcs_send(
    tag: &str,
    payload: &[u8],
    has_conv: bool,
    cur_cid: u64,
    conv_action: i32,
) -> Result<u64, ([u8; 2], ExceptionCode)> {
    let (lock, cvar) = mcs_broker();
    let mut brk = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if has_conv && cur_cid != 0 {
        let Some(conv) = brk.conversations.get_mut(&cur_cid) else {
            return Err((*b"24", ExceptionCode::EcMcsNoConversation));
        };
        if conv.closed {
            return Err((*b"24", ExceptionCode::EcMcsNoConversation));
        }
        let ep = conv.endpoint.clone();
        let env = McsEnvelope {
            payload: payload.to_vec(),
            conv_id: cur_cid,
        };
        conv.queue.push_back(env.clone());
        if conv_action == 2 {
            conv.closed = true;
        }
        brk.endpoints.entry(ep).or_default().push_back(env);
        drop(brk);
        cvar.notify_all();
        return Ok(cur_cid);
    }
    if has_conv && (conv_action == 2 || tag.is_empty()) {
        return Err((*b"24", ExceptionCode::EcMcsNoConversation));
    }
    if tag.is_empty() {
        return Err((*b"21", ExceptionCode::EcMcsInvalidTag));
    }
    let assigned_cid = if has_conv || conv_action == 1 {
        let cid = brk.next_conv_id;
        brk.next_conv_id = brk.next_conv_id.saturating_add(1);
        let mut q = VecDeque::new();
        q.push_back(McsEnvelope {
            payload: payload.to_vec(),
            conv_id: cid,
        });
        let _ignored = brk.conversations.insert(
            cid,
            McsConversation {
                endpoint: String::from(tag),
                closed: conv_action == 2,
                queue: q,
            },
        );
        cid
    } else {
        0
    };
    brk.endpoints
        .entry(String::from(tag))
        .or_default()
        .push_back(McsEnvelope {
            payload: payload.to_vec(),
            conv_id: assigned_cid,
        });
    drop(brk);
    cvar.notify_all();
    Ok(assigned_cid)
}

/// Executes ISO/IEC 1989:2023 MCS `RECEIVE`, updating `MCS-STATUS` and raising `EC-MCS-*` on error.
///
/// Returns `0` on clean receipt (or `"10"` empty poll under `NO WAIT`), or negative code on exception.
///
/// # Arguments
///
/// * `tag_ptr` - Optional source endpoint tag bytes.
/// * `tag_len` - Byte length of `tag_ptr`.
/// * `dst_ptr` - Receiving message buffer pointer.
/// * `dst_len` - Byte length of `dst_ptr`.
/// * `dst_spec_ptr` - Serialized `RuntimeFieldSpec` for `dst_ptr`.
/// * `dst_spec_len` - Byte length of `dst_spec_ptr`.
/// * `conv_ptr` - Optional conversation handle storage pointer.
/// * `conv_len` - Byte length of `conv_ptr`.
/// * `conv_spec_ptr` - Serialized `RuntimeFieldSpec` for `conv_ptr`.
/// * `conv_spec_len` - Byte length of `conv_spec_ptr`.
/// * `wait_millis` - `< 0` `NO WAIT`, `0` immediate/default poll, `> 0` bounded wait in milliseconds.
/// * `flags` - Bits `0..=1`: `0=None`, `1=Keeping`, `2=Ending`; Bit `4`: `has_on_exception`.
///
/// # Safety
///
/// Non-null slice pointers must be valid for their given byte lengths (`dst_ptr` and `conv_ptr` writable).
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_mcs_receive` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_mcs_receive(
    tag_ptr: *const u8,
    tag_len: usize,
    dst_ptr: *mut u8,
    dst_len: usize,
    dst_spec_ptr: *const u8,
    dst_spec_len: usize,
    conv_ptr: *mut u8,
    conv_len: usize,
    conv_spec_ptr: *const u8,
    conv_spec_len: usize,
    wait_millis: i64,
    flags: i32,
) -> i32 {
    let conv_action = flags & 0x03;
    let mark_pending = (flags & 0x10) == 0;
    // SAFETY: Validated via `read_raw_slice`.
    let tag_bytes =
        unsafe { read_raw_slice(tag_ptr, tag_len, "coblang_rt_mcs_receive", "tag") }.unwrap_or(&[]);
    // SAFETY: Validated via `write_raw_slice`.
    let Ok(dst_slice) =
        (unsafe { write_raw_slice(dst_ptr, dst_len, "coblang_rt_mcs_receive", "dst_ptr") })
    else {
        set_mcs_status_bytes(*b"30");
        note_runtime_exception(ExceptionCode::EcMcsImp, "RECEIVE", "", mark_pending);
        return -1;
    };
    // SAFETY: Validated via `read_raw_slice`.
    let dst_spec =
        unsafe { read_raw_slice(dst_spec_ptr, dst_spec_len, "coblang_rt_mcs_receive", "spec") }
            .unwrap_or(&[]);
    let tag = String::from_utf8_lossy(tag_bytes).trim().to_owned();
    let has_conv = !conv_ptr.is_null() && conv_len > 0;
    // SAFETY: Validated via `read_raw_slice`.
    let conv_spec = unsafe {
        read_raw_slice(
            conv_spec_ptr,
            conv_spec_len,
            "coblang_rt_mcs_receive",
            "cspec",
        )
    }
    .unwrap_or(&[]);
    let cur_cid = if has_conv {
        // SAFETY: `conv_ptr` is non-null and spans `conv_len` bytes.
        let sl = unsafe { core::slice::from_raw_parts(conv_ptr.cast_const(), conv_len) };
        read_conv_handle_id(sl, conv_spec)
    } else {
        0
    };

    let env_opt = match dequeue_mcs_receive(&tag, has_conv, cur_cid, conv_action, wait_millis) {
        Ok(opt) => opt,
        Err((status, ec)) => {
            set_mcs_status_bytes(status);
            note_runtime_exception(ec, "RECEIVE", "", mark_pending);
            return -1;
        }
    };
    let Some(env) = env_opt else {
        set_mcs_status_bytes(*b"10");
        return 0;
    };
    if has_conv {
        // SAFETY: `has_conv` guarantees non-null `conv_ptr` with `conv_len > 0` writable bytes.
        let conv_dst = unsafe { core::slice::from_raw_parts_mut(conv_ptr, conv_len) };
        let stored_id = if conv_action == 2 { 0 } else { env.conv_id };
        write_conv_handle_id(conv_dst, conv_spec, stored_id);
    }
    store_received_mcs_payload(dst_slice, dst_spec, &env.payload, mark_pending)
}

/// Copies `payload` into `dst_slice` (formatted via `dst_spec`), raising `EC-MCS-MESSAGE-LENGTH` on truncation.
///
/// # Arguments
///
/// * `dst_slice` - Destination receiving field bytes.
/// * `dst_spec` - Serialized `RuntimeFieldSpec` bytes for `dst_slice`.
/// * `payload` - Dequeued message payload bytes.
/// * `mark_pending` - Whether M13 pending exception should be armed when no `ON EXCEPTION` handler exists.
fn store_received_mcs_payload(
    dst_slice: &mut [u8],
    dst_spec: &[u8],
    payload: &[u8],
    mark_pending: bool,
) -> i32 {
    if let Ok(spec) = decode_field_spec(dst_spec) {
        let _ignored = execute_move(
            MoveSource::AlphanumericLiteral(payload),
            dst_slice,
            &spec.desc,
        );
    } else {
        dst_slice.fill(b' ');
        let n = dst_slice.len().min(payload.len());
        dst_slice
            .get_mut(..n)
            .unwrap_or(&mut [])
            .copy_from_slice(payload.get(..n).unwrap_or(&[]));
    }
    if payload.len() > dst_slice.len() {
        set_mcs_status_bytes(*b"04");
        note_runtime_exception(
            ExceptionCode::EcMcsMessageLength,
            "RECEIVE",
            "",
            mark_pending,
        );
        -1
    } else {
        set_mcs_status_bytes(*b"00");
        0
    }
}

/// Dequeues the next matching [`McsEnvelope`] from [`McsBroker`], waiting up to `wait_millis` if positive.
///
/// # Arguments
///
/// * `tag` - Trimmed source endpoint tag.
/// * `has_conv` - Whether a conversation handle operand was supplied.
/// * `cur_cid` - Active conversation ID (`0` receives from `tag`).
/// * `conv_action` - `0 = None`, `1 = Keeping`, `2 = Ending`.
/// * `wait_millis` - `< 0` `NO WAIT`, `0` immediate poll, `> 0` wait budget in milliseconds.
///
/// # Errors
///
/// Returns `(mcs_status, ExceptionCode)` if the tag or conversation handle is invalid or closed.
fn dequeue_mcs_receive(
    tag: &str,
    has_conv: bool,
    cur_cid: u64,
    conv_action: i32,
    wait_millis: i64,
) -> Result<Option<McsEnvelope>, ([u8; 2], ExceptionCode)> {
    let (lock, cvar) = mcs_broker();
    let mut brk = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let deadline = (wait_millis > 0)
        .then(|| Instant::now() + Duration::from_millis(u64::try_from(wait_millis).unwrap_or(0)));

    loop {
        if has_conv && cur_cid != 0 {
            let Some(conv) = brk.conversations.get_mut(&cur_cid) else {
                return Err((*b"24", ExceptionCode::EcMcsNoConversation));
            };
            if let Some(env) = conv.queue.pop_front() {
                let ep = conv.endpoint.clone();
                if conv_action == 2 {
                    conv.closed = true;
                }
                let pop_ep = brk
                    .endpoints
                    .get(&ep)
                    .and_then(VecDeque::front)
                    .is_some_and(|f| f.conv_id == cur_cid);
                if pop_ep {
                    let _ignored = brk.endpoints.get_mut(&ep).and_then(VecDeque::pop_front);
                }
                return Ok(Some(env));
            }
            if conv.closed {
                return Err((*b"24", ExceptionCode::EcMcsNoConversation));
            }
        } else {
            if tag.is_empty() {
                if has_conv {
                    return Err((*b"24", ExceptionCode::EcMcsNoConversation));
                }
                return Err((*b"21", ExceptionCode::EcMcsInvalidTag));
            }
            if let Some(q) = brk.endpoints.get_mut(tag)
                && let Some(env) = q.pop_front()
            {
                if let Some(conv) = brk.conversations.get_mut(&env.conv_id) {
                    let _ignored = conv.queue.pop_front();
                    if conv_action == 2 {
                        conv.closed = true;
                    }
                }
                return Ok(Some(env));
            }
        }
        let Some(dl) = deadline else {
            return Ok(None);
        };
        let now = Instant::now();
        if now >= dl {
            return Ok(None);
        }
        let (next_brk, _) = cvar
            .wait_timeout(brk, dl.saturating_duration_since(now))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        brk = next_brk;
    }
}

/// Joins any pending/detached asynchronous tasks and clears MCS broker state on run-unit teardown.
pub fn reset_cobol2023_runtime_state() {
    let drained: Vec<AsyncSlotState> = {
        let mut reg = async_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg.next_handle = 1;
        core::mem::take(&mut reg.slots).into_values().collect()
    };
    for slot in drained {
        match slot {
            #[cfg(not(all(target_family = "wasm", not(target_feature = "atomics"))))]
            AsyncSlotState::RunningThread(jh) | AsyncSlotState::Detached(jh) => {
                let _ignored = jh.join();
            }
            #[cfg(all(target_family = "wasm", not(target_feature = "atomics")))]
            AsyncSlotState::PendingCoop(entry) | AsyncSlotState::Detached(entry) => {
                let _ignored = run_async_task_catching(entry);
            }
            AsyncSlotState::AlreadyAwaited => {}
        }
    }
    let (lock, _) = mcs_broker();
    lock.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    set_mcs_status_bytes(*b"00");
}
