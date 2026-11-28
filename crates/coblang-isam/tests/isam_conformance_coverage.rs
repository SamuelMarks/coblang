//! Conformance coverage tests for `coblang-isam` sparse keys, collation overrides, relaxed
//! `keycheck=off` remapping, `DuplicateStatusPolicy`, `reopen_after_rollback`, header extended
//! key serialization, and B+Tree leaf underflow non-borrow boundaries.

use coblang_common::{FileStatusKind, Result};
use coblang_isam::{
    CloseDisposition, CollatingId, CollatingSequence, DuplicateKeyPolicy, DuplicateStatusPolicy,
    FRAME_HEADER_BYTES, FileHeaderState, FileOptionality, IsamAccessMode, IsamFile, IsamOpenMode,
    IsamSchema, KeyIndexId, KeySpec, KeySuppression, MAX_KEY_BYTES, MemoryDisk, PAGE_SIZE, PageId,
    RecordBounds, StartRelation, compute_page_crc32,
};

/// Recomputes and stamps the page CRC32 checksum at bytes `12..16` after mutating `page`.
///
/// # Arguments
///
/// * `page` - Mutable 4096-byte `COBLISAM` page buffer.
fn restamp_crc(page: &mut [u8; PAGE_SIZE]) {
    let crc = compute_page_crc32(page);
    if let Some(dst) = page.get_mut(12..16) {
        dst.copy_from_slice(&crc.to_le_bytes());
    }
}

/// Tests `KeySuppression`, per-key collation overrides, schema merging, and header extra codecs.
#[test]
fn key_suppression_collation_schema_merge_and_header_extra_codecs() -> Result<()> {
    let mut rev_weights = [0_u8; 256];
    for (idx, slot) in rev_weights.iter_mut().enumerate() {
        *slot = 255_u8.saturating_sub(u8::try_from(idx).unwrap_or(0));
    }
    let rev_col = CollatingSequence::custom(CollatingId::new(7), rev_weights);

    let pk = KeySpec::single(0, 4, DuplicateKeyPolicy::Unique)?
        .with_collation(false)
        .with_suppression(KeySuppression::None);
    assert_eq!(pk.suppression(), &KeySuppression::None);
    assert!(!pk.is_suppressed(b"0000"));

    let ak_star = KeySpec::single(4, 4, DuplicateKeyPolicy::AllowedFifo)?
        .with_collating_override(rev_col.clone())
        .with_suppression(KeySuppression::WhenAllByte(b'*'));
    assert!(ak_star.collating_override().is_some());
    assert!(!ak_star.is_suppressed(b""));
    assert!(ak_star.is_suppressed(b"****"));
    assert!(!ak_star.is_suppressed(b"***A"));

    let ak_pat = KeySpec::single(8, 4, DuplicateKeyPolicy::Unique)?
        .with_suppression(KeySuppression::WhenExactPadded(b"NULL".to_vec()));
    assert!(ak_pat.is_suppressed(b"NULL"));
    assert!(!ak_pat.is_suppressed(b"NULX"));
    assert!(!ak_pat.is_suppressed(b""));

    let ak_empty_pat = KeySpec::single(8, 4, DuplicateKeyPolicy::Unique)?
        .with_suppression(KeySuppression::WhenExactPadded(Vec::new()));
    assert!(!ak_empty_pat.is_suppressed(b"NULL"));

    let bounds = RecordBounds::fixed(16)?;
    let schema = IsamSchema::try_new(
        bounds,
        pk.clone(),
        vec![ak_star.clone(), ak_pat.clone()],
        CollatingSequence::native(),
    )?;

    assert_eq!(schema.encode_key_for_spec(&pk, b"AB12"), b"AB12");
    assert_eq!(
        schema.encode_key_for_spec(&ak_star, b"AB12"),
        rev_col.encode_key(b"AB12")
    );
    assert_eq!(schema.encode_key_for_spec(&ak_pat, b"AB12"), b"AB12");

    // `is_compatible_with`: identical layout but different collating ID -> false.
    let diff_col_schema = IsamSchema::try_new(
        bounds,
        pk.clone(),
        vec![ak_star.clone(), ak_pat.clone()],
        rev_col,
    )?;
    assert!(!schema.is_compatible_with(&diff_col_schema));
    assert!(!schema.is_compatible_for_input(&diff_col_schema));

    // `merged_effective_schema`: primary mismatch, unmatched alternate, and valid subset remap.
    let bad_pk_schema = IsamSchema::try_new(
        bounds,
        KeySpec::single(0, 6, DuplicateKeyPolicy::Unique)?,
        Vec::new(),
        CollatingSequence::native(),
    )?;
    assert!(bad_pk_schema.merged_effective_schema(&schema).is_none());

    let unmatched_alt = IsamSchema::try_new(
        bounds,
        pk.clone(),
        vec![KeySpec::single(12, 4, DuplicateKeyPolicy::Unique)?],
        CollatingSequence::native(),
    )?;
    assert!(unmatched_alt.merged_effective_schema(&schema).is_none());

    let diff_alt_same_cnt = IsamSchema::try_new(
        bounds,
        pk.clone(),
        vec![ak_star, KeySpec::single(12, 4, DuplicateKeyPolicy::Unique)?],
        CollatingSequence::native(),
    )?;
    assert!(!schema.is_compatible_with(&diff_alt_same_cnt));

    let dup_decl_alt = IsamSchema::try_new(
        bounds,
        pk.clone(),
        vec![ak_pat.clone(), ak_pat.clone()],
        CollatingSequence::native(),
    )?;
    assert!(dup_decl_alt.merged_effective_schema(&schema).is_none());

    let subset_decl = IsamSchema::try_new(bounds, pk, vec![ak_pat], CollatingSequence::native())?;
    assert!(subset_decl.is_compatible_for_input(&schema));
    let Some((_, remap)) = subset_decl.merged_effective_schema(&schema) else {
        return Ok(());
    };
    assert_eq!(remap, vec![KeyIndexId::alternate(1)?]);
    Ok(())
}

