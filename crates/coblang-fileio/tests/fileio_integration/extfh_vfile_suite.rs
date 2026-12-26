//! Integration tests for `coblang_fileio::extfh` and `coblang_fileio::vfile`.
//!
//! Covers `ExtfhOp`, `DecodedFcd` (`FCD2`/`FCD3`), `parse_kdb_block` / `encode_kdb_block`,
//! `format_io_trace_entry`, and `VirtualFileRegistry`.

use coblang_common::{FileStatusKind, Result};
use coblang_fileio::{
    AccessMode, CloseDisposition, DecodedFcd, ExtfhOp, FCD_OPEN_CLOSED, FCD_OTHER_EXTERNAL_NAME,
    FCD_OTHER_OPTIONAL, FCD2_64_BYTE_LEN, FCD2_BYTE_LEN, FCD3_32_BYTE_LEN, FCD3_BYTE_LEN,
    FcdVersion, FileOptionality, FileOrganization, IoTraceEvent, IoTraceKeyInfo, KdbComponent,
    KdbKeyEntry, MAX_VFILE_BYTES, MAX_VFILE_HEAPS, OpenMode, StartRelation,
    VFILE_HEAP_OUT_OF_BOUNDS, VFILE_MAX_HEAPS_EXCEEDED, VFILE_OK, VFILE_OUT_OF_DATA_RANGE,
    VirtualFileRegistry, XFHFCD_CPY, XFHFCD3_CPY, active_target_fcd3_byte_len, encode_kdb_block,
    fcd3_pointer_slot_offset, format_io_trace_entry, parse_kdb_block, write_fcd3_pointer_slot,
};

/// Sets byte `val` at `idx` in `buf`.
///
/// # Arguments
///
/// * `buf` - Mutable byte slice.
/// * `idx` - Byte index.
/// * `val` - Byte value.
fn put_u8(buf: &mut [u8], idx: usize, val: u8) {
    if let Some(slot) = buf.get_mut(idx) {
        *slot = val;
    }
}

/// Writes big-endian `u16` `val` at `idx..idx+2` in `buf`.
///
/// # Arguments
///
/// * `buf` - Mutable byte slice.
/// * `idx` - Starting byte index.
/// * `val` - Big-endian 16-bit value.
fn put_be16(buf: &mut [u8], idx: usize, val: u16) {
    if let Some(dst) = buf.get_mut(idx..idx + 2) {
        dst.copy_from_slice(&val.to_be_bytes());
    }
}

