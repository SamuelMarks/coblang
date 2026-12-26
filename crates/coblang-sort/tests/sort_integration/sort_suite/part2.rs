//! Split test slice `part2` for `sort_suite`.

use super::*;

/// Verifies `MERGE` sessions across multiple pre-sorted streams (including empty streams and ISO `USING` tie precedence).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn merge_session_multi_stream_tie_precedence_and_empty_runs() -> Result<()> {
    let dir = make_scratch_dir("merge")?;
    let cmp = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let cfg = SortSessionConfig::new(RecordLengthBounds::fixed(4)?).with_spill_dir(dir.clone());

    // Empty MERGE session (zero runs) transitions cleanly and yields None.
    let mut empty_merge = SortSession::new_merge(cmp.clone(), cfg.clone());
    assert_eq!(empty_merge.state(), SortSessionState::AcceptingMergeRuns);
    assert!(empty_merge.release(b"AA01").is_err());
    assert!(empty_merge.push_merge_record(b"AA01").is_err());
    empty_merge.finish_input()?;
    assert_eq!(empty_merge.return_next()?, None);

    // 5-stream MERGE (4 non-empty + 1 empty, exercising 3+ node heap sift-down left vs right child + USING file precedence).
    let mut merge = SortSession::new_merge(cmp, cfg);
    // Stream 0 via streaming begin_merge_run + push_merge_record (left open for next begin_merge_run to flush!).
    merge.begin_merge_run()?;
    assert!(merge.push_merge_record(b"X").is_err());
    merge.push_merge_record(b"BBf0")?;
    merge.push_merge_record(b"FFf0")?;
    // Stream 1: empty run!
    merge.begin_merge_run()?;
    // Stream 2: batch add_merge_run.
    merge.add_merge_run(&[b"AAf2".to_vec(), b"DDf2".to_vec(), b"GGf2".to_vec()])?;
    // Stream 3: batch add_merge_run (smaller head than stream 0/4 so right child < left child is exercised!).
    merge.add_merge_run(&[b"BBf3".to_vec(), b"CCf3".to_vec()])?;
    // Stream 4: open trailing streaming run flushed by finish_input.
    merge.begin_merge_run()?;
    merge.push_merge_record(b"AAf4")?;
    merge.push_merge_record(b"BBf4")?;
    merge.push_merge_record(b"EEf4")?;

    merge.finish_input()?;
    assert!(merge.begin_merge_run().is_err());
    let merged = merge.collect_remaining()?;
    assert_eq!(
        merged,
        vec![
            b"AAf2".to_vec(),
            b"AAf4".to_vec(),
            b"BBf0".to_vec(),
            b"BBf3".to_vec(),
            b"BBf4".to_vec(),
            b"CCf3".to_vec(),
            b"DDf2".to_vec(),
            b"EEf4".to_vec(),
            b"FFf0".to_vec(),
            b"GGf2".to_vec(),
        ]
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises 4-way and 6-way non-empty merges so `MergeHeap::pop_min` covers both `right_smaller` and interior `break` branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn merge_heap_sift_down_right_child_and_interior_stop() -> Result<()> {
    let dir = make_scratch_dir("heap-sift")?;
    let cmp = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let cfg = SortSessionConfig::new(RecordLengthBounds::fixed(4)?).with_spill_dir(dir.clone());

    let mut merge_right = SortSession::new_merge(cmp.clone(), cfg.clone());
    for rec in [b"DDf0", b"AAf1", b"BBf2", b"EEf3"] {
        merge_right.add_merge_run(&[rec.to_vec()])?;
    }
    merge_right.finish_input()?;
    assert_eq!(
        merge_right.collect_remaining()?,
        vec![
            b"AAf1".to_vec(),
            b"BBf2".to_vec(),
            b"DDf0".to_vec(),
            b"EEf3".to_vec(),
        ]
    );

    // 6-stream merge ["AAf0", "BBf1", "CCf2", "FFf3", "GGf4", "EEf5"]:
    // Popping "AAf0" moves "EEf5" (from subtree 2) to root, swaps with "BBf1" (idx 1),
    // and stops above idx 1's children ("FFf3", "GGf4") because "EEf5" < "FFf3".
    let mut merge_six = SortSession::new_merge(cmp, cfg);
    for rec in [b"AAf0", b"BBf1", b"CCf2", b"FFf3", b"GGf4", b"EEf5"] {
        merge_six.add_merge_run(&[rec.to_vec()])?;
    }
    merge_six.finish_input()?;
    assert_eq!(
        merge_six.collect_remaining()?,
        vec![
            b"AAf0".to_vec(),
            b"BBf1".to_vec(),
            b"CCf2".to_vec(),
            b"EEf5".to_vec(),
            b"FFf3".to_vec(),
            b"GGf4".to_vec(),
        ]
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies deterministic directory-creation and spill-file write error handling in `SortSession`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn spill_directory_and_write_fault_detection() -> Result<()> {
    let dir = make_scratch_dir("write-faults")?;
    let cmp = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let bounds = RecordLengthBounds::try_new(4, 8)?;

    let blocker_file = dir.join("not_a_directory");
    fs::write(&blocker_file, b"file")?;
    let bad_dir_cfg = SortSessionConfig::new(bounds)
        .with_memory_limit(SortMemoryLimit::try_new(4)?)
        .with_spill_dir(blocker_file);

    let mut s_dir_err = SortSession::new_sort(cmp.clone(), bad_dir_cfg.clone());
    s_dir_err.release(b"AAAA")?;
    assert!(s_dir_err.release(b"BBBB").is_err());

    let mut m_dir_err = SortSession::new_merge(cmp.clone(), bad_dir_cfg);
    assert!(m_dir_err.add_merge_run(&[b"AAAA".to_vec()]).is_err());

    let ok_cfg = SortSessionConfig::new(bounds)
        .with_memory_limit(SortMemoryLimit::try_new(4)?)
        .with_spill_dir(dir.clone());

    let mut m_write_err = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
    fs::create_dir_all(m_write_err.next_spill_file_path())?;
    m_write_err.begin_merge_run()?;
    m_write_err.push_merge_record(b"AAAA")?;
    assert!(m_write_err.begin_merge_run().is_err());

    let mut m_fin_err = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
    fs::create_dir_all(m_fin_err.next_spill_file_path())?;
    m_fin_err.begin_merge_run()?;
    m_fin_err.push_merge_record(b"AAAA")?;
    assert!(m_fin_err.finish_input().is_err());

    let mut s_fin_err = SortSession::new_sort(cmp, ok_cfg);
    s_fin_err.release(b"BBBB")?;
    s_fin_err.release(b"AAAA")?;
    fs::create_dir_all(s_fin_err.next_spill_file_path())?;
    assert!(s_fin_err.finish_input().is_err());

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies missing-file, bad-magic, out-of-bounds length, truncated-frame, and compaction read fault detection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn spill_corrupt_frame_and_compaction_fault_detection() -> Result<()> {
    let dir = make_scratch_dir("read-faults")?;
    let cmp = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let bounds = RecordLengthBounds::try_new(4, 8)?;
    let ok_cfg = SortSessionConfig::new(bounds)
        .with_memory_limit(SortMemoryLimit::try_new(4)?)
        .with_spill_dir(dir.clone());

    let mut s_missing = SortSession::new_sort(cmp.clone(), ok_cfg.clone());
    let run0_missing = s_missing.next_spill_file_path();
    s_missing.release(b"BBBB")?;
    s_missing.release(b"AAAA")?;
    fs::remove_file(&run0_missing)?;
    assert!(s_missing.finish_input().is_err());

    let mut m_missing = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
    let m_run0 = m_missing.next_spill_file_path();
    m_missing.add_merge_run(&[b"AAAA".to_vec()])?;
    fs::remove_file(&m_run0)?;
    assert!(m_missing.finish_input().is_err());

    for corrupt_payload in [
        b"COB".to_vec(),
        b"BADMAGIC".to_vec(),
        b"COBSRUN1\x01".to_vec(),
        [&b"COBSRUN1"[..], &2_u32.to_le_bytes()].concat(),
        [&b"COBSRUN1"[..], &20_u32.to_le_bytes()].concat(),
        [&b"COBSRUN1"[..], &4_u32.to_le_bytes(), b"AA"].concat(),
    ] {
        let mut m_corrupt = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
        let p_corrupt = m_corrupt.next_spill_file_path();
        m_corrupt.add_merge_run(&[b"AAAA".to_vec()])?;
        fs::write(&p_corrupt, corrupt_payload)?;
        assert!(m_corrupt.finish_input().is_err());
    }

    let mut bad_second_frame = Vec::from(&b"COBSRUN1"[..]);
    bad_second_frame.extend_from_slice(&4_u32.to_le_bytes());
    bad_second_frame.extend_from_slice(b"AAAA");
    bad_second_frame.extend_from_slice(&4_u32.to_le_bytes());
    bad_second_frame.extend_from_slice(b"B");

    let mut m_trunc2 = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
    let p_trunc2 = m_trunc2.next_spill_file_path();
    m_trunc2.add_merge_run(&[b"AAAA".to_vec()])?;
    fs::write(&p_trunc2, &bad_second_frame)?;
    m_trunc2.finish_input()?;
    assert!(m_trunc2.collect_remaining().is_err());

    let compact_cfg = ok_cfg.with_max_merge_fan_in(2)?;
    let mut m_comp_open_err = SortSession::new_merge(cmp.clone(), compact_cfg.clone());
    let missing_first_run = m_comp_open_err.next_spill_file_path();
    m_comp_open_err.add_merge_run(&[b"AAAA".to_vec()])?;
    m_comp_open_err.add_merge_run(&[b"BBBB".to_vec()])?;
    m_comp_open_err.add_merge_run(&[b"CCCC".to_vec()])?;
    fs::remove_file(&missing_first_run)?;
    assert!(m_comp_open_err.finish_input().is_err());

    let mut m_comp_next_err = SortSession::new_merge(cmp, compact_cfg);
    let corrupt_second_rec_run = m_comp_next_err.next_spill_file_path();
    m_comp_next_err.add_merge_run(&[b"AAAA".to_vec()])?;
    m_comp_next_err.add_merge_run(&[b"BBBB".to_vec()])?;
    m_comp_next_err.add_merge_run(&[b"CCCC".to_vec()])?;
    fs::write(&corrupt_second_rec_run, &bad_second_frame)?;
    assert!(m_comp_next_err.finish_input().is_err());

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `PrimaryKeyFastPrefix`, `ArenaRecordEntry`, `RecordArena` growth/reservation, and `Arbitrary` vs `InOrder` ties.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn record_arena_and_primary_key_fast_prefix_cover_all_branches() -> Result<()> {
    assert_eq!(size_of::<ArenaRecordEntry>(), 20);
    let e_valid =
        ArenaRecordEntry::new(10, 32, 7, FastPrefixValidity::Valid, 0x0102_0304_0506_0708);
    assert_eq!(e_valid.byte_len(), 32);
    assert_eq!(e_valid.prefix_validity(), FastPrefixValidity::Valid);
    assert_eq!(e_valid.key_prefix_be(), 0x0102_0304_0506_0708);
    let e_fb = ArenaRecordEntry::new(0, 16, 1, FastPrefixValidity::Fallback, 0);
    assert_eq!(e_fb.prefix_validity(), FastPrefixValidity::Fallback);

    // RecordArena reserve_exact (initial vs smaller no-op) + dynamic >64 KiB payload & >2048 entries step growth.
    let mut arena = RecordArena::new();
    arena.reserve_exact(128, 8);
    arena.reserve_exact(64, 4);
    arena.clear();

    let mut step_arena = RecordArena::new();
    let alpha_fp = PrimaryKeyFastPrefix::NativeAlphanumeric {
        offset: 0,
        length: 4,
        space_byte: b' ',
        direction: KeyDirection::Ascending,
        exhaustive: true,
    };
    let chunk36 = [b'M'; 36];
    for _ in 0..2050 {
        step_arena.push_record(&chunk36, alpha_fp);
    }
    assert_eq!(step_arena.len(), 2050);
    assert_eq!(step_arena.payload_len(), 2050 * 36);

    exercise_fast_prefix_zoned_unsupported_and_ties()
}

/// Covers `try_decode_packed_i64` and `try_decode_binary_ord_u64` across all layouts and malformed inputs.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_fast_packed_and_binary_decoders_cover_all_branches() -> Result<()> {
    use coblang_sort::{PackedPrefixWidth, try_decode_binary_ord_u64, try_decode_packed_i64};

    assert_eq!(PackedPrefixWidth::FourBytes.byte_len(), 4);
    assert_eq!(PackedPrefixWidth::EightBytes.byte_len(), 8);

    // COMP-6 odd (3 digits -> 2 bytes, skip_first_hi=true) & even (4 digits -> 2 bytes, skip_first_hi=false).
    let c6_odd = PackedLayout {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp6Unsigned,
    };
    let c6_even = PackedLayout {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp6Unsigned,
    };
    assert_eq!(try_decode_packed_i64(&[0x01], c6_odd), None);
    assert_eq!(try_decode_packed_i64(&[0xA1, 0x23], c6_odd), None);
    assert_eq!(try_decode_packed_i64(&[0x1A, 0x23], c6_odd), None);
    assert_eq!(try_decode_packed_i64(&[0x91, 0x23], c6_odd), Some(123));
    assert_eq!(try_decode_packed_i64(&[0x12, 0x34], c6_even), Some(1234));

    // COMP-3 1-digit (`idx == last_idx == 0`), even-digit (`skip_first_hi`), signed `-0` & negative, unsigned, and invalid nibbles.
    let c3_d1 = PackedLayout {
        digits: DigitCount::try_new(1)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp3Signed,
    };
    let c3_d2_even = PackedLayout {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp3Signed,
    };
    let c3_d3_odd = PackedLayout {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp3Unsigned,
    };
    assert_eq!(try_decode_packed_i64(&[0x5D], c3_d1), Some(-5));
    assert_eq!(try_decode_packed_i64(&[0x0D], c3_d1), Some(0));
    assert_eq!(try_decode_packed_i64(&[0xAD], c3_d1), None);
    assert_eq!(try_decode_packed_i64(&[0x59], c3_d1), None);
    assert_eq!(try_decode_packed_i64(&[0x94, 0x2B], c3_d2_even), Some(-42));
    assert_eq!(try_decode_packed_i64(&[0xA4, 0x2C], c3_d2_even), None);
    assert_eq!(try_decode_packed_i64(&[0x0A, 0x2C], c3_d2_even), None);
    assert_eq!(try_decode_packed_i64(&[0x12, 0x3D], c3_d3_odd), Some(123));

    // Binary LE/BE, Signed/Unsigned, negative/positive, and wrong length.
    for (order, sign) in [
        (BinaryByteOrder::NativeEndian, BinarySignMode::Signed),
        (BinaryByteOrder::BigEndian, BinarySignMode::Signed),
        (BinaryByteOrder::BigEndian, BinarySignMode::Unsigned),
    ] {
        let bl = BinaryLayout {
            byte_width: 2,
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign,
            byte_order: order,
            trunc: BinaryTruncMode::FullBinaryRange,
        };
        assert_eq!(try_decode_binary_ord_u64(&[0x01], bl), None);
        let neg = try_decode_binary_ord_u64(&[0xFF, 0xFE], bl);
        let pos = try_decode_binary_ord_u64(&[0x00, 0x05], bl);
        assert!(neg.is_some() && pos.is_some());
    }
    Ok(())
}

/// Covers 128-bit `CompositeKeyFastPrefix` compilation, extraction, `secondary_prefixes` growth, and fallback paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_composite_multikey_prefix_and_arena_sorting() -> Result<()> {
    use coblang_sort::CompositeKeyFastPrefix;

    let empty_cp = CompositeKeyFastPrefix::compile(&[], &AlphabetTable::native_ascii());
    assert!(!empty_cp.is_enabled());
    assert!(!empty_cp.is_exhaustive());
    assert_eq!(
        empty_cp.extract(b"ABCD", &AlphabetTable::native_ascii()),
        (FastPrefixValidity::Fallback, 0, 0)
    );

    // Unsupported primary (`FloatLong`), truncated Alphanumeric (`>16` bytes), and `rem` overflow on Packed/Binary/Zoned.
    let fl_key = SortKeySpec::try_new(0, 8, KeyDirection::Ascending, SortKeyType::FloatLong)?;
    assert!(
        !CompositeKeyFastPrefix::compile(&[fl_key], &AlphabetTable::native_ascii()).is_enabled()
    );
    let a20_key = SortKeySpec::try_new(
        0,
        20,
        KeyDirection::Descending,
        SortKeyType::alphanumeric_ascii(),
    )?;
    let a14_key = SortKeySpec::try_new(
        0,
        14,
        KeyDirection::Ascending,
        SortKeyType::alphanumeric_ascii(),
    )?;
    let p4_layout = PackedLayout {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp3Signed,
    };
    let p11_layout = PackedLayout {
        digits: DigitCount::try_new(11)?,
        scale: ScaleFactor::try_new(2)?,
        kind: PackedKind::Comp3Signed,
    };
    let b4_layout = BinaryLayout {
        byte_width: 4,
        digits: DigitCount::try_new(8)?,
        scale: ScaleFactor::ZERO,
        sign: BinarySignMode::Unsigned,
        byte_order: BinaryByteOrder::BigEndian,
        trunc: BinaryTruncMode::FullBinaryRange,
    };
    let z4_layout = ZonedLayout {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: SignPlacement::Unsigned,
        dialect: OverpunchDialect::AsciiGnu,
        blank_zero: BlankZeroMode::RetainZero,
    };
    let z12_layout = ZonedLayout {
        digits: DigitCount::try_new(12)?,
        ..z4_layout
    };
    let p4_key = SortKeySpec::try_new(
        14,
        3,
        KeyDirection::Ascending,
        SortKeyType::Packed(p4_layout),
    )?;
    let b4_key = SortKeySpec::try_new(
        14,
        4,
        KeyDirection::Descending,
        SortKeyType::Binary(b4_layout),
    )?;
    let z4_key = SortKeySpec::try_new(
        14,
        4,
        KeyDirection::Descending,
        SortKeyType::Zoned(z4_layout),
    )?;
    let z12_key = SortKeySpec::try_new(
        0,
        12,
        KeyDirection::Ascending,
        SortKeyType::Zoned(z12_layout),
    )?;

    for tail_k in [p4_key, b4_key, z4_key] {
        let cp =
            CompositeKeyFastPrefix::compile(&[a14_key, tail_k], &AlphabetTable::ebcdic_cp037());
        assert!(!cp.is_exhaustive());
        assert_eq!(cp.first_uncovered_key(), 1);
    }
    let cp_trunc = CompositeKeyFastPrefix::compile(&[a20_key], &AlphabetTable::ebcdic_cp037());
    assert!(cp_trunc.uses_low_word() && !cp_trunc.is_exhaustive());
    assert_eq!(
        cp_trunc.extract(b"ABCD", &AlphabetTable::ebcdic_cp037()).0,
        FastPrefixValidity::Valid
    );
    let _ignored =
        CompositeKeyFastPrefix::compile(&[z12_key, a14_key], &AlphabetTable::native_ascii());
    exercise_uncompiled_wide_and_signed_keys(z4_layout)?;
    exercise_composite_3key_sort_and_growth(p4_layout, p11_layout, b4_layout, z4_layout)
}
