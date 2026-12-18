//! Audited clean-room C-ABI entrypoints for Milestone M16 (`SORT`, `MERGE`, `RELEASE`, `RETURN`, and `SORT-RETURN`).

use std::cell::RefCell;

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{
    BinaryByteOrder, BinaryLayout, BinarySignMode, BinaryTruncMode, BlankZeroMode,
    OverpunchDialect, PackedKind, PackedLayout, SignPlacement, ZonedLayout,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, FloatBinaryWidth, FloatDecimalWidth,
    HirSortDirection, HirType, NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_pic::MoveFieldDesc;
use coblang_rt_core::desc_codec::{DecodedTableSortPlan, decode_table_sort_plan};
use coblang_sort::{
    AlphabetTable, DuplicatesOrder, KeyDirection, RecordLengthBounds, SortComparator, SortKeySpec,
    SortKeyType, SortMemoryLimit, SortReturnStatus, SortSession, SortSessionConfig,
    SortSessionState,
};

use crate::field_abi::read_raw_slice;

/// Bit flag on `coblang_rt_sort_begin` selecting `MERGE` instead of `SORT`.
pub const SORT_FLAG_IS_MERGE: i32 = 1 << 0;

/// Bit flag on `coblang_rt_sort_begin` enabling `WITH DUPLICATES IN ORDER`.
pub const SORT_FLAG_DUPLICATES_IN_ORDER: i32 = 1 << 1;

/// Return sentinel from `coblang_rt_sort_return` indicating normal `AT END` exhaustion.
pub const SORT_RETURN_AT_END: i64 = -1;

/// Return sentinel from `coblang_rt_sort_return` indicating `SORT-RETURN = 16` abort/failure.
pub const SORT_RETURN_ABORTED: i64 = -2;

/// Executes `f` with exclusive access to the thread's active `SORT` / `MERGE` session stack.
///
/// # Arguments
///
/// * `f` - Closure mutating the active `SORT` / `MERGE` session stack.
fn with_sort_sessions_mut<R>(f: impl FnOnce(&mut Vec<SortSession>) -> R) -> R {
    thread_local! {
        /// Per-thread stack of active `SORT` / `MERGE` sessions for the COBOL run unit.
        static ACTIVE_SORT_SESSIONS: RefCell<Vec<SortSession>> =
            const { RefCell::new(Vec::new()) };
    }
    ACTIVE_SORT_SESSIONS.with(|cell| f(&mut cell.borrow_mut()))
}

/// Aborts and drops all active `SORT` / `MERGE` sessions on `STOP RUN` or `cob_tidy`.
pub fn reset_all_sort_sessions() {
    with_sort_sessions_mut(|stack| {
        for sess in stack.iter_mut() {
            sess.abort();
        }
        stack.clear();
    });
}

/// Opens a new `SORT` or `MERGE` session and pushes it onto the active session stack.
///
/// # Arguments
///
/// * `plan_ptr` - Pointer to serialized [`DecodedTableSortPlan`] bytes.
/// * `plan_len` - Byte length of `plan_ptr`.
/// * `min_rec_len` - Minimum `SD` record byte length (`>= 1`).
/// * `max_rec_len` - Maximum `SD` record byte length (`>= min_rec_len`).
/// * `flags` - Bitmask of [`SORT_FLAG_IS_MERGE`] and [`SORT_FLAG_DUPLICATES_IN_ORDER`].
///
/// # Returns
///
/// `0` on success (`SORT-RETURN = 0`), or `16` on invalid plan / configuration failure.
///
/// # Safety
///
/// When `plan_len > 0` and `!plan_ptr.is_null()`, `plan_ptr` must point to `plan_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint for COBOL `SORT`/`MERGE` session setup."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_sort_begin(
    plan_ptr: *const u8,
    plan_len: usize,
    min_rec_len: usize,
    max_rec_len: usize,
    flags: i32,
) -> i32 {
    // SAFETY: Caller guarantees `plan_ptr[0..plan_len]` is readable when non-null.
    let Ok(plan_bytes) =
        (unsafe { read_raw_slice(plan_ptr, plan_len, "coblang_rt_sort_begin", "plan_ptr") })
    else {
        return 16;
    };
    let Ok(sess) = build_session_from_plan(plan_bytes, min_rec_len, max_rec_len, flags) else {
        return 16;
    };
    with_sort_sessions_mut(|stack| stack.push(sess));
    0
}