/// Tests `FileHeaderState` extended key round-trip and `decode_key_extra` corruption checks.
#[test]
fn header_extra_key_metadata_roundtrip_and_corruption_checks() -> Result<()> {
    let pk = KeySpec::single(0, 4, DuplicateKeyPolicy::Unique)?
        .with_collation(false)
        .with_suppression(KeySuppression::None);
    let ak_star = KeySpec::single(4, 4, DuplicateKeyPolicy::AllowedFifo)?
        .with_suppression(KeySuppression::WhenAllByte(b'*'));
    let ak_pat = KeySpec::single(8, 4, DuplicateKeyPolicy::Unique)?
        .with_suppression(KeySuppression::WhenExactPadded(b"NULL".to_vec()));
    let schema = IsamSchema::try_new(
        RecordBounds::fixed(16)?,
        pk,
        vec![ak_star, ak_pat],
        CollatingSequence::native(),
    )?;

    // Header round-trip & `decode_key_extra` corruption branches.
    let hdr = FileHeaderState::new_empty(schema);
    let raw = hdr.encode_page();
    let decoded = FileHeaderState::decode_page(&raw, "hdr.idx")?;
    assert!(!decoded.schema.primary_key().applies_collation());
    assert_eq!(
        decoded
            .schema
            .alternate_keys()
            .first()
            .map(KeySpec::suppression),
        Some(&KeySuppression::WhenAllByte(b'*'))
    );
    assert_eq!(
        decoded
            .schema
            .alternate_keys()
            .get(1)
            .map(KeySpec::suppression),
        Some(&KeySuppression::WhenExactPadded(b"NULL".to_vec()))
    );

    let extra_off = FRAME_HEADER_BYTES + 52 + 256 + 10 + 2 + 36;

    let mut bad_apply = raw;
    if let Some(b) = bad_apply.get_mut(extra_off) {
        *b = 9;
    }
    restamp_crc(&mut bad_apply);
    assert!(FileHeaderState::decode_page(&bad_apply, "hdr.idx").is_err());

    let mut bad_sup_tag = raw;
    if let Some(b) = bad_sup_tag.get_mut(extra_off + 1) {
        *b = 99;
    }
    restamp_crc(&mut bad_sup_tag);
    assert!(FileHeaderState::decode_page(&bad_sup_tag, "hdr.idx").is_err());

    let mut bad_sup_len = raw;
    if let Some(s) = bad_sup_len.get_mut(extra_off + 1..extra_off + 4) {
        s.copy_from_slice(&[2, 0x01, 0x02]);
    }
    restamp_crc(&mut bad_sup_len);
    assert!(FileHeaderState::decode_page(&bad_sup_len, "hdr.idx").is_err());

    let _ = PageId::HEADER;
    Ok(())
}

