//! Audited C-ABI entrypoints for the ANSI Communications Module.

use coblang_rt_core::{
    accept_env::{CobolDateTime, RuntimeAcceptSource},
    comm::{
        CommCdDirKind, CommReceiveWireMeta, CommSendPayloadPresence, CommSendWireMeta,
        CommToggleWireMeta,
    },
    with_global_runtime,
};

use crate::field_abi::{read_raw_slice, write_raw_slice};

/// Formats current `(YYMMDD, HHMMSSCC)` ASCII timestamps for an outgoing MCS message.
#[must_use]
fn current_mcs_stamp() -> ([u8; 6], [u8; 8]) {
    let dt = CobolDateTime::now_system();
    let d_str = dt.format_for_accept(RuntimeAcceptSource::DateYymmdd);
    let t_str = dt.format_for_accept(RuntimeAcceptSource::TimeStandard8);
    let mut d = *b"000000";
    let mut t = *b"00000000";
    for (dst, src) in d.iter_mut().zip(d_str.bytes()) {
        *dst = src;
    }
    for (dst, src) in t.iter_mut().zip(t_str.bytes()) {
        *dst = src;
    }
    (d, t)
}

/// Executes `ENABLE` or `DISABLE` on a `COMMUNICATION SECTION` `CD` (`0` = ok, `-1` = invalid pointer).
///
/// # Arguments
///
/// * `packed_meta` - [`CommToggleWireMeta`] packed word.
/// * `cd_ptr` - Mutable `01 <cd-name>` storage pointer.
/// * `cd_len` - Byte length of `01 <cd-name>`.
/// * `key_ptr` - Optional `[WITH] KEY` password byte pointer (null when omitted).
/// * `key_len` - Byte length of `key_ptr` (`0` when omitted).
///
/// # Safety
///
/// `cd_ptr` must reference `cd_len` valid mutable bytes; when `!key_ptr.is_null()` and `key_len > 0`, `key_ptr` must reference `key_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited Communications Module `ENABLE`/`DISABLE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_comm_toggle(
    packed_meta: i64,
    cd_ptr: *mut u8,
    cd_len: usize,
    key_ptr: *const u8,
    key_len: usize,
) -> i32 {
    // SAFETY: Caller guarantees `cd_ptr` points to `cd_len` mutable bytes.
    let Ok(cd_buf) =
        (unsafe { write_raw_slice(cd_ptr, cd_len, "coblang_rt_comm_toggle", "cd_ptr") })
    else {
        return -1;
    };
    let key_slice = if key_ptr.is_null() {
        None
    } else {
        // SAFETY: Validated non-null `key_ptr`; caller guarantees `key_len` readable bytes.
        Some(unsafe { core::slice::from_raw_parts(key_ptr, key_len) })
    };
    let meta = CommToggleWireMeta::decode(packed_meta);
    let seed = coblang_common::host_env_var("COBLANG_MCS_SEED");
    with_global_runtime(|rt| {
        let mcs = rt.mcs_mut();
        mcs.ensure_seeded(seed.as_deref());
        mcs.execute_toggle(meta, cd_buf, key_slice);
    });
    0
}

/// Executes `SEND` on an `OUTPUT` or `I-O` `CD` (`0` = ok, `-1` = invalid pointer).
///
/// # Arguments
///
/// * `packed_meta` - [`CommSendWireMeta`] packed word.
/// * `cd_ptr` - Mutable `01 <cd-name>` storage pointer.
/// * `cd_len` - Byte length of `01 <cd-name>`.
/// * `from_ptr` - Optional `FROM` source payload pointer.
/// * `from_len` - Byte length of `from_ptr`.
/// * `ind_val` - Segment/message/group delimiter code (`0..=3`).
///
/// # Safety
///
/// `cd_ptr` must reference `cd_len` mutable bytes; when `payload == Present`, `from_ptr` must reference `from_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited Communications Module `SEND` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_comm_send(
    packed_meta: i64,
    cd_ptr: *mut u8,
    cd_len: usize,
    from_ptr: *const u8,
    from_len: usize,
    ind_val: i32,
) -> i32 {
    // SAFETY: Caller guarantees `cd_ptr` points to `cd_len` mutable bytes.
    let Ok(cd_buf) = (unsafe { write_raw_slice(cd_ptr, cd_len, "coblang_rt_comm_send", "cd_ptr") })
    else {
        return -1;
    };
    let meta = CommSendWireMeta::decode(packed_meta);
    let from_slice = if meta.payload == CommSendPayloadPresence::Present {
        // SAFETY: Caller guarantees `from_ptr` points to `from_len` readable bytes when `Present`.
        let Ok(fs) =
            (unsafe { read_raw_slice(from_ptr, from_len, "coblang_rt_comm_send", "from_ptr") })
        else {
            return -1;
        };
        Some(fs)
    } else {
        None
    };
    let stamp = current_mcs_stamp();
    let seed = coblang_common::host_env_var("COBLANG_MCS_SEED");
    with_global_runtime(|rt| {
        let mcs = rt.mcs_mut();
        mcs.ensure_seeded(seed.as_deref());
        mcs.execute_send(meta, cd_buf, from_slice, ind_val, stamp);
    });
    0
}