/// Starts a new pre-sorted `USING` input run on the active `MERGE` session.
///
/// # Returns
///
/// `0` on success, or `16` if no active `MERGE` session exists orspill flush fails.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_sort_begin_merge_stream() -> i32 {
    with_sort_sessions_mut(|stack| {
        let Some(sess) = stack.last_mut() else {
            return 16;
        };
        if sess.begin_merge_run().is_ok() {
            0
        } else {
            sess.abort();
            16
        }
    })
}

/// Releases one record (`RELEASE` or `USING` pump) into the active `SORT` or `MERGE` session.
///
/// # Arguments
///
/// * `rec_ptr` - Pointer to record payload bytes.
/// * `rec_len` - Record byte length.
/// * `sort_return_val` - Current COBOL `SORT-RETURN` special register value (`16` triggers early abort).
///
/// # Returns
///
/// `0` on success, or `16` if aborted via `SORT-RETURN` or record/spill error.
///
/// # Safety
///
/// When `rec_len > 0` and `!rec_ptr.is_null()`, `rec_ptr` must point to `rec_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint for COBOL `RELEASE` and `SORT`/`MERGE` `USING` ingestion."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_sort_release(
    rec_ptr: *const u8,
    rec_len: usize,
    sort_return_val: i64,
) -> i32 {
    // SAFETY: Caller guarantees `rec_ptr[0..rec_len]` is readable when non-null.
    let Ok(raw_rec) =
        (unsafe { read_raw_slice(rec_ptr, rec_len, "coblang_rt_sort_release", "rec_ptr") })
    else {
        return 16;
    };
    with_sort_sessions_mut(|stack| {
        let Some(sess) = stack.last_mut() else {
            return 16;
        };
        if sort_return_val != 0 {
            sess.set_sort_return(SortReturnStatus::Failed16);
            return 16;
        }
        release_slice_into_session(sess, raw_rec)
    })
}

/// Clamps or space-pads `raw_rec` to `sess`'s [`RecordLengthBounds`] and appends it into `sess`,
/// avoiding per-record heap allocations whenever `raw_rec.len() >= min_bytes`.
///
/// # Arguments
///
/// * `sess` - Active [`SortSession`].
/// * `raw_rec` - Source record slice.
pub(crate) fn release_slice_into_session(sess: &mut SortSession, raw_rec: &[u8]) -> i32 {
    let bounds = sess.config().record_bounds();
    let res = if raw_rec.len() < bounds.min_bytes() {
        let mut padded = vec![b' '; bounds.min_bytes()];
        let _ignored = padded
            .get_mut(..raw_rec.len())
            .map(|dst| dst.copy_from_slice(raw_rec));
        dispatch_session_ingest(sess, &padded)
    } else {
        let clamped_len = raw_rec.len().min(bounds.max_bytes());
        let slice = raw_rec.get(..clamped_len).unwrap_or(raw_rec);
        dispatch_session_ingest(sess, slice)
    };
    if res.is_ok() {
        0
    } else {
        sess.abort();
        16
    }
}

/// Dispatches a normalized record slice to `sess.release` or `sess.push_merge_record`.
///
/// # Arguments
///
/// * `sess` - Active [`SortSession`].
/// * `slice` - Bounds-validated record slice.
///
/// # Errors
///
/// Returns `CoblangError::SortMerge` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn dispatch_session_ingest(sess: &mut SortSession, slice: &[u8]) -> Result<()> {
    match sess.state() {
        SortSessionState::AcceptingInput => sess.release(slice),
        SortSessionState::AcceptingMergeRuns => sess.push_merge_record(slice),
        SortSessionState::ReturningOutput
        | SortSessionState::Completed
        | SortSessionState::Aborted => Err(coblang_common::CoblangError::SortMerge {
            message: String::from("session is not accepting input records"),
        }),
    }
}