/// Tests sparse alternate key `WRITE`/`START`/`READ`/`REWRITE`/`DELETE`, `DuplicateStatusPolicy`,
/// `strict_keycheck = false`, and `reopen_after_rollback` across all open modes.
#[test]
fn sparse_keys_gnu_dup_policy_relaxed_keycheck_and_rollback_reopen() -> Result<()> {
    let bounds = RecordBounds::fixed(12)?;
    let pk = KeySpec::single(0, 4, DuplicateKeyPolicy::Unique)?;
    let ak_dup = KeySpec::single(4, 4, DuplicateKeyPolicy::AllowedFifo)?
        .with_suppression(KeySuppression::WhenAllByte(b'*'));
    let ak_uniq = KeySpec::single(8, 4, DuplicateKeyPolicy::Unique)?
        .with_suppression(KeySuppression::WhenAllByte(b' '));
    let phys_schema = IsamSchema::try_new(
        bounds,
        pk.clone(),
        vec![ak_dup, ak_uniq],
        CollatingSequence::native(),
    )?;

    let disk = MemoryDisk::uncreated("sparse.idx");
    let mut file = IsamFile::new_memory(
        disk.clone(),
        phys_schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );

    assert_eq!(file.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(file.write(b"0001****    ")?, FileStatusKind::Success00);
    assert_eq!(file.write(b"0002AAAAU002")?, FileStatusKind::Success00);
    assert_eq!(
        file.write(b"0003AAAAU003")?,
        FileStatusKind::SuccessDuplicateKey02
    );
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    assert_eq!(file.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    let alt0 = KeyIndexId::alternate(0)?;
    for bad_k in [&b"****"[..], &b"**"[..]] {
        assert_eq!(
            file.start(alt0, StartRelation::Equal, bad_k)?,
            FileStatusKind::RecordNotFound23
        );
    }
    assert_eq!(
        file.read_by_key(alt0, b"****")?.0,
        FileStatusKind::RecordNotFound23
    );

    assert_eq!(
        file.read_by_key(alt0, b"AAAA")?.0,
        FileStatusKind::SuccessDuplicateKey02
    );
    file.set_duplicate_status_policy(DuplicateStatusPolicy::GnuBdb);
    assert_eq!(
        file.read_by_key(alt0, b"AAAA")?.0,
        FileStatusKind::Success00
    );
    assert_eq!(file.rewrite(b"0002AAAAU002")?, FileStatusKind::Success00);
    file.set_duplicate_status_policy(DuplicateStatusPolicy::Iso85);
    assert_eq!(
        file.rewrite(b"0002AAAAU002")?,
        FileStatusKind::SuccessDuplicateKey02
    );

    assert_eq!(
        file.rewrite(b"0001****U002")?,
        FileStatusKind::DuplicateKey22
    );
    assert_eq!(file.rewrite(b"0001****U001")?, FileStatusKind::Success00);
    assert_eq!(
        file.rewrite(b"0001AAAA    ")?,
        FileStatusKind::SuccessDuplicateKey02
    );
    assert_eq!(file.rewrite(b"0001BBBBU009")?, FileStatusKind::Success00);
    assert_eq!(file.rewrite(b"0001BBBBU009")?, FileStatusKind::Success00);
    assert_eq!(file.rewrite(b"0001****    ")?, FileStatusKind::Success00);
    assert_eq!(
        file.delete_by_primary_key(b"0001")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.delete_by_primary_key(b"0003")?,
        FileStatusKind::Success00
    );

    for m in [IsamOpenMode::Input, IsamOpenMode::Io, IsamOpenMode::Output] {
        assert_eq!(file.reopen_after_rollback(m)?, FileStatusKind::Success00);
    }
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let mut seq_file = IsamFile::new_memory(
        disk,
        phys_schema,
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    assert_eq!(
        seq_file.reopen_after_rollback(IsamOpenMode::Extend)?,
        FileStatusKind::Success00
    );
    assert_eq!(
        seq_file.reopen_after_rollback(IsamOpenMode::Output)?,
        FileStatusKind::Success00
    );
    let _ = seq_file.close(CloseDisposition::Normal);
    Ok(())
}

/// Tests `strict_keycheck = false` subset remapping, attribute conflicts, and unique `rewrite` lookup.
#[test]
fn relaxed_keycheck_remapping_and_unique_alt_rewrite() -> Result<()> {
    let bounds = RecordBounds::fixed(12)?;
    let pk = KeySpec::single(0, 4, DuplicateKeyPolicy::Unique)?;
    let ak_dup = KeySpec::single(4, 4, DuplicateKeyPolicy::AllowedFifo)?;
    let ak_uniq = KeySpec::single(8, 4, DuplicateKeyPolicy::Unique)?;
    let phys_schema = IsamSchema::try_new(
        bounds,
        pk.clone(),
        vec![ak_dup, ak_uniq],
        CollatingSequence::native(),
    )?;
    let disk = MemoryDisk::uncreated("rk.idx");
    let mut seed = IsamFile::new_memory(
        disk.clone(),
        phys_schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(seed.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(seed.write(b"0002AAAAU002")?, FileStatusKind::Success00);
    assert_eq!(
        seed.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let alt0 = KeyIndexId::alternate(0)?;
    let alt1 = KeyIndexId::alternate(1)?;

    let subset_schema = IsamSchema::try_new(
        bounds,
        pk.clone(),
        vec![KeySpec::single(8, 4, DuplicateKeyPolicy::Unique)?],
        CollatingSequence::native(),
    )?;
    let mut sub_file = IsamFile::new_memory(
        disk.clone(),
        subset_schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    sub_file.set_strict_keycheck(false);
    assert_eq!(sub_file.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    let (st, rec_opt) = sub_file.read_by_key(alt0, b"U002")?;
    assert_eq!(st, FileStatusKind::Success00);
    assert_eq!(rec_opt.as_deref(), Some(b"0002AAAAU002".as_slice()));
    assert!(sub_file.read_by_key(alt1, b"U002").is_err());
    assert!(sub_file.start(alt1, StartRelation::Equal, b"U002").is_err());
    let _ = sub_file.close(CloseDisposition::Normal);

    let mismatch_schema = IsamSchema::try_new(
        bounds,
        KeySpec::single(0, 6, DuplicateKeyPolicy::Unique)?,
        Vec::new(),
        CollatingSequence::native(),
    )?;
    let mut bad_file = IsamFile::new_memory(
        disk.clone(),
        mismatch_schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    bad_file.set_strict_keycheck(false);
    assert_eq!(
        bad_file.open(IsamOpenMode::Input)?,
        FileStatusKind::AttributeConflict39
    );
    assert_eq!(
        bad_file.reopen_after_rollback(IsamOpenMode::Io)?,
        FileStatusKind::AttributeConflict39
    );

    let col_mismatch_schema = IsamSchema::try_new(
        bounds,
        pk,
        Vec::new(),
        CollatingSequence::custom(CollatingId::new(99), [0_u8; 256]),
    )?;
    let mut bad_col = IsamFile::new_memory(
        disk,
        col_mismatch_schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    bad_col.set_strict_keycheck(false);
    assert_eq!(
        bad_col.open(IsamOpenMode::Io)?,
        FileStatusKind::AttributeConflict39
    );
    Ok(())
}

/// Tests `count_key_up_to_two` when `seek_lower_bound` lands on a strictly greater alternate key.
#[test]
fn unique_alt_rewrite_seek_greater_key_boundary() -> Result<()> {
    let disk2 = MemoryDisk::uncreated("k2.idx");
    let s2 = IsamSchema::try_new(
        RecordBounds::fixed(8)?,
        KeySpec::single(0, 4, DuplicateKeyPolicy::Unique)?,
        vec![KeySpec::single(4, 4, DuplicateKeyPolicy::Unique)?],
        CollatingSequence::native(),
    )?;
    let mut f2 = IsamFile::new_memory(
        disk2,
        s2,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(f2.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(f2.write(b"0001ZZZZ")?, FileStatusKind::Success00);
    assert_eq!(f2.write(b"0002BBBB")?, FileStatusKind::Success00);
    assert_eq!(
        f2.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    assert_eq!(f2.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert_eq!(f2.rewrite(b"0002MMMM")?, FileStatusKind::Success00);
    assert_eq!(
        f2.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    Ok(())
}

/// Exercises `rebalance_leaf_underflow` borrow and non-borrow boundaries on variable-length leaves.
#[test]
fn leaf_underflow_borrow_and_oversized_sibling_boundaries() -> Result<()> {
    let _ = MAX_KEY_BYTES;
    let bounds = RecordBounds::varying(520, 2040)?;
    let pk = KeySpec::single(0, 512, DuplicateKeyPolicy::Unique)?;
    let schema = IsamSchema::try_new(bounds, pk, Vec::new(), CollatingSequence::native())?;
    let disk = MemoryDisk::uncreated("ub.idx");
    let mut file = IsamFile::new_memory(
        disk,
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(file.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    let make_rec = |prefix: u8, total_len: usize| -> Vec<u8> {
        let mut v = vec![b'A'; total_len];
        for b in v.iter_mut().take(512) {
            *b = prefix;
        }
        v
    };
    assert_eq!(file.write(&make_rec(b'1', 600))?, FileStatusKind::Success00);
    assert_eq!(file.write(&make_rec(b'2', 600))?, FileStatusKind::Success00);
    assert_eq!(
        file.write(&make_rec(b'3', 1400))?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.write(&make_rec(b'4', 1400))?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    assert_eq!(file.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert_eq!(
        file.delete_by_primary_key(&vec![b'1'; 512])?,
        FileStatusKind::Success00
    );
    assert_eq!(
        file.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    Ok(())
}

/// Exercises `KeyNumericOrdering` variants in `encode_key_for_spec` and `FileHeaderState` page round-trips.
#[test]
fn numeric_key_orderings_and_header_extra_round_trip() -> Result<()> {
    use coblang_isam::KeyNumericOrdering;

    let bounds = RecordBounds::fixed(16)?;
    let pk = KeySpec::single(0, 4, DuplicateKeyPolicy::Unique)?
        .with_collation(false)
        .with_numeric_ordering(KeyNumericOrdering::UnsignedLittleEndian);
    let little_signed_key = KeySpec::single(4, 4, DuplicateKeyPolicy::AllowedFifo)?
        .with_collation(false)
        .with_numeric_ordering(KeyNumericOrdering::SignedLittleEndian);
    let big_signed_key = KeySpec::single(8, 4, DuplicateKeyPolicy::AllowedFifo)?
        .with_collation(false)
        .with_numeric_ordering(KeyNumericOrdering::SignedBigEndian);
    let schema = IsamSchema::try_new(
        bounds,
        pk.clone(),
        vec![little_signed_key.clone(), big_signed_key.clone()],
        CollatingSequence::native(),
    )?;

    assert_eq!(schema.encode_key_for_spec(&pk, b"\x01\x02"), vec![2, 1]);
    assert_eq!(
        schema.encode_key_for_spec(&little_signed_key, b""),
        [] as [u8; 0]
    );
    assert_eq!(
        schema.encode_key_for_spec(&little_signed_key, b"\x01\x80"),
        vec![0x00, 0x01]
    );
    assert_eq!(
        schema.encode_key_for_spec(&big_signed_key, b""),
        [] as [u8; 0]
    );
    assert_eq!(
        schema.encode_key_for_spec(&big_signed_key, b"\x80\x01"),
        vec![0x00, 0x01]
    );

    let hdr = FileHeaderState::new_empty(schema);
    let raw = hdr.encode_page();
    let decoded = FileHeaderState::decode_page(&raw, "num_ord.idx")?;
    assert_eq!(
        decoded.schema.primary_key().numeric_ordering(),
        KeyNumericOrdering::UnsignedLittleEndian
    );
    assert_eq!(decoded.schema.alternate_keys().len(), 2);
    Ok(())
}
