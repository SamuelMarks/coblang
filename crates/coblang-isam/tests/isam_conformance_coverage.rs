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
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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

    _ = PageId::HEADER;
    Ok(())
}

/// Tests sparse alternate key `WRITE`/`START`/`READ`/`REWRITE`/`DELETE`, `DuplicateStatusPolicy`,
/// `strict_keycheck = false`, and `reopen_after_rollback` across all open modes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
        pk,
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
    let _ignored = seq_file.close(CloseDisposition::Normal);
    Ok(())
}

/// Tests `strict_keycheck = false` subset remapping, attribute conflicts, and unique `rewrite` lookup.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
    let _ignored = sub_file.close(CloseDisposition::Normal);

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
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn leaf_underflow_borrow_and_oversized_sibling_boundaries() -> Result<()> {
    _ = MAX_KEY_BYTES;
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
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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

/// Step-counting [`coblang_isam::PageIo`] wrapper around [`coblang_isam::MemoryPageIo`].
#[derive(Debug)]
struct ConfFaultyPageIo {
    /// Underlying in-memory page I/O handle.
    inner: coblang_isam::MemoryPageIo,
    /// Shared countdown (`Some(0)` injects an I/O fault).
    countdown: std::rc::Rc<std::cell::Cell<Option<usize>>>,
}

impl ConfFaultyPageIo {
    /// Decrements `self.countdown` and injects an I/O fault when reaching `0`.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::IsamStorage`] when the countdown reaches `0`.
    fn tick(&self) -> Result<()> {
        if let Some(rem) = self.countdown.get() {
            if rem == 0 {
                self.countdown.set(None);
                return Err(coblang_common::CoblangError::IsamStorage {
                    path: String::from(coblang_isam::PageIo::path_label(&self.inner)),
                    page_id: 0,
                    message: String::from("injected btree PageIo fault"),
                });
            }
            self.countdown.set(Some(rem - 1));
        }
        Ok(())
    }
}

impl coblang_isam::PageIo for ConfFaultyPageIo {
    /// Returns the diagnostic path label.
    fn path_label(&self) -> &str {
        self.inner.path_label()
    }

    /// Injects a fault or queries `self.inner.page_count()`.
    fn page_count(&mut self) -> Result<u64> {
        self.tick()?;
        self.inner.page_count()
    }

    /// Injects a fault or reads `page_id`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target [`PageId`].
    /// * `buf` - Output 4096-byte buffer.
    fn read_raw_page(&mut self, page_id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        self.tick()?;
        self.inner.read_raw_page(page_id, buf)
    }

    /// Injects a fault or writes `page_id`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Target [`PageId`].
    /// * `buf` - Input 4096-byte buffer.
    fn write_raw_page(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()> {
        self.tick()?;
        self.inner.write_raw_page(page_id, buf)
    }

    /// Injects a fault or truncates `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `page_count` - Target page count.
    fn truncate_pages(&mut self, page_count: u64) -> Result<()> {
        self.tick()?;
        self.inner.truncate_pages(page_count)
    }

    /// Injects a fault or syncs `self.inner`.
    fn sync_data(&mut self) -> Result<()> {
        self.tick()?;
        self.inner.sync_data()
    }
}

/// [`coblang_isam::PageIoFactory`] producing [`ConfFaultyPageIo`] handles over [`MemoryDisk`].
#[derive(Debug, Clone)]
struct ConfFaultyIoFactory {
    /// Backing in-memory disk.
    disk: MemoryDisk,
    /// Shared fault countdown controller.
    countdown: std::rc::Rc<std::cell::Cell<Option<usize>>>,
}

impl coblang_isam::PageIoFactory for ConfFaultyIoFactory {
    /// Checks whether `self.disk` exists.
    fn exists(&self) -> bool {
        self.disk.exists()
    }

    /// Opens an existing [`ConfFaultyPageIo`] over `self.disk`.
    ///
    /// # Arguments
    ///
    /// * `_perm` - Access permission witness.
    fn open_existing(
        &self,
        _perm: coblang_isam::DiskAccessPerm,
    ) -> Result<Box<dyn coblang_isam::PageIo>> {
        Ok(Box::new(ConfFaultyPageIo {
            inner: self.disk.open_io()?,
            countdown: self.countdown.clone(),
        }))
    }

    /// Creates a truncated [`ConfFaultyPageIo`] over `self.disk`.
    fn create_truncated(&self) -> Result<Box<dyn coblang_isam::PageIo>> {
        self.disk.create_truncated();
        Ok(Box::new(ConfFaultyPageIo {
            inner: coblang_isam::MemoryPageIo::from_disk(self.disk.clone()),
            countdown: self.countdown.clone(),
        }))
    }
}

/// Verifies `BTreeLeafNode::decode_body` and `BTreeInternalNode::decode_body` payload truncation at byte 4072.
///
/// # Panics
///
/// Panics if any truncated leaf or internal payload unexpectedly decodes.
#[test]
fn crafted_leaf_and_internal_4072_boundary_truncation_errors() {
    use coblang_isam::{
        BTreeInternalNode, BTreeLeafNode, PAGE_PAYLOAD_BYTES, PageKind, build_framed_page,
    };

    for tag in [0_u8, 1_u8] {
        let mut tail = Vec::new();
        tail.extend_from_slice(&8_u16.to_le_bytes());
        tail.extend_from_slice(&250_u64.to_le_bytes());
        tail.extend_from_slice(&[250_u8; 8]);
        tail.push(tag);
        if tag == 0 {
            tail.extend_from_slice(&8_u16.to_le_bytes());
            tail.extend_from_slice(&[1_u8; 8]);
        } else {
            tail.extend_from_slice(&8_u32.to_le_bytes());
            tail.extend_from_slice(&2_u64.to_le_bytes());
        }
        for avail in 0..tail.len() {
            let target_prefix = PAGE_PAYLOAD_BYTES - 18 - avail;
            let mut body = Vec::with_capacity(PAGE_PAYLOAD_BYTES);
            body.extend_from_slice(&0_u64.to_le_bytes());
            body.extend_from_slice(&0_u64.to_le_bytes());
            body.extend_from_slice(&6_u16.to_le_bytes());
            for idx in 1..=4_u8 {
                body.extend_from_slice(&132_u16.to_le_bytes());
                body.extend_from_slice(&u64::from(idx).to_le_bytes());
                let mut k = vec![b'A'; 132];
                if let Some(first) = k.first_mut() {
                    *first = idx;
                }
                body.extend_from_slice(&k);
                body.push(0);
                body.extend_from_slice(&755_u16.to_le_bytes());
                body.extend_from_slice(&[0_u8; 755]);
            }
            let vlen5 = u16::try_from(target_prefix - 3600 - 14).unwrap_or(0);
            body.extend_from_slice(&1_u16.to_le_bytes());
            body.extend_from_slice(&5_u64.to_le_bytes());
            body.push(5);
            body.push(0);
            body.extend_from_slice(&vlen5.to_le_bytes());
            body.extend_from_slice(&vec![0_u8; usize::from(vlen5)]);
            body.extend_from_slice(tail.get(..avail).unwrap_or(&[]));
            let page = build_framed_page(PageKind::BTreeLeaf, PageId::new(1), &body);
            assert!(BTreeLeafNode::decode_body(&page, PageId::new(1), "t").is_err());
        }
    }

    let mut int_tail = Vec::new();
    int_tail.extend_from_slice(&8_u16.to_le_bytes());
    int_tail.extend_from_slice(&250_u64.to_le_bytes());
    int_tail.extend_from_slice(&2_u64.to_le_bytes());
    int_tail.extend_from_slice(&[250_u8; 8]);
    for avail in 0..int_tail.len() {
        let target_prefix = PAGE_PAYLOAD_BYTES - 10 - avail;
        let mut body = Vec::with_capacity(PAGE_PAYLOAD_BYTES);
        body.extend_from_slice(&17_u16.to_le_bytes());
        body.extend_from_slice(&1_u64.to_le_bytes());
        for idx in 1..=15_u8 {
            body.extend_from_slice(&240_u16.to_le_bytes());
            body.extend_from_slice(&u64::from(idx).to_le_bytes());
            body.extend_from_slice(&2_u64.to_le_bytes());
            let mut k = vec![b'A'; 240];
            if let Some(first) = k.first_mut() {
                *first = idx;
            }
            body.extend_from_slice(&k);
        }
        let klen16 = target_prefix - 3870 - 18;
        let klen16_u16 = u16::try_from(klen16).unwrap_or(1);
        body.extend_from_slice(&klen16_u16.to_le_bytes());
        body.extend_from_slice(&16_u64.to_le_bytes());
        body.extend_from_slice(&2_u64.to_le_bytes());
        let mut k16 = vec![b'A'; klen16];
        if let Some(first) = k16.first_mut() {
            *first = 16;
        }
        body.extend_from_slice(&k16);
        body.extend_from_slice(int_tail.get(..avail).unwrap_or(&[]));
        let page = build_framed_page(PageKind::BTreeInternal, PageId::new(1), &body);
        assert!(BTreeInternalNode::decode_body(&page, PageId::new(1), "t").is_err());
    }
}

/// Verifies `FileHeaderState::decode_page` payload truncation at byte 4072 across `decode_key_spec`, `decode_key_extra`, and `tx_generation`.
///
/// # Errors
///
/// Returns `CoblangError` if baseline 16-segment schema construction fails.
///
/// # Panics
///
/// Panics if any corrupted header page unexpectedly decodes.
#[test]
fn crafted_header_4072_boundary_and_extra_errors() -> Result<()> {
    use coblang_isam::{KeySegmentSpec, PAGE_PAYLOAD_BYTES, PageKind, build_framed_page};

    let mut segs = Vec::new();
    for i in 0..16_u32 {
        segs.push(KeySegmentSpec::try_new(i, 1)?);
    }
    let pk16 = KeySpec::try_new(segs.clone(), DuplicateKeyPolicy::Unique)?;
    let ak16 = KeySpec::try_new(segs, DuplicateKeyPolicy::AllowedFifo)?;
    let schema16 = IsamSchema::try_new(
        RecordBounds::fixed(64)?,
        pk16,
        vec![ak16; 16],
        CollatingSequence::native(),
    )?;
    let full_hdr = FileHeaderState::new_empty(schema16).encode_page();
    let base_payload = full_hdr.get(FRAME_HEADER_BYTES..).unwrap_or(&[]);

    // 1. Primary `decode_key_extra` failure (`apply_tag = 99`) when `alt_count = 0`.
    let mut bad_pk_extra = base_payload.get(..436).unwrap_or(&[]).to_vec();
    bad_pk_extra.extend_from_slice(&0_u16.to_le_bytes());
    bad_pk_extra.push(99);
    let p_pk = build_framed_page(PageKind::FileHeader, PageId::HEADER, &bad_pk_extra);
    assert!(FileHeaderState::decode_page(&p_pk, "t").is_err());

    // 2. `decode_key_spec` `offset` (L1898) and `length` (L1899) truncation at byte 4072.
    for valid_alts in [12_u16, 13_u16] {
        let prefix_end = 438 + usize::from(valid_alts) * 138;
        let mut p = base_payload.get(..prefix_end).unwrap_or(&[]).to_vec();
        if let Some(ac) = p.get_mut(436..438) {
            ac.copy_from_slice(&(valid_alts + 1).to_le_bytes());
        }
        p.extend_from_slice(&0_u64.to_le_bytes());
        p.push(DuplicateKeyPolicy::AllowedFifo.to_tag());
        p.push(255);
        p.resize(PAGE_PAYLOAD_BYTES, 1_u8);
        let page = build_framed_page(PageKind::FileHeader, PageId::HEADER, &p);
        assert!(FileHeaderState::decode_page(&page, "t").is_err());
    }

    // 3. `decode_key_extra` (`L1961, L1976, L1979, L1981, L1989`) and `raw_tx_gen` (`L1802`) truncation at byte 4072.
    for (pad_len, tail) in [
        (390_u16, [].as_slice()),
        (389, [0_u8].as_slice()),
        (388, [0_u8, 1].as_slice()),
        (388, [0_u8, 2].as_slice()),
        (384, [0_u8, 2, 8, 0, 1, 1].as_slice()),
        (358, [0_u8; 32].as_slice()),
    ] {
        let mut p = base_payload.get(..2646).unwrap_or(&[]).to_vec();
        for _ in 0..2 {
            p.extend_from_slice(&[0, 2]);
            p.extend_from_slice(&512_u16.to_le_bytes());
            p.extend_from_slice(&[0_u8; 512]);
        }
        p.extend_from_slice(&[0, 2]);
        p.extend_from_slice(&pad_len.to_le_bytes());
        p.extend_from_slice(&vec![0_u8; usize::from(pad_len)]);
        p.extend_from_slice(tail);
        let page = build_framed_page(PageKind::FileHeader, PageId::HEADER, &p);
        assert!(FileHeaderState::decode_page(&page, "t").is_err());
    }
    Ok(())
}

/// Covers corrupt root node bodies, short primary values, alternate overflow links, `next_dup_seq` overflow, and invalid `KeyIndexId`s.
///
/// # Errors
///
/// Returns `CoblangError` if baseline schema or ISAM setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_corrupt_nodes_primary_values_dup_seq_and_invalid_keys() -> Result<()> {
    use coblang_isam::{
        BTreeLeafNode, DiskAccessPerm, LeafEntry, LeafValue, MemoryIoFactory, PageIoFactory,
        PageKind, build_framed_page,
    };

    assert!(
        MemoryIoFactory::new(MemoryDisk::uncreated("absent"))
            .open_existing(DiskAccessPerm::ReadOnly)
            .is_err()
    );

    let pk = KeySpec::single(0, 4, DuplicateKeyPolicy::Unique)?;
    let ak = KeySpec::single(4, 4, DuplicateKeyPolicy::AllowedFifo)?;
    let schema = IsamSchema::try_new(
        RecordBounds::fixed(8)?,
        pk,
        vec![ak],
        CollatingSequence::native(),
    )?;
    let disk = MemoryDisk::uncreated("corrupt.idx");
    let mut f = IsamFile::new_memory(
        disk.clone(),
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(f.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(f.write(b"PK01ALT1")?, FileStatusKind::Success00);
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    assert_eq!(f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    let bad_kid = KeyIndexId::alternate(9)?;
    assert!(f.start(bad_kid, StartRelation::Equal, b"K").is_err());
    assert!(f.read_by_key(bad_kid, b"K").is_err());
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    let mut hdr_raw = [0_u8; PAGE_SIZE];
    disk.mutate_raw_page(PageId::HEADER, &mut |p| hdr_raw = *p)?;
    let hdr = FileHeaderState::decode_page(&hdr_raw, "t")?;
    let pri_root = hdr.primary_root.unwrap_or(PageId::new(1));
    let alt_root = hdr
        .alternate_roots
        .first()
        .copied()
        .flatten()
        .unwrap_or(PageId::new(2));

    let mut max_seq_hdr = hdr;
    max_seq_hdr.next_dup_seq = u64::MAX;
    disk.mutate_raw_page(PageId::HEADER, &mut |p| *p = max_seq_hdr.encode_page())?;
    assert_eq!(f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert!(f.write(b"PK02ALT2").is_err());
    assert!(f.rewrite(b"PK01ALT9").is_err());
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);
    disk.mutate_raw_page(PageId::HEADER, &mut |p| *p = hdr_raw)?;

    let short_pri = BTreeLeafNode {
        prev_leaf: None,
        next_leaf: None,
        entries: vec![LeafEntry {
            key: b"PK01".to_vec(),
            seq: 0,
            value: LeafValue::Inline(vec![0, 0]),
        }],
    }
    .encode_page(pri_root);
    disk.mutate_raw_page(pri_root, &mut |p| *p = short_pri)?;
    assert_eq!(f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert!(f.read_by_key(KeyIndexId::alternate(0)?, b"ALT1").is_err());
    assert!(f.rewrite(b"PK01ALT2").is_err());
    assert!(f.delete_by_primary_key(b"PK01").is_err());
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    let bad_alt = BTreeLeafNode {
        prev_leaf: None,
        next_leaf: None,
        entries: vec![LeafEntry {
            key: b"ALT1".to_vec(),
            seq: 1,
            value: LeafValue::Overflow {
                total_len: 4,
                first_page: PageId::new(99),
            },
        }],
    }
    .encode_page(alt_root);
    disk.mutate_raw_page(alt_root, &mut |p| *p = bad_alt)?;
    assert_eq!(f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert!(f.read_by_key(KeyIndexId::alternate(0)?, b"ALT1").is_err());
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    for bad_root in [
        build_framed_page(PageKind::BTreeInternal, pri_root, &[0_u8; 10]),
        {
            let mut b = vec![0_u8; 16];
            b.extend_from_slice(&1_u16.to_le_bytes());
            b.extend_from_slice(&0_u16.to_le_bytes());
            build_framed_page(PageKind::BTreeLeaf, pri_root, &b)
        },
    ] {
        disk.mutate_raw_page(pri_root, &mut |p| *p = bad_root)?;
        assert_eq!(f.open(IsamOpenMode::Input)?, FileStatusKind::Success00);
        assert!(f.read_next().is_err());
        assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);
    }
    Ok(())
}

/// Helper building a 900-byte record whose leading 500-byte primary key is filled with `k`.
///
/// # Arguments
///
/// * `k` - Fill byte for the 500-byte primary key.
fn make_900_rec(k: u8) -> Vec<u8> {
    let mut r = vec![b'X'; 900];
    if let Some(prefix) = r.get_mut(..500) {
        prefix.fill(k);
    }
    r
}

/// Verifies `IsamFile` overflow page allocation/write I/O fault propagation after primary-key deletion.
///
/// # Errors
///
/// Returns `CoblangError` if schema or baseline tree population fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_overflow_delete_and_write_io_fault_error() -> Result<()> {
    use coblang_isam::CleanPageCacheCapacity;
    use std::cell::Cell;
    use std::rc::Rc;

    let cd = Rc::new(Cell::new(None));
    let pk500 = KeySpec::single(0, 500, DuplicateKeyPolicy::Unique)?;
    let big_schema = IsamSchema::try_new(
        RecordBounds::fixed(2000)?,
        pk500,
        Vec::new(),
        CollatingSequence::native(),
    )?;
    let mut ovf_f = IsamFile::new_with_factory(
        Box::new(ConfFaultyIoFactory {
            disk: MemoryDisk::uncreated("ovf_flt.idx"),
            countdown: cd.clone(),
        }),
        big_schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    ovf_f.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    assert_eq!(ovf_f.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(ovf_f.write(&vec![b'A'; 2000])?, FileStatusKind::Success00);
    assert_eq!(
        ovf_f.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    assert_eq!(ovf_f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert_eq!(
        ovf_f.delete_by_primary_key(&[b'A'; 500])?,
        FileStatusKind::Success00
    );
    cd.set(Some(0));
    assert!(ovf_f.write(&vec![b'B'; 2000]).is_err());
    Ok(())
}

/// Captures all 4096-byte pages currently stored in `disk`.
///
/// # Arguments
///
/// * `disk` - Source [`MemoryDisk`] to snapshot.
///
/// # Errors
///
/// Returns `CoblangError` if opening or reading `disk` fails.
fn snapshot_memory_disk(disk: &MemoryDisk) -> Result<Vec<[u8; PAGE_SIZE]>> {
    use coblang_isam::PageIo as _;
    let mut io = disk.open_io()?;
    let n = io.page_count()?;
    let mut out = Vec::with_capacity(usize::try_from(n).unwrap_or(0));
    for i in 0..n {
        let mut buf = [0_u8; PAGE_SIZE];
        io.read_raw_page(PageId::new(i), &mut buf)?;
        out.push(buf);
    }
    Ok(out)
}

/// Restores `disk` to an exact 4096-byte page snapshot `snap`.
///
/// # Arguments
///
/// * `disk` - Target [`MemoryDisk`] to restore.
/// * `snap` - Page vector previously returned by [`snapshot_memory_disk`].
///
/// # Errors
///
/// Returns `CoblangError` if opening, truncating, or writing `disk` fails.
fn restore_memory_disk(disk: &MemoryDisk, snap: &[[u8; PAGE_SIZE]]) -> Result<()> {
    use coblang_isam::PageIo as _;
    let mut io = disk.open_io()?;
    io.truncate_pages(snap.len() as u64)?;
    for (i, page) in snap.iter().enumerate() {
        io.write_raw_page(PageId::new(i as u64), page)?;
    }
    Ok(())
}

/// Runs `op` across fault countdown steps `0..max_steps`, restoring `disk` on each injected failure.
///
/// # Arguments
///
/// * `disk` - Backing [`MemoryDisk`] restored after each step.
/// * `cd` - Shared fault countdown cell.
/// * `file` - Open [`IsamFile`] under test.
/// * `max_steps` - Upper step limit (`0..max_steps`).
/// * `op` - Mutating operation executed on `file`.
///
/// # Errors
///
/// Returns `CoblangError` if snapshotting, restoring, or final un-faulted `op` execution fails.
fn sweep_fault_steps_and_apply(
    disk: &MemoryDisk,
    cd: &std::cell::Cell<Option<usize>>,
    file: &mut IsamFile,
    max_steps: usize,
    op: &mut dyn FnMut(&mut IsamFile) -> Result<FileStatusKind>,
) -> Result<()> {
    let snap = snapshot_memory_disk(disk)?;
    for step in 0..max_steps {
        cd.set(Some(step));
        if op(file).is_ok() {
            cd.set(None);
            restore_memory_disk(disk, &snap)?;
            let _cl = file.close(CloseDisposition::Normal);
            let _op = file.open(IsamOpenMode::Io)?;
            break;
        }
        restore_memory_disk(disk, &snap)?;
    }
    cd.set(None);
    let _ok = op(file)?;
    Ok(())
}

/// Sweeps B+Tree leaf/interior split and rebalance deletion I/O fault step countdowns in forward and reverse orders.
///
/// # Errors
///
/// Returns `CoblangError` if schema or baseline tree population fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_btree_split_and_rebalance_io_fault_sweep() -> Result<()> {
    use coblang_isam::CleanPageCacheCapacity;
    use std::cell::Cell;
    use std::rc::Rc;

    let cd = Rc::new(Cell::new(None));
    let pk500 = KeySpec::single(0, 500, DuplicateKeyPolicy::Unique)?;
    let schema3 = IsamSchema::try_new(
        RecordBounds::fixed(900)?,
        pk500,
        Vec::new(),
        CollatingSequence::native(),
    )?;
    for reverse_del in [false, true] {
        let seed_disk = MemoryDisk::uncreated("split3.idx");
        let mut sf = IsamFile::new_memory(
            seed_disk.clone(),
            schema3.clone(),
            IsamAccessMode::Dynamic,
            FileOptionality::Required,
        );
        assert_eq!(sf.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
        for k in 180..220_u8 {
            assert_eq!(sf.write(&make_900_rec(k))?, FileStatusKind::Success00);
        }
        assert_eq!(
            sf.close(CloseDisposition::Normal),
            FileStatusKind::Success00
        );
        assert_eq!(sf.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
        for k in 180..220_u8 {
            assert_eq!(
                sf.delete_by_primary_key(&[k; 500])?,
                FileStatusKind::Success00
            );
        }
        assert_eq!(
            sf.close(CloseDisposition::Normal),
            FileStatusKind::Success00
        );

        let mut ff = IsamFile::new_with_factory(
            Box::new(ConfFaultyIoFactory {
                disk: seed_disk.clone(),
                countdown: cd.clone(),
            }),
            schema3.clone(),
            IsamAccessMode::Dynamic,
            FileOptionality::Required,
        );
        ff.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
        assert_eq!(ff.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
        cd.set(Some(0));
        assert!(ff.write(&make_900_rec(10)).is_err());

        let order: Vec<u8> = (0..32_u8)
            .map(|i| if i % 2 == 0 { 20 + i * 2 } else { 19 + i * 2 })
            .collect();
        for &k in &order {
            let rec = make_900_rec(k);
            sweep_fault_steps_and_apply(&seed_disk, &cd, &mut ff, 10, &mut |f| f.write(&rec))?;
        }
        let mut del_keys = order;
        del_keys.sort_unstable();
        if reverse_del {
            del_keys.reverse();
        }
        for k in del_keys {
            sweep_fault_steps_and_apply(&seed_disk, &cd, &mut ff, 14, &mut |f| {
                f.delete_by_primary_key(&[k; 500])
            })?;
        }
    }
    Ok(())
}

/// Seeds a 16-record multi-leaf ISAM file (`700`-byte records, 1 duplicate-allowed alternate key) for cursor fault tests.
///
/// # Arguments
///
/// * `factory` - [`ConfFaultyIoFactory`] backing the created file.
///
/// # Errors
///
/// Returns `CoblangError` if schema creation or record insertion fails.
fn seed_16_rec_cursor_fault_file(factory: &ConfFaultyIoFactory) -> Result<IsamSchema> {
    use coblang_isam::CleanPageCacheCapacity;

    let pk = KeySpec::single(0, 4, DuplicateKeyPolicy::Unique)?;
    let ak = KeySpec::single(4, 4, DuplicateKeyPolicy::AllowedFifo)?;
    let schema = IsamSchema::try_new(
        RecordBounds::fixed(700)?,
        pk,
        vec![ak],
        CollatingSequence::native(),
    )?;
    let mut f = IsamFile::new_with_factory(
        Box::new(factory.clone()),
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    f.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    let _st = f.open(IsamOpenMode::Output)?;
    for i in 0..16_u8 {
        let mut rec = vec![b'P'; 700];
        let k = format!("K{i:03}D{:03}", i / 4);
        if let Some(dst) = rec.get_mut(..8) {
            dst.copy_from_slice(k.as_bytes());
        }
        let _w = f.write(&rec)?;
    }
    let _cl = f.close(CloseDisposition::Normal);
    Ok(schema)
}

/// Sweeps [`ConfFaultyPageIo`] across multi-leaf cursor boundary steps, `reopen_after_rollback`, and `Extend`.
///
/// # Errors
///
/// Returns `CoblangError` if baseline multi-leaf ISAM setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_btree_cursor_and_reopen_io_fault_sweep() -> Result<()> {
    use coblang_isam::CleanPageCacheCapacity;
    use std::cell::Cell;
    use std::rc::Rc;

    let cd = Rc::new(Cell::new(None));
    let factory = ConfFaultyIoFactory {
        disk: MemoryDisk::uncreated("cursor_flt.idx"),
        countdown: cd.clone(),
    };
    let schema = seed_16_rec_cursor_fault_file(&factory)?;
    let mut seq_ext = IsamFile::new_with_factory(
        Box::new(factory.clone()),
        schema.clone(),
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    seq_ext.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    cd.set(Some(2));
    assert!(seq_ext.open(IsamOpenMode::Extend).is_err());
    cd.set(Some(1));
    assert!(seq_ext.reopen_after_rollback(IsamOpenMode::Io).is_err());
    cd.set(Some(2));
    assert!(seq_ext.reopen_after_rollback(IsamOpenMode::Extend).is_err());

    let mut f = IsamFile::new_with_factory(
        Box::new(factory),
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    f.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    assert_eq!(f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    let alt0 = KeyIndexId::alternate(0)?;
    cd.set(Some(0));
    assert!(
        f.start(KeyIndexId::PRIMARY, StartRelation::LessOrEqual, b"K010")
            .is_err()
    );

    for i in 0..16_u8 {
        let pk_b = format!("K{i:03}");
        let ak_b = format!("D{:03}", i / 4);
        for step in 0..6 {
            cd.set(Some(step));
            let _ignored = f.start(KeyIndexId::PRIMARY, StartRelation::Less, pk_b.as_bytes());
            cd.set(None);
            let _ok_ps = f.start(KeyIndexId::PRIMARY, StartRelation::Equal, pk_b.as_bytes());
            let _ok_pn1 = f.read_next();
            cd.set(Some(step));
            let _ignored_pn2 = f.read_next();
            cd.set(None);
            let _ok_ps2 = f.start(KeyIndexId::PRIMARY, StartRelation::Equal, pk_b.as_bytes());
            let _ok_pp1 = f.read_previous();
            cd.set(Some(step));
            let _ignored_pp2 = f.read_previous();
            cd.set(None);
            let _ok_s = f.start(alt0, StartRelation::Equal, ak_b.as_bytes());
            cd.set(Some(step));
            let _ignored_n = f.read_next();
            cd.set(None);
            let _ok_s2 = f.start(alt0, StartRelation::LessOrEqual, ak_b.as_bytes());
            let _ok_p1 = f.read_previous();
            cd.set(Some(step));
            let _ignored_p2 = f.read_previous();
        }
    }
    Ok(())
}

/// Sweeps [`ConfFaultyPageIo`] across stale-epoch sequential seeks (`PositionedAt` / `PositionedAfterRead`) and `REWRITE` dup checks.
///
/// # Errors
///
/// Returns `CoblangError` if baseline multi-leaf ISAM setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_btree_stale_epoch_and_rewrite_io_fault_sweep() -> Result<()> {
    use coblang_isam::CleanPageCacheCapacity;
    use std::cell::Cell;
    use std::rc::Rc;

    let cd = Rc::new(Cell::new(None));
    let factory = ConfFaultyIoFactory {
        disk: MemoryDisk::uncreated("stale_flt.idx"),
        countdown: cd.clone(),
    };
    let schema = seed_16_rec_cursor_fault_file(&factory)?;
    let mut f = IsamFile::new_with_factory(
        Box::new(factory),
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    f.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    assert_eq!(f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);

    let mut extra_idx = 20_u8;
    let mut bump_epoch = |file: &mut IsamFile| -> Result<()> {
        extra_idx += 1;
        let mut rec = vec![b'Z'; 700];
        let hdr_k = format!("Z{extra_idx:03}D999");
        if let Some(dst) = rec.get_mut(..8) {
            dst.copy_from_slice(hdr_k.as_bytes());
        }
        let _st = file.write(&rec)?;
        Ok(())
    };
    assert_eq!(
        f.start(KeyIndexId::PRIMARY, StartRelation::Equal, b"K005")?,
        FileStatusKind::Success00
    );
    bump_epoch(&mut f)?;
    cd.set(Some(0));
    assert!(f.read_next().is_err());
    cd.set(Some(0));
    assert!(f.read_previous().is_err());

    cd.set(None);
    assert_eq!(
        f.start(KeyIndexId::PRIMARY, StartRelation::Equal, b"K005")?,
        FileStatusKind::Success00
    );
    let _r = f.read_next()?;
    bump_epoch(&mut f)?;
    cd.set(Some(0));
    assert!(f.read_next().is_err());
    cd.set(Some(0));
    assert!(f.read_previous().is_err());

    cd.set(None);
    let mut rw_rec = vec![b'R'; 700];
    if let Some(dst) = rw_rec.get_mut(..8) {
        dst.copy_from_slice(b"K003D000");
    }
    for step in 0..8 {
        cd.set(Some(step));
        let _ignored = f.rewrite(&rw_rec);
    }
    Ok(())
}

/// Helper building a 700-byte inline record whose leading 500-byte primary key is filled with `k`.
///
/// # Arguments
///
/// * `k` - Fill byte for the 500-byte primary key.
fn make_700_rec(k: u8) -> Vec<u8> {
    let mut r = vec![b'I'; 700];
    if let Some(prefix) = r.get_mut(..500) {
        prefix.fill(k);
    }
    r
}

/// Covers height-3 inline B+Tree leftmost-leaf split, internal-node split, upward internal rebalance, `START =`, `reopen_after_rollback`, and corrupt header `Pager::open_existing` faults.
///
/// # Errors
///
/// Returns `CoblangError` if schema or baseline tree population fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_height3_inline_split_rebalance_and_header_faults() -> Result<()> {
    use coblang_isam::{CleanPageCacheCapacity, PageIo as _, Pager};
    use std::cell::Cell;
    use std::rc::Rc;

    let bad_hdr_disk = MemoryDisk::new("bad_hdr.idx");
    bad_hdr_disk
        .open_io()?
        .write_raw_page(PageId::HEADER, &[0xFF_u8; PAGE_SIZE])?;
    assert!(Pager::open_existing(Box::new(bad_hdr_disk.open_io()?)).is_err());

    let pk500 = KeySpec::single(0, 500, DuplicateKeyPolicy::Unique)?;
    let schema_inl = IsamSchema::try_new(
        RecordBounds::fixed(700)?,
        pk500,
        Vec::new(),
        CollatingSequence::native(),
    )?;
    let mut missing_f = IsamFile::new_memory(
        MemoryDisk::uncreated("uncreated_rb.idx"),
        schema_inl.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert!(missing_f.reopen_after_rollback(IsamOpenMode::Io).is_err());

    let cd = Rc::new(Cell::new(None));
    for reverse_del in [false, true] {
        let seed_disk = MemoryDisk::uncreated("h3_inl.idx");
        let mut sf = IsamFile::new_memory(
            seed_disk.clone(),
            schema_inl.clone(),
            IsamAccessMode::Dynamic,
            FileOptionality::Required,
        );
        assert_eq!(sf.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
        for k in 160..230_u8 {
            assert_eq!(sf.write(&make_700_rec(k))?, FileStatusKind::Success00);
        }
        assert_eq!(
            sf.close(CloseDisposition::Normal),
            FileStatusKind::Success00
        );
        assert_eq!(sf.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
        for k in 160..230_u8 {
            assert_eq!(
                sf.delete_by_primary_key(&[k; 500])?,
                FileStatusKind::Success00
            );
        }
        assert_eq!(
            sf.close(CloseDisposition::Normal),
            FileStatusKind::Success00
        );

        let mut ff = IsamFile::new_with_factory(
            Box::new(ConfFaultyIoFactory {
                disk: seed_disk.clone(),
                countdown: cd.clone(),
            }),
            schema_inl.clone(),
            IsamAccessMode::Dynamic,
            FileOptionality::Required,
        );
        ff.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
        assert_eq!(ff.open(IsamOpenMode::Io)?, FileStatusKind::Success00);

        for k in (20..54_u8).rev() {
            let rec = make_700_rec(k);
            sweep_fault_steps_and_apply(&seed_disk, &cd, &mut ff, 10, &mut |f| f.write(&rec))?;
        }
        cd.set(Some(0));
        assert!(
            ff.start(KeyIndexId::PRIMARY, StartRelation::Equal, &[25_u8; 500])
                .is_err()
        );
        cd.set(None);

        let mut del_keys: Vec<u8> = (20..54_u8).collect();
        if reverse_del {
            del_keys.reverse();
        }
        for k in del_keys {
            sweep_fault_steps_and_apply(&seed_disk, &cd, &mut ff, 14, &mut |f| {
                f.delete_by_primary_key(&[k; 500])
            })?;
        }
    }
    Ok(())
}
