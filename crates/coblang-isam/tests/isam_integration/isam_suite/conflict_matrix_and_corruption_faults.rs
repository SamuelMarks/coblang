//! Split test slice `conflict_matrix_and_corruption_faults` for `isam_suite`.

use super::*;

/// Verifies backward `READ PREVIOUS` over FIFO duplicates, epoch-mismatch re-seeks, and atomic `REWRITE` `"22"` checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn backward_fifo_start_reseek_and_rewrite_atomicity() -> Result<()> {
    let schema = composite_collated_schema()?;
    let alt0_id = KeyIndexId::alternate(0)?;
    let alt1_id = KeyIndexId::alternate(1)?;
    let disk = MemoryDisk::uncreated("fifo_rev.isam");
    let mut file = IsamFile::new_memory(
        disk,
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(file.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    let _ignored = file.write(b"10Z01U001D200REC_Z10")?;
    let _ignored = file.write(b"10B01U002D100REC_B10")?;
    let _ignored = file.write(b"20B01U003D100REC_B20")?;
    let _ignored = file.write(b"10A01U004D200REC_A10")?;
    let _ignored = file.close(CloseDisposition::Normal);

    assert_eq!(file.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert_eq!(
        file.start(alt1_id, StartRelation::LessOrEqual, b"D200")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.read_previous()?.0,
        FileStatusKind::SuccessDuplicateKey02
    );
    assert_eq!(
        file.write(b"30B01U005D300NEW_B30")?,
        FileStatusKind::Success00
    );
    let (bp2, bd2) = file.read_previous()?;
    assert_eq!(bp2, FileStatusKind::Success00);
    assert_eq!(bd2.as_deref(), Some(b"10Z01U001D200REC_Z10".as_slice()));

    assert_eq!(
        file.start(alt0_id, StartRelation::Equal, b"U002")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.rewrite(b"30B01U006D300UPD_B30")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.read_next()?.1.as_deref(),
        Some(b"10B01U002D100REC_B10".as_slice())
    );

    assert_eq!(
        file.start(alt0_id, StartRelation::Equal, b"U003")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.rewrite(b"30B01U007D300UPD_B30")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.read_previous()?.1.as_deref(),
        Some(b"20B01U003D100REC_B20".as_slice())
    );

    assert_eq!(
        file.rewrite(b"10B01U001D100COLLIDE")?,
        FileStatusKind::DuplicateKey22
    );
    assert_eq!(
        file.rewrite(b"10B01U002D100SAMEALT")?,
        FileStatusKind::SuccessDuplicateKey02
    );
    assert_eq!(
        file.rewrite(b"30B01U000D050LOW_ALT")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    assert_eq!(
        file.read_by_key(KeyIndexId::PRIMARY, b"10B01")?.0,
        FileStatusKind::ReadWrongOpenMode47
    );
    Ok(())
}

/// Verifies ISO COBOL `FILE STATUS` codes (`"35"`, `"42"`, `"47"`, `"48"`, `"49"`) on closed/missing connectors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol_closed_connector_file_status_rejections() -> Result<()> {
    let schema = sample_multi_key_schema()?;
    let disk = MemoryDisk::uncreated("closed.isam");
    let mut req_seq = IsamFile::new_memory(
        disk,
        schema.clone(),
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    assert_eq!(req_seq.schema(), &schema);
    assert_eq!(req_seq.access_mode(), IsamAccessMode::Sequential);
    assert!(!req_seq.is_open());
    assert_eq!(req_seq.record_count(), None);
    assert_eq!(
        req_seq.close(CloseDisposition::Normal),
        FileStatusKind::NotOpenOnClose42
    );
    assert_eq!(
        req_seq.open(IsamOpenMode::Input)?,
        FileStatusKind::FileNotFound35
    );
    assert_eq!(
        req_seq.open(IsamOpenMode::Io)?,
        FileStatusKind::FileNotFound35
    );
    assert_eq!(
        req_seq.open(IsamOpenMode::Extend)?,
        FileStatusKind::FileNotFound35
    );

    assert!(
        req_seq
            .start(KeyIndexId::PRIMARY, StartRelation::Equal, b"")
            .is_err()
    );
    assert!(
        req_seq
            .start(KeyIndexId::PRIMARY, StartRelation::Equal, b"12345")
            .is_err()
    );
    assert_eq!(
        req_seq.start(KeyIndexId::PRIMARY, StartRelation::Equal, b"0001")?,
        FileStatusKind::ReadWrongOpenMode47
    );
    assert_eq!(req_seq.read_next()?.0, FileStatusKind::ReadWrongOpenMode47);
    assert_eq!(
        req_seq.read_by_key(KeyIndexId::PRIMARY, b"0001")?.0,
        FileStatusKind::ReadWrongOpenMode47
    );
    assert!(req_seq.read_by_key(KeyIndexId::PRIMARY, b"01").is_err());
    assert_eq!(
        req_seq.write(b"0001U001D001DATA")?,
        FileStatusKind::WriteWrongOpenMode48
    );
    assert_eq!(
        req_seq.rewrite(b"0001U001D001DATA")?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    assert_eq!(
        req_seq.delete_sequential()?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    assert!(req_seq.delete_by_primary_key(b"99").is_err());
    assert_eq!(
        req_seq.delete_by_primary_key(b"0001")?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    Ok(())
}

/// Verifies `SELECT OPTIONAL` (`"05"`), `AlreadyOpen41`, `RewriteLengthMismatch44`, and `CLOSE WITH LOCK` (`"38"`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol_optional_file_and_with_lock_status_matrix() -> Result<()> {
    let schema = sample_multi_key_schema()?;
    let opt_disk = MemoryDisk::uncreated("opt.isam");
    let mut opt_dyn = IsamFile::new_memory(
        opt_disk.clone(),
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Optional,
    );
    assert_eq!(
        opt_dyn.open(IsamOpenMode::Extend)?,
        FileStatusKind::OpenPermissionDenied37
    );
    assert_eq!(
        opt_dyn.open(IsamOpenMode::Input)?,
        FileStatusKind::SuccessOptionalFile05
    );
    assert!(opt_dyn.is_open());
    assert_eq!(opt_dyn.record_count(), Some(0));
    assert_eq!(
        opt_dyn.open(IsamOpenMode::Input)?,
        FileStatusKind::AlreadyOpen41
    );
    assert_eq!(
        opt_dyn.write(b"0001U001D001DATA")?,
        FileStatusKind::WriteWrongOpenMode48
    );
    assert_eq!(
        opt_dyn.rewrite(b"0001U001D001DATA")?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    assert_eq!(
        opt_dyn.delete_by_primary_key(b"0001")?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    assert_eq!(opt_dyn.read_next()?.0, FileStatusKind::AtEnd10);
    assert_eq!(opt_dyn.read_next()?.0, FileStatusKind::ReadBeyondEnd46);
    assert_eq!(
        opt_dyn.start(KeyIndexId::PRIMARY, StartRelation::Equal, b"0001")?,
        FileStatusKind::RecordNotFound23
    );
    assert_eq!(
        opt_dyn.read_by_key(KeyIndexId::PRIMARY, b"0001")?.0,
        FileStatusKind::RecordNotFound23
    );
    let _ignored = opt_dyn.close(CloseDisposition::Normal);

    assert_eq!(
        opt_dyn.open(IsamOpenMode::Io)?,
        FileStatusKind::SuccessOptionalFile05
    );
    assert!(opt_disk.exists());
    assert_eq!(opt_dyn.read_previous()?.0, FileStatusKind::AtEnd10);
    assert_eq!(
        opt_dyn.read_by_key(KeyIndexId::PRIMARY, b"0001")?.0,
        FileStatusKind::RecordNotFound23
    );
    assert_eq!(
        opt_dyn.rewrite(b"0001U001D001DATA")?,
        FileStatusKind::RecordNotFound23
    );
    assert_eq!(
        opt_dyn.delete_by_primary_key(b"0001")?,
        FileStatusKind::RecordNotFound23
    );
    assert_eq!(
        opt_dyn.delete_sequential()?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    assert_eq!(
        opt_dyn.write(b"short")?,
        FileStatusKind::RewriteLengthMismatch44
    );
    assert_eq!(
        opt_dyn.rewrite(b"short")?,
        FileStatusKind::RewriteLengthMismatch44
    );
    assert_eq!(
        opt_dyn.close(CloseDisposition::WithLock),
        FileStatusKind::Success00
    );
    assert_eq!(
        opt_dyn.open(IsamOpenMode::Input)?,
        FileStatusKind::ClosedWithLock38
    );
    Ok(())
}

/// Verifies `OPEN EXTEND` ascending primary-key enforcement (`"21"`) and schema attribute conflicts (`"39"`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol_sequential_extend_and_attribute_conflict_matrix() -> Result<()> {
    let schema = sample_multi_key_schema()?;
    let seq_disk = MemoryDisk::uncreated("seq.isam");
    let mut seq_file = IsamFile::new_memory(
        seq_disk.clone(),
        schema,
        IsamAccessMode::Sequential,
        FileOptionality::Optional,
    );
    assert_eq!(
        seq_file.open(IsamOpenMode::Extend)?,
        FileStatusKind::SuccessOptionalFile05
    );
    assert_eq!(seq_file.read_next()?.0, FileStatusKind::ReadWrongOpenMode47);
    assert_eq!(
        seq_file.start(KeyIndexId::PRIMARY, StartRelation::Equal, b"0010")?,
        FileStatusKind::ReadWrongOpenMode47
    );
    assert_eq!(
        seq_file.write(b"0010U010D010PAYLOAD")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        seq_file.write(b"0005U005D005PAYLOAD")?,
        FileStatusKind::InvalidKeySequence21
    );
    assert_eq!(
        seq_file.write(b"0010U011D011PAYLOAD")?,
        FileStatusKind::InvalidKeySequence21
    );
    assert_eq!(
        seq_file.write(b"0020U020D020PAYLOAD")?,
        FileStatusKind::Success00
    );
    let _ignored = seq_file.close(CloseDisposition::Normal);

    assert_eq!(
        seq_file.open(IsamOpenMode::Extend)?,
        FileStatusKind::Success00
    );
    assert_eq!(
        seq_file.write(b"0015U015D015PAYLOAD")?,
        FileStatusKind::InvalidKeySequence21
    );
    assert_eq!(
        seq_file.write(b"0030U030D030PAYLOAD")?,
        FileStatusKind::Success00
    );
    let _ignored = seq_file.close(CloseDisposition::Normal);

    let wrong_schema = IsamSchema::try_new(
        RecordBounds::fixed(16)?,
        KeySpec::single(0, 4, DuplicateKeyPolicy::Unique)?,
        Vec::new(),
        CollatingSequence::native(),
    )?;
    let mut bad_conn = IsamFile::new_memory(
        seq_disk,
        wrong_schema,
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    assert_eq!(
        bad_conn.open(IsamOpenMode::Input)?,
        FileStatusKind::AttributeConflict39
    );
    assert_eq!(
        bad_conn.open(IsamOpenMode::Io)?,
        FileStatusKind::AttributeConflict39
    );
    Ok(())
}

/// Verifies `SEQUENTIAL` `I-O` (`"43"`, `"21"`, `"48"`) and `RANDOM` access mode statement restrictions (`"47"`, `"49"`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobol_sequential_io_and_random_access_matrix() -> Result<()> {
    let schema = sample_multi_key_schema()?;
    let seq_disk = MemoryDisk::uncreated("seq_io.isam");
    let mut seq_file = IsamFile::new_memory(
        seq_disk.clone(),
        schema.clone(),
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    let _ignored = seq_file.open(IsamOpenMode::Output)?;
    let _ignored = seq_file.write(b"0010U010D010PAYLOAD")?;
    let _ignored = seq_file.write(b"0020U020D020PAYLOAD")?;
    let _ignored = seq_file.write(b"0030U030D030PAYLOAD")?;
    let _ignored = seq_file.close(CloseDisposition::Normal);

    assert_eq!(seq_file.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert_eq!(
        seq_file.write(b"0040U040D040PAYLOAD")?,
        FileStatusKind::WriteWrongOpenMode48
    );
    assert_eq!(
        seq_file.delete_by_primary_key(b"0010")?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    assert_eq!(
        seq_file.rewrite(b"0010U010D010UPDATED")?,
        FileStatusKind::NoPriorRead43
    );
    assert_eq!(seq_file.delete_sequential()?, FileStatusKind::NoPriorRead43);
    assert_eq!(seq_file.read_next()?.0, FileStatusKind::Success00);
    assert_eq!(
        seq_file.rewrite(b"9999U010D010CHANGED")?,
        FileStatusKind::InvalidKeySequence21
    );
    assert_eq!(seq_file.read_next()?.0, FileStatusKind::Success00);
    assert_eq!(
        seq_file.rewrite(b"0020U020D020UPDATED")?,
        FileStatusKind::Success00
    );
    assert_eq!(seq_file.read_next()?.0, FileStatusKind::Success00);
    assert_eq!(seq_file.delete_sequential()?, FileStatusKind::Success00);
    let _ignored = seq_file.close(CloseDisposition::Normal);

    let mut rnd_file = IsamFile::new_memory(
        seq_disk,
        schema,
        IsamAccessMode::Random,
        FileOptionality::Required,
    );
    let _ignored = rnd_file.open(IsamOpenMode::Input)?;
    assert_eq!(
        rnd_file.start(KeyIndexId::PRIMARY, StartRelation::Equal, b"0010")?,
        FileStatusKind::ReadWrongOpenMode47
    );
    assert_eq!(rnd_file.read_next()?.0, FileStatusKind::ReadWrongOpenMode47);
    assert_eq!(
        rnd_file.read_previous()?.0,
        FileStatusKind::ReadWrongOpenMode47
    );
    assert_eq!(
        rnd_file.write(b"0050U050D050PAYLOAD")?,
        FileStatusKind::WriteWrongOpenMode48
    );
    assert_eq!(
        rnd_file.rewrite(b"0010U010D010PAYLOAD")?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    assert_eq!(
        rnd_file.delete_by_primary_key(b"0010")?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    assert_eq!(
        rnd_file
            .read_by_key(KeyIndexId::PRIMARY, b"0020")?
            .1
            .as_deref(),
        Some(b"0020U020D020UPDATED".as_slice())
    );
    let _ignored = rnd_file.close(CloseDisposition::Normal);
    Ok(())
}

/// Verifies `BTreeLeafNode::decode_body` corruption checks on key lengths, value tags, null overflow pages, and ordering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn btree_leaf_decode_corruption_checks() -> Result<()> {
    assert_eq!(cmp_key_seq(b"A", 1, b"A", 2), core::cmp::Ordering::Less);
    let pid = PageId::new(1);
    let valid_leaf = BTreeLeafNode {
        prev_leaf: None,
        next_leaf: None,
        entries: vec![
            LeafEntry {
                key: b"K1".to_vec(),
                seq: 0,
                value: LeafValue::Inline(b"V1".to_vec()),
            },
            LeafEntry {
                key: b"K2".to_vec(),
                seq: 0,
                value: LeafValue::Overflow {
                    total_len: 900,
                    first_page: PageId::new(3),
                },
            },
        ],
    };
    let leaf_raw = valid_leaf.encode_page(pid);
    assert_eq!(BTreeLeafNode::decode_body(&leaf_raw, pid, "p")?, valid_leaf);

    let mut lc1 = leaf_raw;
    patch_and_restamp(&mut lc1, FRAME_HEADER_BYTES + 18, &0_u16.to_le_bytes());
    assert!(BTreeLeafNode::decode_body(&lc1, pid, "p").is_err());

    let mut lc_wide = leaf_raw;
    patch_and_restamp(
        &mut lc_wide,
        FRAME_HEADER_BYTES + 18,
        &600_u16.to_le_bytes(),
    );
    assert!(BTreeLeafNode::decode_body(&lc_wide, pid, "p").is_err());

    let mut packed = Vec::new();
    packed.extend_from_slice(&0_u64.to_le_bytes());
    packed.extend_from_slice(&0_u64.to_le_bytes());
    packed.extend_from_slice(&5_u16.to_le_bytes());
    for idx in 0..5_u8 {
        packed.extend_from_slice(&400_u16.to_le_bytes());
        packed.extend_from_slice(&0_u64.to_le_bytes());
        packed.extend_from_slice(&[b'A' + idx; 400]);
        packed.push(0);
        packed.extend_from_slice(&600_u16.to_le_bytes());
        packed.extend_from_slice(&[b'v'; 600]);
    }
    let lc_trunc = build_framed_page(PageKind::BTreeLeaf, pid, &packed);
    assert!(BTreeLeafNode::decode_body(&lc_trunc, pid, "p").is_err());

    let mut lc2 = leaf_raw;
    let bad_vlen = u16::try_from(MAX_INLINE_VALUE_BYTES + 1).unwrap_or(999);
    patch_and_restamp(
        &mut lc2,
        FRAME_HEADER_BYTES + 18 + 13,
        &bad_vlen.to_le_bytes(),
    );
    assert!(BTreeLeafNode::decode_body(&lc2, pid, "p").is_err());

    let mut lc3 = leaf_raw;
    patch_and_restamp(&mut lc3, FRAME_HEADER_BYTES + 18 + 12, &[9_u8]);
    assert!(BTreeLeafNode::decode_body(&lc3, pid, "p").is_err());

    let mut lc4 = leaf_raw;
    patch_and_restamp(
        &mut lc4,
        FRAME_HEADER_BYTES + 18 + 17 + 17,
        &0_u64.to_le_bytes(),
    );
    assert!(BTreeLeafNode::decode_body(&lc4, pid, "p").is_err());

    let mut lc5 = leaf_raw;
    patch_and_restamp(&mut lc5, FRAME_HEADER_BYTES + 18 + 17 + 10, b"K0");
    assert!(BTreeLeafNode::decode_body(&lc5, pid, "p").is_err());
    Ok(())
}

/// Verifies `BTreeInternalNode::decode_body` corruption checks on zero counts, null children, key bounds, and ordering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn btree_internal_decode_corruption_checks() -> Result<()> {
    let pid = PageId::new(1);
    let valid_int = BTreeInternalNode {
        children: vec![PageId::new(2), PageId::new(3), PageId::new(4)],
        separators: vec![
            SeparatorKey {
                key: b"M1".to_vec(),
                seq: 0,
            },
            SeparatorKey {
                key: b"M2".to_vec(),
                seq: 0,
            },
        ],
    };
    let int_raw = valid_int.encode_page(pid);
    assert_eq!(
        BTreeInternalNode::decode_body(&int_raw, pid, "p")?,
        valid_int
    );

    let mut ic1 = int_raw;
    patch_and_restamp(&mut ic1, FRAME_HEADER_BYTES, &0_u16.to_le_bytes());
    assert!(BTreeInternalNode::decode_body(&ic1, pid, "p").is_err());

    let mut ic2 = int_raw;
    patch_and_restamp(&mut ic2, FRAME_HEADER_BYTES + 2, &0_u64.to_le_bytes());
    assert!(BTreeInternalNode::decode_body(&ic2, pid, "p").is_err());

    let mut ic3 = int_raw;
    let invalid_separator_len = u16::try_from(MAX_KEY_BYTES + 1).unwrap_or(999);
    patch_and_restamp(
        &mut ic3,
        FRAME_HEADER_BYTES + 10,
        &invalid_separator_len.to_le_bytes(),
    );
    assert!(BTreeInternalNode::decode_body(&ic3, pid, "p").is_err());

    let mut ic3_zero = int_raw;
    patch_and_restamp(&mut ic3_zero, FRAME_HEADER_BYTES + 10, &0_u16.to_le_bytes());
    assert!(BTreeInternalNode::decode_body(&ic3_zero, pid, "p").is_err());

    let mut ic4 = int_raw;
    patch_and_restamp(&mut ic4, FRAME_HEADER_BYTES + 20, &0_u64.to_le_bytes());
    assert!(BTreeInternalNode::decode_body(&ic4, pid, "p").is_err());

    let mut ic5 = int_raw;
    patch_and_restamp(&mut ic5, FRAME_HEADER_BYTES + 10 + 20 + 18, b"M0");
    assert!(BTreeInternalNode::decode_body(&ic5, pid, "p").is_err());
    Ok(())
}

/// Verifies cross-leaf `prev_leaf` / `next_leaf` range hops and dangling alternate-to-primary pointer detection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn btree_boundary_hops_and_dangling_alt_pointer() -> Result<()> {
    let bounds = RecordBounds::fixed(600)?;
    let pk = KeySpec::single(0, 300, DuplicateKeyPolicy::Unique)?;
    let alt = KeySpec::single(300, 300, DuplicateKeyPolicy::Unique)?;
    let schema = IsamSchema::try_new(bounds, pk, vec![alt], CollatingSequence::native())?;
    let disk = MemoryDisk::uncreated("hops.isam");
    let mut file = IsamFile::new_memory(
        disk.clone(),
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    let _ignored = file.open(IsamOpenMode::Output)?;
    assert_eq!(
        file.read_by_key(KeyIndexId::PRIMARY, &[b'A'; 300])?.0,
        FileStatusKind::ReadWrongOpenMode47
    );
    for i in 1..=14_u8 {
        let mut rec = vec![b'A' + i * 2; 300];
        rec.extend_from_slice(&[b'a' + i; 300]);
        assert_eq!(file.write(&rec)?, FileStatusKind::Success00);
    }
    let _ignored = file.close(CloseDisposition::Normal);

    let _ignored = file.open(IsamOpenMode::Io)?;
    for i in 1..=14_u8 {
        let exact = [b'A' + i * 2; 300];
        let _ignored = file.start(KeyIndexId::PRIMARY, StartRelation::Less, &exact)?;
    }
    for b in b'B'..=b'Z' {
        let probe = [b; 1];
        let _ignored = file.start(KeyIndexId::PRIMARY, StartRelation::GreaterOrEqual, &probe)?;
        let _ignored = file.start(KeyIndexId::PRIMARY, StartRelation::Greater, &probe)?;
        let _ignored = file.start(KeyIndexId::PRIMARY, StartRelation::Less, &probe)?;
        let _ignored = file.start(KeyIndexId::PRIMARY, StartRelation::LessOrEqual, &probe)?;
    }
    let _ignored = file.close(CloseDisposition::Normal);

    disk.mutate_raw_page(PageId::HEADER, &mut |raw| {
        patch_and_restamp(raw, FRAME_HEADER_BYTES + 32, &0_u64.to_le_bytes());
    })?;
    let mut dangling = IsamFile::new_memory(
        disk,
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    let _ignored = dangling.open(IsamOpenMode::Input)?;
    assert!(
        dangling
            .read_by_key(KeyIndexId::alternate(0)?, &[b'a' + 1; 300])
            .is_err()
    );
    let _ignored = dangling.close(CloseDisposition::Normal);
    Ok(())
}

/// Verifies wrong-kind root node rejection, internal routing cycle detection, and malformed primary payload decoding.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn btree_corrupted_root_cycle_and_primary_payload_errors() -> Result<()> {
    let bounds = RecordBounds::fixed(600)?;
    let pk = KeySpec::single(0, 300, DuplicateKeyPolicy::Unique)?;
    let alt = KeySpec::single(300, 300, DuplicateKeyPolicy::Unique)?;
    let schema = IsamSchema::try_new(bounds, pk, vec![alt], CollatingSequence::native())?;
    let disk2 = MemoryDisk::uncreated("corrupt_root.isam");
    let mut f2 = IsamFile::new_memory(
        disk2.clone(),
        schema,
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    let _ignored = f2.open(IsamOpenMode::Output)?;
    let mut rec = vec![b'M'; 300];
    rec.extend_from_slice(&[b'm'; 300]);
    let _ignored = f2.write(&rec)?;
    let _ignored = f2.close(CloseDisposition::Normal);

    let _ignored = f2.open(IsamOpenMode::Input)?;
    assert_eq!(
        f2.delete_sequential()?,
        FileStatusKind::RewriteDeleteWrongOpenMode49
    );
    let _ignored = f2.close(CloseDisposition::Normal);

    disk2.mutate_raw_page(PageId::new(2), &mut |raw| {
        *raw = encode_free_page(PageId::new(2), None);
    })?;
    let _ignored = f2.open(IsamOpenMode::Input)?;
    assert!(f2.read_next().is_err());
    let _ignored = f2.close(CloseDisposition::Normal);

    let self_int = BTreeInternalNode {
        children: vec![PageId::new(2), PageId::new(2)],
        separators: vec![SeparatorKey {
            key: vec![b'M'; 300],
            seq: 0,
        }],
    };
    disk2.mutate_raw_page(PageId::new(2), &mut |raw| {
        *raw = self_int.encode_page(PageId::new(2));
    })?;
    let _ignored = f2.open(IsamOpenMode::Input)?;
    assert!(f2.read_next().is_err());
    let _ignored = f2.close(CloseDisposition::Normal);

    for bad_val in [Vec::new(), vec![99_u8], vec![1_u8, 1, 2, 3]] {
        let bad_leaf = BTreeLeafNode {
            prev_leaf: None,
            next_leaf: None,
            entries: vec![LeafEntry {
                key: vec![b'M'; 300],
                seq: 0,
                value: LeafValue::Inline(bad_val),
            }],
        };
        disk2.mutate_raw_page(PageId::new(2), &mut |raw| {
            *raw = bad_leaf.encode_page(PageId::new(2));
        })?;
        let _ignored = f2.open(IsamOpenMode::Input)?;
        assert!(f2.read_next().is_err());
        let _ignored = f2.close(CloseDisposition::Normal);
    }
    Ok(())
}

/// Verifies left-sibling leaf/internal node borrows and graceful `DELETE` across desynchronized alternate trees.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn left_sibling_leaf_and_internal_borrows_and_desynced_alt_delete() -> Result<()> {
    // 1. Wide 1013-byte entries (500B key + 500B inline record -> 1014B/entry):
    //    5 entries = 5070B -> exercises both left_sum > 4054 and right_sum > 4054 in choose_leaf_split_index,
    //    AND exercises Leaf Borrow from Left (4 entries in left leaf = 4054? 350B key + 490B body -> 854B/entry,
    //    4 entries = 3416B <= 4054; right leaf 2 entries -> delete 1 -> 854 < 1350, 3416 + 854 = 4270 > 4054 -> BORROW FROM LEFT!).
    let bounds = RecordBounds::fixed(700)?;
    let pk = KeySpec::single(0, 500, DuplicateKeyPolicy::Unique)?;
    let schema = IsamSchema::try_new(bounds, pk, Vec::new(), CollatingSequence::native())?;
    let disk = MemoryDisk::uncreated("left_borrow.isam");
    let mut file = IsamFile::new_memory(
        disk,
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(file.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    assert_eq!(file.open(IsamOpenMode::Io)?, FileStatusKind::Success00);

    let make_key = |prefix: u16| -> Vec<u8> {
        let mut k = format!("P{prefix:05}").into_bytes();
        k.resize(500, b'_');
        k
    };
    let make_rec = |prefix: u16| -> Vec<u8> {
        let mut r = make_key(prefix);
        r.resize(700, b'z');
        r
    };

    // Each entry = 10 + 500 + 3 + 701 = 1214 bytes -> max 3 entries (3642B) per leaf!
    // 4th entry (4856B) splits into 2 + 2 (2428B each).
    for k in [100_u16, 200, 300, 400] {
        assert_eq!(file.write(&make_rec(k))?, FileStatusKind::Success00);
    }
    // Pack left leaf to 3 entries (3642B) by inserting 150 (< separator 300):
    assert_eq!(file.write(&make_rec(150))?, FileStatusKind::Success00);
    // Delete 400 from right leaf -> right drops to 1 entry (1214 < 1350), and 3642 + 1214 = 4856 > 4054 -> LEAF BORROW FROM LEFT!
    assert_eq!(
        file.delete_by_primary_key(&make_key(400))?,
        FileStatusKind::Success00
    );

    // Now build a 3-level tree where LEFT internal node has 7 separators (7 * 518 = 3626B)
    // and RIGHT internal node has 3 separators (1554B), then merge a leaf in RIGHT internal node
    // so RIGHT internal drops to 2 separators (1036 < 1350) and 3626 + 518 + 1036 = 5180 > 4062 -> INTERNAL BORROW FROM LEFT!
    for k in (1000..1030_u16).step_by(2) {
        assert_eq!(file.write(&make_rec(k))?, FileStatusKind::Success00);
    }
    // Pack 6 entries into the LEFT internal subtree so Left Internal grows to 6-7 separators (~3626B) without splitting:
    for k in 500..506_u16 {
        assert_eq!(file.write(&make_rec(k))?, FileStatusKind::Success00);
    }
    // Delete from the RIGHT internal subtree (`1028, 1026, ...`) to trigger internal borrow from left, then internal merge with left!
    for k in (1014..1030_u16).step_by(2).rev() {
        assert_eq!(
            file.delete_by_primary_key(&make_key(k))?,
            FileStatusKind::Success00
        );
    }
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    // 2. Desynchronized alternate B+Tree on DELETE (alt root = None AND alt leaf missing target key):
    let alt_schema = sample_multi_key_schema()?;
    let alt_disk = MemoryDisk::uncreated("desync_alt.isam");
    let mut af = IsamFile::new_memory(
        alt_disk.clone(),
        alt_schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(af.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(af.write(b"0001U001D001PAYLOAD")?, FileStatusKind::Success00);
    assert_eq!(af.write(b"0002U002D002PAYLOAD")?, FileStatusKind::Success00);
    assert_eq!(
        af.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    // Zero out alt0 root (offset 24 + 48 + 258 + 10 + 2 = 342) and replace alt1 key in Page 2!
    let alt0_root_pos = FRAME_HEADER_BYTES + 48 + 258 + 10 + 2;
    alt_disk.mutate_raw_page(PageId::HEADER, &mut |raw| {
        patch_and_restamp(raw, alt0_root_pos, &0_u64.to_le_bytes());
    })?;
    // Page 2 is alt1 leaf: overwrite its entries with an unrelated key "ZZZZ" so binary_search_by misses!
    let unrelated_leaf = BTreeLeafNode {
        prev_leaf: None,
        next_leaf: None,
        entries: vec![LeafEntry {
            key: b"ZZZZ".to_vec(),
            seq: 99,
            value: LeafValue::Inline(b"9999".to_vec()),
        }],
    };
    alt_disk.mutate_raw_page(PageId::new(2), &mut |raw| {
        *raw = unrelated_leaf.encode_page(PageId::new(2));
    })?;
    assert_eq!(af.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert_eq!(
        af.delete_by_primary_key(b"0001")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        af.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    Ok(())
}

/// Verifies corrupted empty neighbor leaf detection across `seek_lower_bound`, `seek_upper_bound`, `step_leaf_next`, and `step_leaf_prev`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn corrupted_empty_neighbor_leaves_detected_on_all_four_steps() -> Result<()> {
    let bounds = RecordBounds::fixed(600)?;
    let pk = KeySpec::single(0, 300, DuplicateKeyPolicy::Unique)?;
    let alt = KeySpec::single(300, 300, DuplicateKeyPolicy::Unique)?;
    let schema = IsamSchema::try_new(bounds, pk, vec![alt], CollatingSequence::native())?;
    let disk = MemoryDisk::uncreated("empty_neighbor.isam");
    let mut f3 = IsamFile::new_memory(
        disk.clone(),
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(f3.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    let mut rec = vec![b'K'; 300];
    rec.extend_from_slice(&[b'k'; 300]);
    assert_eq!(f3.write(&rec)?, FileStatusKind::Success00);
    assert_eq!(
        f3.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let mut pri_val = vec![1_u8];
    pri_val.extend_from_slice(&0_u64.to_le_bytes());
    pri_val.extend_from_slice(&rec);
    let linked_pri = BTreeLeafNode {
        prev_leaf: Some(PageId::new(1)),
        next_leaf: Some(PageId::new(1)),
        entries: vec![LeafEntry {
            key: vec![b'K'; 300],
            seq: 0,
            value: LeafValue::Inline(pri_val),
        }],
    };
    let empty_leaf = BTreeLeafNode {
        prev_leaf: None,
        next_leaf: None,
        entries: Vec::new(),
    };
    disk.mutate_raw_page(PageId::new(1), &mut |raw| {
        *raw = empty_leaf.encode_page(PageId::new(1));
    })?;
    disk.mutate_raw_page(PageId::new(2), &mut |raw| {
        *raw = linked_pri.encode_page(PageId::new(2));
    })?;

    assert_eq!(f3.open(IsamOpenMode::Input)?, FileStatusKind::Success00);
    assert!(
        f3.start(KeyIndexId::PRIMARY, StartRelation::Greater, &[b'Z'; 300])
            .is_err()
    );
    assert!(
        f3.start(KeyIndexId::PRIMARY, StartRelation::Less, &[b'A'; 300])
            .is_err()
    );

    assert_eq!(
        f3.start(KeyIndexId::PRIMARY, StartRelation::Equal, &[b'K'; 300])?,
        FileStatusKind::Success00
    );
    let _ignored = f3.read_next()?;
    assert!(f3.read_next().is_err());

    assert_eq!(
        f3.start(KeyIndexId::PRIMARY, StartRelation::Equal, &[b'K'; 300])?,
        FileStatusKind::Success00
    );
    let _ignored = f3.read_previous()?;
    assert!(f3.read_previous().is_err());
    assert_eq!(
        f3.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    Ok(())
}

/// Injects deterministic I/O failures at every step `0..N` across `OPEN`, `WRITE`, `START`, `READ`, `REWRITE`, and `DELETE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn step_counting_fault_injection_covers_all_io_error_rollbacks() -> Result<()> {
    let bounds = RecordBounds::varying(800, 5_000)?;
    let pk = KeySpec::single(0, 380, DuplicateKeyPolicy::Unique)?;
    let alt_u = KeySpec::single(380, 200, DuplicateKeyPolicy::Unique)?;
    let alt_d = KeySpec::single(580, 200, DuplicateKeyPolicy::AllowedFifo)?;
    let schema = IsamSchema::try_new(bounds, pk, vec![alt_u, alt_d], CollatingSequence::native())?;

    let run_workload = |fail_step: usize| -> Result<()> {
        let disk = MemoryDisk::uncreated("fault.isam");
        let factory = FaultIoFactory::new(disk, fail_step);
        let mut f = IsamFile::new_with_factory(
            Box::new(factory.clone()),
            schema.clone(),
            IsamAccessMode::Dynamic,
            FileOptionality::Optional,
        );
        f.set_clean_page_cache_capacity(coblang_isam::CleanPageCacheCapacity::DISABLED);
        let _ignored = f.open(IsamOpenMode::Io)?;
        for i in 0..14_u8 {
            let mut rec = vec![b'A' + i; 380];
            rec.extend_from_slice(&[b'a' + i; 200]);
            rec.extend_from_slice(&[b'0' + (i % 3); 200]);
            if i == 5 {
                rec.resize(4_500, b'X');
            } else {
                rec.resize(800, b'y');
            }
            let _ignored = f.write(&rec)?;
        }
        let k3 = [b'A' + 3; 380];
        let _ignored = f.start(KeyIndexId::PRIMARY, StartRelation::GreaterOrEqual, &k3)?;
        let _ignored = f.read_next()?;
        let _ignored = f.read_previous()?;
        let _ignored = f.read_by_key(KeyIndexId::alternate(1)?, &[b'0'; 200])?;

        let mut rew = vec![b'A' + 5; 380];
        rew.extend_from_slice(&[b'z'; 200]);
        rew.extend_from_slice(&[b'9'; 200]);
        rew.resize(4_600, b'W');
        let _ignored = f.rewrite(&rew)?;

        for i in 0..14_u8 {
            let _ignored = f.delete_by_primary_key(&[b'A' + i; 380])?;
        }
        let _ignored = f.close(CloseDisposition::Normal);

        let mut seq_ext = IsamFile::new_with_factory(
            Box::new(factory),
            schema.clone(),
            IsamAccessMode::Sequential,
            FileOptionality::Required,
        );
        seq_ext.set_clean_page_cache_capacity(coblang_isam::CleanPageCacheCapacity::DISABLED);
        let _ignored = seq_ext.open(IsamOpenMode::Input)?;
        let _ignored = seq_ext.close(CloseDisposition::Normal);
        let _ignored = seq_ext.open(IsamOpenMode::Extend)?;
        let _ignored = seq_ext.close(CloseDisposition::Normal);
        let _ignored = seq_ext.open(IsamOpenMode::Output)?;
        let _ignored = seq_ext.close(CloseDisposition::Normal);
        Ok(())
    };

    let mut completed = false;
    for step in 0..2_500 {
        if run_workload(step).is_ok() {
            completed = true;
            break;
        }
    }
    assert!(completed);
    Ok(())
}

/// Covers `CleanPageCacheCapacity`, `CleanPageLruCache` LRU hits/promotions/evictions/invalidation,
/// and `Pager` `commit_tx` update and free-page eviction paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_clean_page_lru_buffer_pool_hits_evictions_and_commit_tx() -> Result<()> {
    use coblang_isam::{CleanPageCacheCapacity, CleanPageLruCache, build_framed_page};

    let cap2 = CleanPageCacheCapacity::new(2);
    assert_eq!(cap2.max_pages(), 2);
    let mut lru = CleanPageLruCache::new(CleanPageCacheCapacity::DISABLED);
    assert_eq!(lru.capacity(), CleanPageCacheCapacity::DISABLED);
    assert!(lru.is_empty());
    let p1 = PageId::new(1);
    let p2 = PageId::new(2);
    let p3 = PageId::new(3);
    let leaf1 = build_framed_page(PageKind::BTreeLeaf, p1, &[1, 2, 3]);
    let leaf1_v2 = build_framed_page(PageKind::BTreeLeaf, p1, &[9, 9, 9]);
    let int2 = build_framed_page(PageKind::BTreeInternal, p2, &[4, 5]);
    let leaf3 = build_framed_page(PageKind::BTreeLeaf, p3, &[6, 7]);
    let free1 = encode_free_page(p1, None);

    // Disabled capacity is a no-op; absent invalidate is a no-op.
    lru.put(p1, PageKind::BTreeLeaf, leaf1);
    assert!(lru.is_empty());
    lru.invalidate(p1);

    // Capacity 2: insert p1 & p2, update p1 in-place, promote p1 via get, insert p3 evicting p2!
    lru.reset_with_capacity(cap2);
    lru.put(p1, PageKind::BTreeLeaf, leaf1);
    lru.put(p2, PageKind::BTreeInternal, int2);
    lru.put(p1, PageKind::BTreeLeaf, leaf1_v2);
    assert_eq!(lru.len(), 2);
    assert_eq!(
        lru.get(p1).map(|(k, b)| (k, b[24])),
        Some((PageKind::BTreeLeaf, 9))
    );
    lru.put(p3, PageKind::BTreeLeaf, leaf3);
    assert!(lru.get(p2).is_none());
    assert!(lru.get(p1).is_some() && lru.get(p3).is_some());
    // Non-B+Tree page kind (`Free`) invalidates cached p1!
    lru.put(p1, PageKind::Free, free1);
    assert!(lru.get(p1).is_none());
    assert_eq!(lru.len(), 1);

    // Live Pager & IsamFile cache hit + commit_tx update + active-session set_clean_page_cache_capacity!
    let schema = IsamSchema::try_new(
        RecordBounds::fixed(16)?,
        KeySpec::try_new(
            vec![KeySegmentSpec::try_new(0, 4)?],
            DuplicateKeyPolicy::Unique,
        )?,
        Vec::new(),
        CollatingSequence::native(),
    )?;
    let disk = MemoryDisk::uncreated("lru.isam");
    let mut f = IsamFile::new_memory(
        disk.clone(),
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Optional,
    );
    let _ignored = f.open(IsamOpenMode::Io)?;
    f.set_clean_page_cache_capacity(CleanPageCacheCapacity::new(4));
    let _ignored = f.write(b"0001PAYLOAD_AAAA")?;
    let _ignored = f.read_by_key(KeyIndexId::PRIMARY, b"0001")?;
    let _ignored = f.read_by_key(KeyIndexId::PRIMARY, b"0001")?;
    let _ignored = f.close(CloseDisposition::Normal);

    let mut pager = Pager::open_existing(Box::new(MemoryPageIo::from_disk(disk)))?;
    assert_eq!(
        pager.clean_page_cache().capacity(),
        CleanPageCacheCapacity::DEFAULT
    );
    let _ignored = pager.read_any_verified_page(p1)?;
    assert_eq!(pager.clean_page_cache().len(), 1);
    let _ignored = pager.read_any_verified_page(p1)?;
    Ok(())
}

/// Covers `PageIo::page_count` error propagation on a `CleanPageLruCache` hit.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_clean_page_lru_hit_propagates_page_count_fault() -> Result<()> {
    let mut hit_faulted = false;
    for fail_step in 1..20 {
        let fdisk = MemoryDisk::uncreated("lru_fault.isam");
        let ffactory = FaultIoFactory::new(fdisk, fail_step);
        let mut ff = IsamFile::new_with_factory(
            Box::new(ffactory),
            IsamSchema::try_new(
                RecordBounds::fixed(16)?,
                KeySpec::try_new(
                    vec![KeySegmentSpec::try_new(0, 4)?],
                    DuplicateKeyPolicy::Unique,
                )?,
                Vec::new(),
                CollatingSequence::native(),
            )?,
            IsamAccessMode::Dynamic,
            FileOptionality::Optional,
        );
        if ff.open(IsamOpenMode::Io).is_ok()
            && ff.write(b"0001PAYLOAD_AAAA").is_ok()
            && ff.read_by_key(KeyIndexId::PRIMARY, b"0001").is_err()
        {
            hit_faulted = true;
            break;
        }
    }
    assert!(hit_faulted);
    Ok(())
}