/// Completes input ingestion on the active `SORT`/`MERGE` session and prepares output retrieval.
///
/// # Arguments
///
/// * `sort_return_val` - Current COBOL `SORT-RETURN` special register value.
///
/// # Returns
///
/// `0` when ready to yield sorted records, or `16` if aborted or spill-merge failed.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_sort_finish_input(sort_return_val: i64) -> i32 {
    with_sort_sessions_mut(|stack| {
        let Some(sess) = stack.last_mut() else {
            return 16;
        };
        if sort_return_val != 0 {
            sess.set_sort_return(SortReturnStatus::Failed16);
            return 16;
        }
        if sess.finish_input().is_ok() {
            0
        } else {
            sess.abort();
            16
        }
    })
}

/// Retrieves the next sorted/merged record into `rec_ptr[0..max_len]` (`RETURN` verb or `GIVING` pump).
///
/// # Arguments
///
/// * `rec_ptr` - Destination `SD` / `FD` record buffer pointer.
/// * `max_len` - Capacity of `rec_ptr` in bytes.
/// * `pad_byte` - Trailing pad byte (`0x20` ASCII space by default) when returned record is shorter than `max_len`.
/// * `sort_return_val` - Current COBOL `SORT-RETURN` special register value.
///
/// # Returns
///
/// Non-negative actual record byte length (`>= 0`) when a record is returned,
/// [`SORT_RETURN_AT_END`] (`-1`) at end-of-stream, or [`SORT_RETURN_ABORTED`] (`-2`) on abort/error.
///
/// # Safety
///
/// When `max_len > 0`, `rec_ptr` must be non-null and point to `max_len` writable bytes.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint writing sorted record bytes into caller buffer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_sort_return(
    rec_ptr: *mut u8,
    max_len: usize,
    pad_byte: i32,
    sort_return_val: i64,
) -> i64 {
    if max_len > 0 && rec_ptr.is_null() {
        return SORT_RETURN_ABORTED;
    }
    with_sort_sessions_mut(|stack| {
        let Some(sess) = stack.last_mut() else {
            return SORT_RETURN_ABORTED;
        };
        if sort_return_val != 0 {
            sess.set_sort_return(SortReturnStatus::Failed16);
            return SORT_RETURN_ABORTED;
        }
        match sess.return_next_with(|rec| {
            if max_len > 0 {
                // SAFETY: Verified `rec_ptr` is non-null for `max_len > 0`.
                let dst = unsafe { core::slice::from_raw_parts_mut(rec_ptr, max_len) };
                let fill = u8::try_from(pad_byte & 0xFF).unwrap_or(b' ');
                let copy_n = rec.len().min(max_len);
                let _ignored = dst
                    .get_mut(..copy_n)
                    .zip(rec.get(..copy_n))
                    .map(|(d, s)| d.copy_from_slice(s));
                let _ignored = dst.get_mut(copy_n..).map(|tail| tail.fill(fill));
            }
            i64::try_from(rec.len()).unwrap_or(0)
        }) {
            Ok(Some(len_i64)) => len_i64,
            Ok(None) => SORT_RETURN_AT_END,
            Err(_) => {
                sess.abort();
                SORT_RETURN_ABORTED
            }
        }
    })
}

/// Closes and pops the active `SORT` / `MERGE` session, returning the final `SORT-RETURN` (`0` or `16`).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_sort_end() -> i32 {
    with_sort_sessions_mut(|stack| {
        let Some(mut sess) = stack.pop() else {
            return 16;
        };
        let code = sess.sort_return().as_code();
        sess.close();
        code
    })
}