/// Verifies `VirtualFileRegistry` open, write, read, close, exhaustion, and boundary errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn virtual_file_registry_lifecycle_bounds_and_exhaustion() -> Result<()> {
    let mut reg = VirtualFileRegistry::default();
    assert!(!XFHFCD_CPY.is_empty() && !XFHFCD3_CPY.is_empty());

    let mut tmp = [0_u8; 4];
    assert_eq!(reg.write_vfile(0, 0, b"abcd"), VFILE_HEAP_OUT_OF_BOUNDS);
    assert_eq!(reg.write_vfile(999, 0, b"abcd"), VFILE_HEAP_OUT_OF_BOUNDS);
    assert_eq!(reg.write_vfile(1, 0, b"abcd"), VFILE_HEAP_OUT_OF_BOUNDS);
    assert_eq!(reg.read_vfile(0, 0, &mut tmp), VFILE_HEAP_OUT_OF_BOUNDS);
    assert_eq!(reg.read_vfile(999, 0, &mut tmp), VFILE_HEAP_OUT_OF_BOUNDS);
    assert_eq!(reg.read_vfile(1, 0, &mut tmp), VFILE_HEAP_OUT_OF_BOUNDS);
    assert_eq!(reg.close_vfile(0), VFILE_HEAP_OUT_OF_BOUNDS);
    assert_eq!(reg.close_vfile(999), VFILE_HEAP_OUT_OF_BOUNDS);

    for idx in 1..=MAX_VFILE_HEAPS {
        let r = reg.open_vfile();
        assert_eq!(r.return_code, VFILE_OK);
        assert_eq!(usize::from(r.heap_id), idx);
        assert_eq!(r.status_bytes, *b"00");
    }
    let full = reg.open_vfile();
    assert_eq!(full.return_code, VFILE_MAX_HEAPS_EXCEEDED);
    assert_eq!(full.heap_id, 0);
    assert_eq!(full.status_bytes, *b"41");

    assert_eq!(reg.write_vfile(1, 4, b"WXYZ"), VFILE_OK);
    assert_eq!(reg.write_vfile(1, 0, b"ABCD"), VFILE_OK);
    assert_eq!(
        reg.write_vfile(1, u64::MAX - 1, b"abcd"),
        VFILE_HEAP_OUT_OF_BOUNDS
    );
    assert_eq!(
        reg.write_vfile(1, MAX_VFILE_BYTES, b"a"),
        VFILE_HEAP_OUT_OF_BOUNDS
    );

    assert_eq!(reg.read_vfile(1, 0, &mut tmp), VFILE_OK);
    assert_eq!(&tmp, b"ABCD");
    assert_eq!(reg.read_vfile(1, 4, &mut tmp), VFILE_OK);
    assert_eq!(&tmp, b"WXYZ");
    assert_eq!(reg.read_vfile(1, 6, &mut tmp), VFILE_OUT_OF_DATA_RANGE);
    assert_eq!(
        reg.read_vfile(1, u64::MAX - 1, &mut tmp),
        VFILE_OUT_OF_DATA_RANGE
    );

    assert_eq!(reg.close_vfile(1), VFILE_OK);
    assert_eq!(reg.close_vfile(1), VFILE_OK);
    let reused = reg.open_vfile();
    assert_eq!(reused.heap_id, 1);
    reg.clear_all();
    assert_eq!(reg.read_vfile(2, 0, &mut tmp), VFILE_HEAP_OUT_OF_BOUNDS);

    let reg2 = VirtualFileRegistry::new();
    assert_eq!(reg2.read_vfile(1, 0, &mut tmp), VFILE_HEAP_OUT_OF_BOUNDS);
    core::hint::black_box(Ok(()))
}

/// Verifies `ExtfhOp::decode` and `trace_label` across standard, special, and unknown opcodes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn extfh_op_decode_and_trace_labels_cover_all_arms() -> Result<()> {
    let canonical: &[(ExtfhOp, &str)] = &[
        (ExtfhOp::GetInfo, "GETINFO"),
        (ExtfhOp::Flush, "FLUSH"),
        (ExtfhOp::Open(OpenMode::Input), "OPEN"),
        (ExtfhOp::Open(OpenMode::Output), "OPEN"),
        (ExtfhOp::Open(OpenMode::Io), "OPEN"),
        (ExtfhOp::Open(OpenMode::Extend), "OPEN"),
        (ExtfhOp::Close(CloseDisposition::Normal), "CLOSE"),
        (ExtfhOp::Close(CloseDisposition::WithLock), "CLOSE"),
        (ExtfhOp::Close(CloseDisposition::NoRewind), "CLOSE"),
        (ExtfhOp::Close(CloseDisposition::ReelUnit), "CLOSE"),
        (ExtfhOp::ReadNext, "READ"),
        (ExtfhOp::ReadPrevious, "READ"),
        (ExtfhOp::ReadRandom, "READ"),
        (ExtfhOp::Write, "WRITE"),
        (ExtfhOp::Rewrite, "REWRITE"),
        (ExtfhOp::Delete, "DELETE"),
        (ExtfhOp::DeleteFile, "DELETE FILE"),
        (ExtfhOp::Start(StartRelation::Equal), "START"),
        (ExtfhOp::Start(StartRelation::Greater), "START"),
        (ExtfhOp::Start(StartRelation::GreaterOrEqual), "START"),
        (ExtfhOp::Start(StartRelation::Less), "START"),
        (ExtfhOp::Start(StartRelation::LessOrEqual), "START"),
        (ExtfhOp::Unlock, "UNLOCK"),
        (ExtfhOp::Commit, "COMMIT"),
        (ExtfhOp::Rollback, "ROLLBACK"),
    ];
    for &(op, label) in canonical {
        let enc = op.encode();
        assert_eq!(ExtfhOp::decode(enc)?, op);
        assert_eq!(op.trace_label(), label);
    }
    // Alternate sub-opcodes (`0x04, 0x05, 0x08, 0x0F, 0x85, 0x86, 0x8C..0x8F, 0x90, 0x95, 0x96, 0xC9, 0xCA, 0xD4..0xDB, 0xDE, 0xDF, 0xE1..0xE6, 0xE8`).
    for sub in [
        0x04_u8, 0x05, 0x08, 0x0F, 0x85, 0x86, 0x8C, 0x8D, 0x8E, 0x8F, 0x90, 0x95, 0x96, 0xC9,
        0xCA, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xDB, 0xDE, 0xDF, 0xE1, 0xE2, 0xE3, 0xE4,
        0xE5, 0xE6, 0xE8,
    ] {
        assert!(ExtfhOp::decode([0xFA, sub]).is_ok());
        assert!(ExtfhOp::decode([0x00, sub]).is_ok());
    }
    assert!(ExtfhOp::decode([0xFA, 0x99]).is_err());
    assert!(ExtfhOp::decode([0x01, 0x02]).is_err());
    Ok(())
}