/// Executes `RECEIVE` on an `INPUT` or `I-O` `CD` (`1` = delivered data, `2` = no data, `0` = status error, `-1` = invalid pointer).
///
/// # Arguments
///
/// * `packed_meta` - [`CommReceiveWireMeta`] packed word.
/// * `cd_ptr` - Mutable `01 <cd-name>` storage pointer.
/// * `cd_len` - Byte length of `01 <cd-name>`.
/// * `into_ptr` - Mutable target receiving buffer (`INTO identifier`).
/// * `into_len` - Byte length of `into_ptr`.
///
/// # Safety
///
/// `cd_ptr` and `into_ptr` must reference non-overlapping valid mutable buffers of lengths `cd_len` and `into_len` respectively.
#[expect(
    unsafe_code,
    reason = "Audited Communications Module `RECEIVE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_comm_receive(
    packed_meta: i64,
    cd_ptr: *mut u8,
    cd_len: usize,
    into_ptr: *mut u8,
    into_len: usize,
) -> i32 {
    // SAFETY: Caller guarantees `cd_ptr` points to `cd_len` mutable bytes.
    let Ok(cd_buf) =
        (unsafe { write_raw_slice(cd_ptr, cd_len, "coblang_rt_comm_receive", "cd_ptr") })
    else {
        return -1;
    };
    // SAFETY: Caller guarantees `into_ptr` points to `into_len` mutable bytes distinct from `cd_ptr`.
    let Ok(into_buf) =
        (unsafe { write_raw_slice(into_ptr, into_len, "coblang_rt_comm_receive", "into_ptr") })
    else {
        return -1;
    };
    let meta = CommReceiveWireMeta::decode(packed_meta);
    let seed = coblang_common::host_env_var("COBLANG_MCS_SEED");
    with_global_runtime(|rt| {
        let mcs = rt.mcs_mut();
        mcs.ensure_seeded(seed.as_deref());
        mcs.execute_receive(meta, cd_buf, into_buf).to_abi_code()
    })
}

/// Executes `PURGE cd-name` (`0` = ok, `-1` = invalid pointer).
///
/// # Arguments
///
/// * `packed_meta` - Low 32 bits = `CommCdDirKind`, high 32 bits = `dest_occurs`.
/// * `cd_ptr` - Mutable `01 <cd-name>` storage pointer.
/// * `cd_len` - Byte length of `01 <cd-name>`.
///
/// # Safety
///
/// `cd_ptr` must reference `cd_len` valid mutable bytes.
#[expect(
    unsafe_code,
    reason = "Audited Communications Module `PURGE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_comm_purge(
    packed_meta: i64,
    cd_ptr: *mut u8,
    cd_len: usize,
) -> i32 {
    // SAFETY: Caller guarantees `cd_ptr` points to `cd_len` mutable bytes.
    let Ok(cd_buf) =
        (unsafe { write_raw_slice(cd_ptr, cd_len, "coblang_rt_comm_purge", "cd_ptr") })
    else {
        return -1;
    };
    let dir = CommCdDirKind::from_abi_code((packed_meta & 0xF) as i32);
    let occ = u32::try_from((packed_meta >> 32) & 0x7FFF_FFFF)
        .unwrap_or(1)
        .max(1);
    let seed = coblang_common::host_env_var("COBLANG_MCS_SEED");
    with_global_runtime(|rt| {
        let mcs = rt.mcs_mut();
        mcs.ensure_seeded(seed.as_deref());
        mcs.execute_purge(dir, occ, cd_buf);
    });
    0
}

/// Executes `ACCEPT cd-name [MESSAGE] COUNT` (`0` = ok, `-1` = invalid pointer).
///
/// # Arguments
///
/// * `is_initial` - Non-zero when `FOR INITIAL INPUT` was declared on the `CD`.
/// * `cd_ptr` - Mutable `87`-byte input `CD` storage pointer.
/// * `cd_len` - Byte length of `01 <cd-name>`.
///
/// # Safety
///
/// `cd_ptr` must reference `cd_len` valid mutable bytes.
#[expect(
    unsafe_code,
    reason = "Audited Communications Module `ACCEPT ... COUNT` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_comm_count(
    is_initial: i32,
    cd_ptr: *mut u8,
    cd_len: usize,
) -> i32 {
    // SAFETY: Caller guarantees `cd_ptr` points to `cd_len` mutable bytes.
    let Ok(cd_buf) =
        (unsafe { write_raw_slice(cd_ptr, cd_len, "coblang_rt_comm_count", "cd_ptr") })
    else {
        return -1;
    };
    let seed = coblang_common::host_env_var("COBLANG_MCS_SEED");
    with_global_runtime(|rt| {
        let mcs = rt.mcs_mut();
        mcs.ensure_seeded(seed.as_deref());
        mcs.execute_message_count(is_initial != 0, cd_buf);
    });
    0
}