/// Bulk-pumps all records from an already-open `USING` file connector into the active `SORT`/`MERGE` session.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer for the open `USING` connector.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `fd_ptr` - Mutable `FD` record buffer pointer.
/// * `fd_max_len` - Byte capacity of `fd_ptr`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` destination pointer (or null).
/// * `sort_return_val` - Current COBOL `SORT-RETURN` special register value (`!= 0` aborts immediately).
///
/// # Returns
///
/// `0` on normal completion, `16` on `SORT-RETURN` abort/error, or `-1` on fatal unhandled file I/O error.
///
/// # Safety
///
/// Non-null `spec_ptr`, `fd_ptr`, and `status_ptr` must be valid for `spec_len`, `fd_max_len`, and `2` bytes respectively.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI bulk `SORT`/`MERGE` `USING` pump entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_sort_pump_using_connector(
    spec_ptr: *const u8,
    spec_len: usize,
    fd_ptr: *mut u8,
    fd_max_len: usize,
    status_ptr: *mut u8,
    sort_return_val: i64,
) -> i32 {
    if fd_max_len > 0 && fd_ptr.is_null() {
        return 16;
    }
    // SAFETY: Caller guarantees `spec_ptr[0..spec_len]` is readable when non-null.
    let Ok(spec_bytes) = (unsafe {
        read_raw_slice(
            spec_ptr,
            spec_len,
            "coblang_rt_sort_pump_using_connector",
            "spec_ptr",
        )
    }) else {
        return 16;
    };
    let rec_buf = if fd_max_len > 0 {
        // SAFETY: Verified non-null `fd_ptr` for `fd_max_len` writable bytes above.
        unsafe { core::slice::from_raw_parts_mut(fd_ptr, fd_max_len) }
    } else {
        &mut []
    };
    with_sort_sessions_mut(|stack| {
        let Some(sess) = stack.last_mut() else {
            return 16;
        };
        if sort_return_val != 0 {
            sess.set_sort_return(SortReturnStatus::Failed16);
            return 16;
        }
        // SAFETY: Validated `spec_bytes`, `rec_buf`, and caller `status_ptr` contract.
        unsafe {
            crate::fileio_abi::pump_open_connector_into_sort(spec_bytes, rec_buf, status_ptr, sess)
        }
    })
}

/// Bulk-drains all sorted/merged records from the active `SORT`/`MERGE` session into an open `GIVING` file connector.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized `FileConnectorWireSpec` pointer for the open `GIVING` connector.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `sd_ptr` - Mutable `SD` record area pointer.
/// * `sd_max_len` - Byte capacity of `sd_ptr`.
/// * `sd_pad_byte` - `SD` trailing pad byte (`0x20` ASCII space by default).
/// * `fd_ptr` - Mutable `FD` record area pointer (may alias `sd_ptr` under `SAME RECORD AREA`).
/// * `fd_min_len` - Minimum `FD` record byte length (`>= 1`).
/// * `fd_max_len` - Maximum `FD` record byte length (`>= fd_min_len`).
/// * `is_varying` - Non-zero when the `GIVING` file uses `RECORD IS VARYING`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` destination pointer (or null).
/// * `sort_return_val` - Current COBOL `SORT-RETURN` special register value (`!= 0` aborts immediately).
///
/// # Returns
///
/// `0` on normal completion, `16` on `SORT-RETURN` abort/error, or `-1` on fatal unhandled file I/O error.
///
/// # Safety
///
/// Non-null `spec_ptr`, `sd_ptr`, `fd_ptr`, and `status_ptr` must be valid for their respective byte lengths.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI bulk `SORT`/`MERGE` `GIVING` drain entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_sort_drain_giving_connector(
    spec_ptr: *const u8,
    spec_len: usize,
    sd_ptr: *mut u8,
    sd_max_len: usize,
    sd_pad_byte: i32,
    fd_ptr: *mut u8,
    fd_min_len: usize,
    fd_max_len: usize,
    is_varying: i32,
    status_ptr: *mut u8,
    sort_return_val: i64,
) -> i32 {
    if (sd_max_len > 0 && sd_ptr.is_null()) || fd_max_len == 0 || fd_ptr.is_null() {
        return 16;
    }
    // SAFETY: Caller guarantees `spec_ptr[0..spec_len]` is readable when non-null.
    let Ok(spec_bytes) = (unsafe {
        read_raw_slice(
            spec_ptr,
            spec_len,
            "coblang_rt_sort_drain_giving_connector",
            "spec_ptr",
        )
    }) else {
        return 16;
    };
    let drain = crate::fileio_abi::BulkGivingDrainSpec {
        sd_ptr,
        sd_max_len,
        sd_pad_byte: u8::try_from(sd_pad_byte & 0xFF).unwrap_or(b' '),
        fd_ptr,
        fd_min_len: fd_min_len.max(1),
        fd_max_len: fd_max_len.max(fd_min_len.max(1)),
        is_varying: is_varying != 0,
        status_ptr,
    };
    with_sort_sessions_mut(|stack| {
        let Some(sess) = stack.last_mut() else {
            return 16;
        };
        if sort_return_val != 0 {
            sess.set_sort_return(SortReturnStatus::Failed16);
            return 16;
        }
        // SAFETY: Validated non-null `sd_ptr`/`fd_ptr` and caller `status_ptr` contract.
        unsafe { crate::fileio_abi::drain_sort_into_open_connector(spec_bytes, &drain, sess) }
    })
}