/// Verifies `180`-byte 32-bit `FCD3` pointer slot helpers, required lengths, decode, and write-back.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fcd3_32bit_180_byte_pointer_slots_roundtrip() -> Result<()> {
    use coblang_common::PointerByteWidth;
    assert_eq!(
        active_target_fcd3_byte_len(PointerByteWidth::Bytes4),
        FCD3_32_BYTE_LEN
    );
    assert_eq!(
        active_target_fcd3_byte_len(PointerByteWidth::Bytes8),
        FCD3_BYTE_LEN
    );
    assert_eq!(fcd3_pointer_slot_offset(2, PointerByteWidth::Bytes4), 152);
    assert_eq!(fcd3_pointer_slot_offset(2, PointerByteWidth::Bytes8), 160);
    assert_eq!(
        DecodedFcd::required_byte_len_for_pointer_width(&[0_u8; 6], PointerByteWidth::Bytes4)?,
        FCD2_BYTE_LEN
    );
    assert_eq!(
        DecodedFcd::required_byte_len_for_pointer_width(&[0_u8; 6], PointerByteWidth::Bytes8)?,
        FCD2_64_BYTE_LEN
    );

    let mut hdr_180 = [0_u8; 6];
    put_be16(&mut hdr_180, 2, 180);
    put_u8(&mut hdr_180, 4, 1);
    assert_eq!(
        DecodedFcd::required_byte_len_for_pointer_width(&hdr_180, PointerByteWidth::Bytes8)?,
        FCD3_32_BYTE_LEN
    );
    let mut raw3_180 = [0_u8; FCD3_32_BYTE_LEN];
    put_be16(&mut raw3_180, 2, 180);
    put_u8(&mut raw3_180, 4, 1);
    write_fcd3_pointer_slot(&mut raw3_180, 1, 0x1122_3344, PointerByteWidth::Bytes4);
    write_fcd3_pointer_slot(&mut raw3_180, 2, 0x5566_7788, PointerByteWidth::Bytes4);
    let mut d3_180 = DecodedFcd::decode(&raw3_180)?;
    assert_eq!(d3_180.version, FcdVersion::Fcd3);
    assert_eq!(d3_180.record_addr, 0x1122_3344);
    assert_eq!(d3_180.filename_addr, 0x5566_7788);
    d3_180.handle_addr = 0x5846_0001;
    d3_180.write_back(&mut raw3_180)?;
    assert_eq!(DecodedFcd::decode(&raw3_180)?.handle_addr, 0x5846_0001);

    let mut raw3_216 = [0_u8; FCD3_BYTE_LEN];
    put_be16(&mut raw3_216, 2, 216);
    put_u8(&mut raw3_216, 4, 1);
    write_fcd3_pointer_slot(
        &mut raw3_216,
        2,
        0x0102_0304_0506_0708,
        PointerByteWidth::Bytes8,
    );
    assert_eq!(
        DecodedFcd::decode(&raw3_216)?.filename_addr,
        0x0102_0304_0506_0708
    );

    let mut raw3_216_as_180 = [0_u8; FCD3_BYTE_LEN];
    put_be16(&mut raw3_216_as_180, 2, 180);
    put_u8(&mut raw3_216_as_180, 4, 1);
    let mut d3_ov = DecodedFcd::decode(&raw3_216_as_180)?;
    d3_ov.handle_addr = 0x5846_0002;
    d3_ov.write_back(&mut raw3_216_as_180)?;
    assert_eq!(
        DecodedFcd::decode(&raw3_216_as_180)?.handle_addr,
        0x5846_0002
    );

    let mut raw2_124_as_100 = [0_u8; FCD2_64_BYTE_LEN];
    put_be16(&mut raw2_124_as_100, 2, 100);
    let mut d2_ov = DecodedFcd::decode(&raw2_124_as_100)?;
    d2_ov.handle_addr = 0x5846_0003;
    d2_ov.write_back(&mut raw2_124_as_100)?;
    assert_eq!(
        DecodedFcd::decode(&raw2_124_as_100)?.handle_addr,
        0x5846_0003
    );
    Ok(())
}

/// Verifies `DecodedFcd` (`FCD2` 100-byte, `FCD2` 124-byte, and `FCD3` 180/216-byte) decode & write-back.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fcd2_and_fcd3_decode_and_writeback_roundtrip() -> Result<()> {
    use coblang_common::PointerByteWidth;
    assert!(DecodedFcd::required_byte_len(&[]).is_err());
    assert_eq!(DecodedFcd::required_byte_len(&[0_u8; 6])?, FCD2_64_BYTE_LEN);
    let mut hdr_100 = [0_u8; 6];
    put_be16(&mut hdr_100, 2, 100);
    assert_eq!(DecodedFcd::required_byte_len(&hdr_100)?, FCD2_BYTE_LEN);
    assert!(DecodedFcd::decode(&[0_u8; 50]).is_err());

    let mut bad_fcd3 = [0_u8; 150];
    put_u8(&mut bad_fcd3, 4, 1);
    assert_eq!(
        DecodedFcd::required_byte_len_for_pointer_width(&bad_fcd3, PointerByteWidth::Bytes4)?,
        FCD3_32_BYTE_LEN
    );
    assert_eq!(
        DecodedFcd::required_byte_len_for_pointer_width(&bad_fcd3, PointerByteWidth::Bytes8)?,
        FCD3_BYTE_LEN
    );
    assert!(DecodedFcd::decode(&bad_fcd3).is_err());

    let mut hdr_216 = [0_u8; 6];
    put_be16(&mut hdr_216, 2, 216);
    assert_eq!(DecodedFcd::required_byte_len(&hdr_216)?, FCD3_BYTE_LEN);

    let mut hdr_124 = [0_u8; 6];
    put_be16(&mut hdr_124, 2, 124);
    assert_eq!(DecodedFcd::required_byte_len(&hdr_124)?, FCD2_64_BYTE_LEN);

    for (org_b, exp_org) in [
        (0_u8, FileOrganization::LineSequential),
        (1, FileOrganization::Sequential),
        (2, FileOrganization::Indexed),
        (3, FileOrganization::Relative),
        (255, FileOrganization::Sequential),
    ] {
        let mut raw3 = [0_u8; FCD3_BYTE_LEN];
        put_u8(&mut raw3, 4, 1);
        put_u8(&mut raw3, 5, org_b);
        let dec = DecodedFcd::decode(&raw3)?;
        assert_eq!(dec.version, FcdVersion::Fcd3);
        assert_eq!(dec.organization, exp_org);
        dec.write_back(&mut raw3)?;
    }
    assert_eq!(
        DecodedFcd::decode(&[0_u8; FCD2_BYTE_LEN])?.optionality,
        FileOptionality::Required
    );

    for (acc_b, exp_acc) in [
        (0_u8, AccessMode::Sequential),
        (1, AccessMode::Sequential),
        (2, AccessMode::Random),
        (4, AccessMode::Random),
        (3, AccessMode::Dynamic),
        (8, AccessMode::Dynamic),
    ] {
        let mut raw3 = [0_u8; FCD3_BYTE_LEN];
        put_u8(&mut raw3, 4, 1);
        put_u8(&mut raw3, 6, acc_b);
        assert_eq!(DecodedFcd::decode(&raw3)?.access_mode, exp_acc);
    }

    for (opn_b, exp_opn) in [
        (0_u8, Some(OpenMode::Input)),
        (1, Some(OpenMode::Output)),
        (2, Some(OpenMode::Io)),
        (3, Some(OpenMode::Extend)),
        (9, None),
        (FCD_OPEN_CLOSED, None),
    ] {
        let mut raw3 = [0_u8; FCD3_BYTE_LEN];
        put_u8(&mut raw3, 4, 1);
        put_u8(&mut raw3, 7, opn_b);
        put_u8(&mut raw3, 8, u8::from(opn_b == 1));
        put_u8(&mut raw3, 19, if opn_b == 2 { 0x20 } else { 0 });
        put_u8(
            &mut raw3,
            22,
            if opn_b == 3 {
                FCD_OTHER_OPTIONAL | FCD_OTHER_EXTERNAL_NAME
            } else {
                0
            },
        );
        let dec = DecodedFcd::decode(&raw3)?;
        assert_eq!(dec.open_mode, exp_opn);
        dec.write_back(&mut raw3)?;
        let re = DecodedFcd::decode(&raw3)?;
        assert_eq!(re.open_mode, exp_opn);
    }
    Ok(())
}