/// Decodes `plan_bytes` and constructs a configured [`SortSession`].
///
/// # Arguments
///
/// * `plan_bytes` - Binary [`DecodedTableSortPlan`] slice.
/// * `min_rec_len` - Minimum `SD` record length.
/// * `max_rec_len` - Maximum `SD` record length.
/// * `flags` - `SORT_FLAG_*` bitmask.
///
/// # Errors
///
/// Returns `CoblangError` if `decode_table_sort_plan`, `try_new` or a downstream fallible operation fails.
fn build_session_from_plan(
    plan_bytes: &[u8],
    min_rec_len: usize,
    max_rec_len: usize,
    flags: i32,
) -> Result<SortSession> {
    let decoded: DecodedTableSortPlan = decode_table_sort_plan(plan_bytes)?;
    let eff_min = min_rec_len.max(1);
    let eff_max = max_rec_len.max(eff_min).max(decoded.stride.max(1) as usize);
    let bounds = RecordLengthBounds::try_new(eff_min, eff_max)?;

    let alphabet = decoded
        .collating_ranks
        .map_or_else(AlphabetTable::native_ascii, AlphabetTable::from_ranks);
    let duplicates = if (flags & SORT_FLAG_DUPLICATES_IN_ORDER) != 0 {
        DuplicatesOrder::InOrder
    } else {
        DuplicatesOrder::Arbitrary
    };

    let mut key_specs = Vec::with_capacity(decoded.keys.len().max(1));
    if decoded.keys.is_empty() {
        key_specs.extend(SortKeySpec::try_new(
            0,
            eff_min,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        ));
    } else {
        for k in &decoded.keys {
            let dir = match k.direction {
                HirSortDirection::Ascending => KeyDirection::Ascending,
                HirSortDirection::Descending => KeyDirection::Descending,
            };
            let klen = k.byte_len as usize;
            let kty = map_desc_to_sort_key_type(&k.spec.desc, klen);
            key_specs.push(SortKeySpec::try_new(k.rel_offset as usize, klen, dir, kty)?);
        }
    }

    let mem_limit = SortMemoryLimit::from_env().unwrap_or(SortMemoryLimit::DEFAULT);
    let config = SortSessionConfig::new(bounds).with_memory_limit(mem_limit);
    SortComparator::try_new(key_specs, alphabet, duplicates).map(|comparator| {
        if (flags & SORT_FLAG_IS_MERGE) != 0 {
            SortSession::new_merge(comparator, config)
        } else {
            SortSession::new_sort(comparator, config)
        }
    })
}