/// Verifies `DecodedFcd` `FCD2` (`100`-byte compact and `124`-byte 64-bit) decode and write-back.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fcd2_decode_and_writeback_roundtrip() -> Result<()> {
    assert_eq!(
        DecodedFcd::decode(&[0_u8; FCD2_BYTE_LEN])?.optionality,
        FileOptionality::Required
    );
    let mut raw2_100 = [0_u8; FCD2_BYTE_LEN];
    put_be16(&mut raw2_100, 2, 100);
    put_u8(
        &mut raw2_100,
        25,
        FCD_OTHER_OPTIONAL | FCD_OTHER_EXTERNAL_NAME,
    );
    put_u8(&mut raw2_100, 33, 0x7A);
    put_u8(&mut raw2_100, 47, 1);
    let mut d100 = DecodedFcd::decode(&raw2_100)?;
    assert_eq!(d100.version, FcdVersion::Fcd2);
    assert_eq!(d100.optionality, FileOptionality::Optional);
    assert!(d100.external_name && !d100.is_fixed);
    d100.open_mode = Some(OpenMode::Output);
    d100.status = *b"02";
    d100.handle_addr = 0x5846_0001;
    d100.current_rec_len = 25;
    d100.min_rec_len = 10;
    d100.max_rec_len = 50;
    d100.relative_key = 7;
    d100.write_back(&mut raw2_100)?;
    assert_eq!(raw2_100.get(0..2), Some(&b"02"[..]));
    assert_eq!(raw2_100.get(33).copied(), Some(0x7A));
    let d100_rt = DecodedFcd::decode(&raw2_100)?;
    assert_eq!(d100_rt.handle_addr, 0x5846_0001);
    assert_eq!(d100_rt.current_rec_len, 25);
    assert_eq!(d100_rt.min_rec_len, 10);
    assert_eq!(d100_rt.max_rec_len, 50);
    assert_eq!(d100_rt.relative_key, 7);

    let mut fcd2_opt_flag = [0_u8; FCD2_BYTE_LEN];
    put_u8(&mut fcd2_opt_flag, 91, 0x20);
    assert_eq!(
        DecodedFcd::decode(&fcd2_opt_flag)?.optionality,
        FileOptionality::Optional
    );

    let mut raw2_124 = [0_u8; FCD2_64_BYTE_LEN];
    put_be16(&mut raw2_124, 2, 124);
    put_u8(
        &mut raw2_124,
        25,
        FCD_OTHER_OPTIONAL | FCD_OTHER_EXTERNAL_NAME,
    );
    let mut d124 = DecodedFcd::decode(&raw2_124)?;
    assert_eq!(d124.optionality, FileOptionality::Optional);
    assert!(d124.external_name && d124.is_fixed);
    d124.open_mode = None;
    d124.write_back(&mut raw2_124)?;
    assert_eq!(raw2_124.get(7).copied(), Some(FCD_OPEN_CLOSED));

    let mut raw2_124_req = [0_u8; FCD2_64_BYTE_LEN];
    put_be16(&mut raw2_124_req, 2, 124);
    put_u8(&mut raw2_124_req, 115, 0x20);
    assert_eq!(
        DecodedFcd::decode(&raw2_124_req)?.optionality,
        FileOptionality::Optional
    );

    let mut fcd2_var_mode = [0_u8; FCD2_64_BYTE_LEN];
    put_be16(&mut fcd2_var_mode, 2, 124);
    put_u8(&mut fcd2_var_mode, 51, 1);
    let mut d124_r = DecodedFcd::decode(&fcd2_var_mode)?;
    assert_eq!(d124_r.optionality, FileOptionality::Required);
    assert!(!d124_r.is_fixed);
    d124_r.open_mode = Some(OpenMode::Io);
    d124_r.write_back(&mut fcd2_var_mode)?;

    let mut short = [0_u8; 10];
    assert!(d124_r.write_back(&mut short).is_err());
    let mut raw3_s = [0_u8; FCD3_BYTE_LEN];
    put_u8(&mut raw3_s, 4, 1);
    let d3_short = DecodedFcd::decode(&raw3_s)?;
    assert!(d3_short.write_back(&mut short).is_err());
    Ok(())
}

/// Verifies `encode_kdb_block`, `parse_kdb_block`, and `format_io_trace_entry` across all cases.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn kdb_codec_and_io_trace_formatting_cover_all_branches() -> Result<()> {
    assert!(parse_kdb_block(&[0_u8; 8]).is_err());

    let mut too_many_keys = [0_u8; 32];
    put_be16(&mut too_many_keys, 6, 20);
    assert!(parse_kdb_block(&too_many_keys).is_err());

    let mut trunc_keys = [0_u8; 20];
    put_be16(&mut trunc_keys, 6, 2);
    assert!(parse_kdb_block(&trunc_keys).is_err());

    let mut too_many_comps = [0_u8; 40];
    put_be16(&mut too_many_comps, 6, 1);
    put_be16(&mut too_many_comps, 14, 17);
    assert!(parse_kdb_block(&too_many_comps).is_err());

    let mut trunc_comp = [0_u8; 32];
    put_be16(&mut trunc_comp, 6, 1);
    put_be16(&mut trunc_comp, 14, 1);
    assert!(parse_kdb_block(&trunc_comp).is_err());

    let entries = vec![
        KdbKeyEntry {
            allow_duplicates: false,
            suppress_char: None,
            is_numeric: false,
            components: vec![KdbComponent {
                offset: 0,
                length: 8,
            }],
        },
        KdbKeyEntry {
            allow_duplicates: true,
            suppress_char: Some(b'*'),
            is_numeric: true,
            components: vec![
                KdbComponent {
                    offset: 10,
                    length: 4,
                },
                KdbComponent {
                    offset: 20,
                    length: 6,
                },
            ],
        },
        KdbKeyEntry {
            allow_duplicates: false,
            suppress_char: None,
            is_numeric: false,
            components: vec![KdbComponent {
                offset: 30,
                length: 4,
            }],
        },
    ];
    let mut small_kdb = [0_u8; 16];
    assert!(encode_kdb_block(&entries, &mut small_kdb).is_err());

    let mut kdb_buf = [0_u8; 160];
    let written = encode_kdb_block(&entries, &mut kdb_buf)?;
    let got_len = u16::from_be_bytes([
        kdb_buf.first().copied().unwrap_or(0),
        kdb_buf.get(1).copied().unwrap_or(0),
    ]);
    assert_eq!(got_len, u16::try_from(written).unwrap_or(0));
    let parsed = parse_kdb_block(&kdb_buf)?;
    assert_eq!(parsed, entries);

    put_be16(&mut kdb_buf, 0, 398);
    let _ignored = encode_kdb_block(&entries, &mut kdb_buf)?;
    let got_len2 = u16::from_be_bytes([
        kdb_buf.first().copied().unwrap_or(0),
        kdb_buf.get(1).copied().unwrap_or(0),
    ]);
    assert_eq!(got_len2, 398);
    assert_compact_and_space_filled_kdb()
}