/// Maps a runtime [`MoveFieldDesc`] to the exact [`SortKeyType`] used by [`SortComparator`].
///
/// # Arguments
///
/// * `desc` - Key field [`MoveFieldDesc`].
/// * `byte_len` - Declared key byte width.
fn map_desc_to_sort_key_type(desc: &MoveFieldDesc, byte_len: usize) -> SortKeyType {
    let space_byte = if desc.overpunch == OverpunchDialect::EbcdicIbm {
        0x40
    } else {
        b' '
    };
    match &desc.ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero,
        } => map_zoned_sort_key(
            *digits,
            *scale,
            *sign,
            *blank_zero,
            desc.overpunch,
            byte_len,
            space_byte,
        ),
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } => {
            let layout = PackedLayout {
                digits: *digits,
                scale: *scale,
                kind: match (unsigned_comp6, sign) {
                    (Comp6Mode::UnsignedComp6, _) => PackedKind::Comp6Unsigned,
                    (Comp6Mode::StandardComp3, Signedness::Signed) => PackedKind::Comp3Signed,
                    (Comp6Mode::StandardComp3, Signedness::Unsigned) => PackedKind::Comp3Unsigned,
                },
            };
            if layout.byte_len() == byte_len {
                SortKeyType::Packed(layout)
            } else {
                SortKeyType::Alphanumeric { space_byte }
            }
        }
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian,
            trunc,
        } if usize::from(*byte_width) == byte_len => SortKeyType::Binary(BinaryLayout {
            byte_width: *byte_width,
            digits: *digits,
            scale: *scale,
            sign: match sign {
                Signedness::Signed => BinarySignMode::Signed,
                Signedness::Unsigned => BinarySignMode::Unsigned,
            },
            byte_order: match endian {
                BinaryEndianness::BigEndian => BinaryByteOrder::BigEndian,
                BinaryEndianness::Native => BinaryByteOrder::NativeEndian,
            },
            trunc: match trunc {
                TruncationPolicy::TruncateToPic => BinaryTruncMode::TruncateToPic,
                TruncationPolicy::FullBinaryRange | TruncationPolicy::BinaryNoTrunc => {
                    BinaryTruncMode::FullBinaryRange
                }
            },
        }),
        HirType::Index if (1..=16).contains(&byte_len) => SortKeyType::Binary(BinaryLayout {
            byte_width: u8::try_from(byte_len).unwrap_or(4),
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: BinarySignMode::Signed,
            byte_order: BinaryByteOrder::NativeEndian,
            trunc: BinaryTruncMode::FullBinaryRange,
        }),
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        } if byte_len == 4 => SortKeyType::FloatShort,
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        } if byte_len == 8 => SortKeyType::FloatLong,
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        } if byte_len == 16 => SortKeyType::FloatExtended,
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        } if byte_len == 8 => SortKeyType::FloatDecimal16,
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        } if byte_len == 16 => SortKeyType::FloatDecimal34,
        HirType::National { .. } if byte_len.is_multiple_of(2) => SortKeyType::NationalUtf16Be,
        _ => SortKeyType::Alphanumeric { space_byte },
    }
}

/// Maps a zoned decimal HIR type to [`SortKeyType::Zoned`] (or `Alphanumeric` on width mismatch).
///
/// # Arguments
///
/// * `digits` - Declared digit count.
/// * `scale` - Declared scale factor.
/// * `sign` - Sign placement specification.
/// * `blank_zero` - `BLANK WHEN ZERO` policy.
/// * `dialect` - Overpunch dialect.
/// * `byte_len` - Declared field byte width.
/// * `space_byte` - Fallback alphanumeric padding byte.
const fn map_zoned_sort_key(
    digits: DigitCount,
    scale: ScaleFactor,
    sign: NumericSignSpec,
    blank_zero: BlankZeroSpec,
    dialect: OverpunchDialect,
    byte_len: usize,
    space_byte: u8,
) -> SortKeyType {
    let layout = ZonedLayout {
        digits,
        scale,
        sign: match sign {
            NumericSignSpec::Unsigned => SignPlacement::Unsigned,
            NumericSignSpec::EmbeddedLeading => SignPlacement::EmbeddedLeading,
            NumericSignSpec::EmbeddedTrailing => SignPlacement::EmbeddedTrailing,
            NumericSignSpec::SeparateLeading => SignPlacement::SeparateLeading,
            NumericSignSpec::SeparateTrailing => SignPlacement::SeparateTrailing,
        },
        dialect,
        blank_zero: match blank_zero {
            BlankZeroSpec::RetainZero => BlankZeroMode::RetainZero,
            BlankZeroSpec::BlankWhenZero => BlankZeroMode::BlankWhenZero,
        },
    };
    if layout.byte_len() == byte_len {
        SortKeyType::Zoned(layout)
    } else {
        SortKeyType::Alphanumeric { space_byte }
    }
}