/// Verifies compact single-component KDB layouts (`comp_count == 0`) and space-filled `0x20` KDB blocks.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_kdb_block` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_compact_and_space_filled_kdb() -> Result<()> {
    let mut compact_kdb = [0_u8; 64];
    put_be16(&mut compact_kdb, 6, 1);
    put_u8(&mut compact_kdb, 31, 0x20);
    put_be16(&mut compact_kdb, 32, 4);
    put_be16(&mut compact_kdb, 34, 5);
    let cp = parse_kdb_block(&compact_kdb)?;
    assert_eq!(cp.len(), 1);
    assert!(cp.first().is_some_and(|e| {
        e.is_numeric
            && e.components
                == vec![KdbComponent {
                    offset: 4,
                    length: 5,
                }]
    }));

    put_be16(&mut compact_kdb, 34, 0);
    let cp_zero = parse_kdb_block(&compact_kdb)?;
    assert!(cp_zero.first().is_some_and(|e| {
        e.components
            == vec![KdbComponent {
                offset: 4,
                length: 1,
            }]
    }));

    // Space-filled (`0x20`) KDB block (`0093` style where `off32 == 0x2020_2020`).
    let mut space_kdb = [b' '; 64];
    put_be16(&mut space_kdb, 6, 1);
    put_u8(&mut space_kdb, 39, 8);
    let sp = parse_kdb_block(&space_kdb)?;
    assert!(
        sp.first().is_some_and(|e| {
            !e.is_numeric && e.components.first().map(|c| c.offset) == Some(0)
        })
    );
    Ok(())
}

/// Verifies `format_io_trace_entry` across printable, binary-hex, key, and relative-slot modes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn io_trace_formatting_all_record_and_key_modes() -> Result<()> {
    let st00 = FileStatusKind::Success00.code();
    let t_open = format_io_trace_entry(&IoTraceEvent {
        op_label: "OPEN OUTPUT",
        file_name: "F1",
        open_target: Some("out.dat"),
        status: st00,
        record: Some(b""),
        key_info: IoTraceKeyInfo::None,
    });
    assert!(
        t_open.contains("OPEN OUTPUT F1 -> 'out.dat' Status: 00") && t_open.contains("Record : ''")
    );

    let printable_100 = vec![b'A'; 100];
    let t_long_txt = format_io_trace_entry(&IoTraceEvent {
        op_label: "WRITE",
        file_name: "F1",
        open_target: None,
        status: st00,
        record: Some(&printable_100),
        key_info: IoTraceKeyInfo::RelativeSlot { slot: 7, digits: 5 },
    });
    assert!(t_long_txt.contains("80:'    AAAA") && t_long_txt.contains("Record# :  00007"));

    let mut bin_40 = vec![0x00_u8; 40];
    put_u8(&mut bin_40, 0, b'Z');
    let t_bin = format_io_trace_entry(&IoTraceEvent {
        op_label: "READ",
        file_name: "F1",
        open_target: None,
        status: st00,
        record: Some(&bin_40),
        key_info: IoTraceKeyInfo::IndexedKey {
            raw: &[0x00, 0x00],
            is_numeric: false,
        },
    });
    assert!(t_bin.contains("33 x ") && t_bin.contains("ALL LOW-VALUES"));

    let t_high = format_io_trace_entry(&IoTraceEvent {
        op_label: "START",
        file_name: "F1",
        open_target: None,
        status: st00,
        record: None,
        key_info: IoTraceKeyInfo::IndexedKey {
            raw: &[0xFF, 0xFF],
            is_numeric: true,
        },
    });
    assert!(t_high.contains("ALL HIGH-VALUES"));

    let t_num = format_io_trace_entry(&IoTraceEvent {
        op_label: "START",
        file_name: "F1",
        open_target: None,
        status: st00,
        record: None,
        key_info: IoTraceKeyInfo::IndexedKey {
            raw: b"12345",
            is_numeric: true,
        },
    });
    assert!(t_num.contains("Key :  12345"));

    let t_num_nonprint = format_io_trace_entry(&IoTraceEvent {
        op_label: "START",
        file_name: "F1",
        open_target: None,
        status: st00,
        record: None,
        key_info: IoTraceKeyInfo::IndexedKey {
            raw: &[0x01, 0x32],
            is_numeric: true,
        },
    });
    assert!(t_num_nonprint.contains("Key : '"));

    let t_alpha = format_io_trace_entry(&IoTraceEvent {
        op_label: "START",
        file_name: "F1",
        open_target: None,
        status: st00,
        record: None,
        key_info: IoTraceKeyInfo::IndexedKey {
            raw: b"",
            is_numeric: false,
        },
    });
    assert!(t_alpha.contains("Key : ''"));
    core::hint::black_box(Ok(()))
}
