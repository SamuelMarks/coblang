//! Split test slice `part2` for `wal_multiprocess_suite`.

use super::*;

/// Covers cross-process TOCTOU lock contention in `apply_isam_read_lock` and coalesced `close` flush error `"30"`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_btree_race_lock_contention_and_close_flush_error() -> Result<()> {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let disk = MemoryDisk::new("race.isam");
    let schema = sample_schema()?;
    let mut seed = IsamFile::new_memory(
        disk.clone(),
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(seed.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(seed.write(b"K001REC-00000001")?, FileStatusKind::Success00);
    assert_eq!(
        seed.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let race_locks = FileLockRegistry::with_os_port(Arc::new(RaceContendedLockPort::default()));
    let mut raced = IsamFile::new_memory(
        disk.clone(),
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    raced.bind_record_locks(
        race_locks,
        Path::new("/mem/race.isam"),
        FileConnectorId::new(12),
        LockMode::Manual,
    );
    assert_eq!(raced.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert_eq!(
        raced
            .read_by_key_with_lock(KeyIndexId::PRIMARY, b"K001", ReadLockPolicy::WithLock)?
            .0,
        FileStatusKind::RecordLocked51
    );
    assert_eq!(
        raced.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let mut manual_dyn = IsamFile::new_memory(
        disk,
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    manual_dyn.bind_record_locks(
        FileLockRegistry::new(),
        Path::new("/mem/race.isam"),
        FileConnectorId::new(13),
        LockMode::Manual,
    );
    assert_eq!(
        manual_dyn.open(IsamOpenMode::Io)?,
        FileStatusKind::Success00
    );
    assert_eq!(
        manual_dyn.delete_by_primary_key(b"K001")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        manual_dyn.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );

    let fail_flag = Arc::new(AtomicBool::new(false));
    let mut faulty = IsamFile::new_with_factory(
        Box::new(ToggleFailFactory {
            disk: MemoryDisk::new("faulty_close.isam"),
            fail_writes: Arc::clone(&fail_flag),
        }),
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    faulty.set_write_policy(PageWritePolicy::CoalesceDirtyPages);
    assert_eq!(
        faulty.open(IsamOpenMode::Output)?,
        FileStatusKind::Success00
    );
    assert_eq!(
        faulty.write(b"K009COALESCED-09")?,
        FileStatusKind::Success00
    );
    fail_flag.store(true, Ordering::Relaxed);
    assert_eq!(
        faulty.close(CloseDisposition::Normal),
        FileStatusKind::PermanentError30
    );
    Ok(())
}

/// Covers `PageIo` default trait methods, uncreated `MemoryPageIo::truncate_pages`, and `Pager`
/// coherency, coalesced-cache reads, uncached/deferred WAL before-images, and WAL write-error rollback.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pager_default_traits_coherency_and_wal_before_image_branches() -> Result<()> {
    use coblang_isam::{MemoryPageIo, PageIo, PageKind, Pager, build_framed_page};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let mut toggle_io = ToggleFailPageIo {
        inner: MemoryPageIo::new("trait_defaults.isam"),
        fail_writes: Arc::new(AtomicBool::new(false)),
    };
    toggle_io.truncate_pages(0)?;
    toggle_io.sync_data()?;

    let mut uncreated_io = MemoryPageIo::from_disk(MemoryDisk::uncreated("uncreated.isam"));
    assert!(uncreated_io.truncate_pages(0).is_err());

    let mem_io = MemoryPageIo::new("pager_cov.isam");
    let mut pager = Pager::create_new(Box::new(mem_io), sample_schema()?)?;
    pager.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);

    let pid1 = pager.alloc_page()?;
    let leaf1 = build_framed_page(
        PageKind::BTreeLeaf,
        pid1,
        &[0_u8; coblang_isam::PAGE_PAYLOAD_BYTES],
    );
    pager.stage_raw_page(pid1, leaf1);
    assert!(!pager.refresh_if_generation_changed()?);

    pager.set_write_policy(PageWritePolicy::CoalesceDirtyPages);
    pager.commit_tx()?;
    assert!(!pager.refresh_if_generation_changed()?);

    let wal_mem = InMemoryWalStorage::new("pager.wal");
    assert!(pager.attach_wal(Box::new(wal_mem))?.is_none());

    let leaf2 = build_framed_page(
        PageKind::BTreeLeaf,
        pid1,
        &[1_u8; coblang_isam::PAGE_PAYLOAD_BYTES],
    );
    pager.begin_tx();
    pager.stage_raw_page(pid1, leaf2);
    pager.commit_tx()?;
    pager.commit_wal_transaction()?;

    let (kind, _) = pager.read_any_verified_page(pid1)?;
    assert_eq!(kind, PageKind::BTreeLeaf);

    pager.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    pager.set_write_policy(PageWritePolicy::WriteThrough);
    let leaf3 = build_framed_page(
        PageKind::BTreeLeaf,
        pid1,
        &[2_u8; coblang_isam::PAGE_PAYLOAD_BYTES],
    );
    pager.begin_tx();
    pager.stage_raw_page(pid1, leaf3);
    pager.commit_tx()?;
    pager.commit_wal_transaction()?;

    let _ignored = pager.attach_wal(Box::new(FailingWalStorage {
        label_text: String::from("fail.wal"),
    }))?;
    let leaf4 = build_framed_page(
        PageKind::BTreeLeaf,
        pid1,
        &[3_u8; coblang_isam::PAGE_PAYLOAD_BYTES],
    );
    pager.begin_tx();
    pager.stage_raw_page(pid1, leaf4);
    assert!(pager.commit_tx().is_err());
    Ok(())
}

/// Covers `WalHeader` zero-generation error, `u32` `page_id` limit, `frame_count` overflow, and `OsWalStorage` errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wal_zero_generation_frame_overflow_and_os_error_branches() -> Result<()> {
    use coblang_isam::crc32_update;

    let mut zero_gen = WalHeader {
        is_active: true,
        base_tx_generation: WalGeneration::INITIAL,
        original_page_count: 1,
        frame_count: 0,
    }
    .encode();
    for b in zero_gen.iter_mut().skip(16).take(8) {
        *b = 0;
    }
    let head = zero_gen.get(..12).unwrap_or(&[]);
    let tail = zero_gen.get(16..WAL_HEADER_BYTES).unwrap_or(&[]);
    let crc = !crc32_update(crc32_update(0xFFFF_FFFF, head), tail);
    for (dst, src) in zero_gen.iter_mut().skip(12).zip(crc.to_le_bytes()) {
        *dst = src;
    }
    assert!(WalHeader::decode(&zero_gen, "zero_gen.wal").is_err());

    let mut j_u32_mem = WalJournal::new(InMemoryWalStorage::new("u32_mem.wal"));
    j_u32_mem.begin_transaction(WalGeneration::INITIAL, u64::from(u32::MAX) + 5)?;
    assert!(
        j_u32_mem
            .record_before_image(PageId::new(u64::from(u32::MAX) + 1), &[0; PAGE_SIZE])
            .is_err()
    );

    let boxed_mem: Box<dyn WalStoragePort> = Box::new(InMemoryWalStorage::new("u32_limit.wal"));
    let mut j_box = WalJournal::new(boxed_mem);
    j_box.begin_transaction(WalGeneration::INITIAL, u64::from(u32::MAX) + 5)?;
    assert!(
        j_box
            .record_before_image(PageId::new(u64::from(u32::MAX) + 1), &[0; PAGE_SIZE])
            .is_err()
    );

    let overflow_hdr = WalHeader {
        is_active: true,
        base_tx_generation: WalGeneration::INITIAL,
        original_page_count: 1,
        frame_count: u64::MAX,
    };
    let mem_ovf = InMemoryWalStorage::new("ovf.wal");
    mem_ovf.set_raw_bytes(overflow_hdr.encode());
    let mut j_ovf = WalJournal::new(mem_ovf);
    assert!(j_ovf.resume_if_active().is_err());

    let dir = make_wal_temp_dir()?;
    let missing_wal = OsWalStorage::for_data_path(&dir.join("missing.isam"));
    assert!(missing_wal.read_all().is_err());

    let blocker = dir.join("blocker_file");
    std::fs::write(&blocker, b"not-a-dir")?;
    let enotdir_wal = OsWalStorage::for_data_path(&blocker.join("child.isam"));
    assert!(enotdir_wal.write_at(0, b"x").is_err());

    let nul_wal = OsWalStorage::for_data_path(std::path::Path::new("bad\0path.isam"));
    assert!(nul_wal.exists().is_err());
    assert!(nul_wal.write_at(0, b"x").is_err());
    assert!(nul_wal.sync().is_err());
    assert!(nul_wal.clear().is_err());

    let seek_wal = OsWalStorage::for_data_path(&dir.join("seek_ovf.isam"));
    assert!(seek_wal.write_at(u64::MAX, b"x").is_err());

    let ro_base = dir.join("ro_sync.isam");
    let ro_wal = OsWalStorage::for_data_path(&ro_base);
    ro_wal.write_at(0, b"seed")?;
    let ro_wal_file = dir.join("ro_sync.isam.wal");
    if let Ok(meta) = std::fs::metadata(&ro_wal_file) {
        let orig_perms = meta.permissions();
        let mut ro_perms = orig_perms.clone();
        ro_perms.set_readonly(true);
        std::fs::set_permissions(&ro_wal_file, ro_perms)?;
        let sync_res = ro_wal.sync();
        std::fs::set_permissions(&ro_wal_file, orig_perms)?;
        assert!(sync_res.is_err());
    }

    let mut disk_io = coblang_isam::DiskPageIo::create_truncated(&dir.join("trunc_err.isam"))?;
    assert!(coblang_isam::PageIo::truncate_pages(&mut disk_io, u64::MAX).is_err());
    assert!(
        coblang_isam::PageIo::truncate_pages(&mut disk_io, u64::MAX / (PAGE_SIZE as u64)).is_err()
    );
    drop(disk_io);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Sweeps [`FaultyWalStorage`] and [`FaultyWalTarget`] across all `WalJournal` error propagation paths.
///
/// # Errors
///
/// Returns `CoblangError` if baseline journal setup fails.
///
/// # Panics
///
/// Panics if any expected fault fails to surface as `Err`.
#[test]
fn wal_journal_storage_and_target_fault_injection_sweep() -> Result<()> {
    use std::sync::Arc;

    let cd = Arc::new(FaultCountdown::default());
    for step in 0..3 {
        let mut j = WalJournal::new(FaultyWalStorage {
            inner: InMemoryWalStorage::new("b.wal"),
            countdown: cd.clone(),
        });
        cd.set(Some(step));
        assert!(j.begin_transaction(WalGeneration::INITIAL, 2).is_err());
    }

    for step in 0..3 {
        let mut j = WalJournal::new(FaultyWalStorage {
            inner: InMemoryWalStorage::new("r.wal"),
            countdown: cd.clone(),
        });
        j.begin_transaction(WalGeneration::INITIAL, 4)?;
        j.begin_transaction(WalGeneration::INITIAL, 4)?;
        cd.set(Some(step));
        assert!(
            j.record_before_image(PageId::new(1), &[7; PAGE_SIZE])
                .is_err()
        );
    }

    let seed = InMemoryWalStorage::new("seed.wal");
    let mut seed_j = WalJournal::new(seed.clone());
    seed_j.begin_transaction(WalGeneration::INITIAL, 3)?;
    assert!(seed_j.record_before_image(PageId::new(1), &[9; PAGE_SIZE])?);
    let valid_wal_bytes = seed.read_all()?;

    let inactive_bytes = WalHeader {
        is_active: false,
        base_tx_generation: WalGeneration::INITIAL,
        original_page_count: 2,
        frame_count: 0,
    }
    .encode();
    let mut bad_frame_bytes = valid_wal_bytes.clone();
    if let Some(last) = bad_frame_bytes.last_mut() {
        *last ^= 0xFF;
    }

    for (raw, fail_step) in [
        (valid_wal_bytes.clone(), Some(0)),
        (valid_wal_bytes.clone(), Some(1)),
        (vec![0_u8; WAL_HEADER_BYTES], None),
        (inactive_bytes.clone(), Some(2)),
        (bad_frame_bytes, None),
    ] {
        let mem = InMemoryWalStorage::new("res.wal");
        mem.set_raw_bytes(raw);
        let mut j = WalJournal::new(FaultyWalStorage {
            inner: mem,
            countdown: cd.clone(),
        });
        cd.set(fail_step);
        assert!(j.resume_if_active().is_err());
    }

    for (raw, wal_step, target_fail) in [
        (valid_wal_bytes.clone(), Some(0), 99),
        (valid_wal_bytes.clone(), Some(1), 99),
        (vec![0_u8; WAL_HEADER_BYTES], None, 99),
        (inactive_bytes, Some(2), 99),
        (valid_wal_bytes.clone(), None, 0),
        (valid_wal_bytes.clone(), None, 1),
        (valid_wal_bytes, Some(2), 99),
    ] {
        let mem = InMemoryWalStorage::new("rep.wal");
        mem.set_raw_bytes(raw);
        let mut j = WalJournal::new(FaultyWalStorage {
            inner: mem,
            countdown: cd.clone(),
        });
        let mut tgt = FaultyWalTarget {
            fail_at: target_fail,
            step: 0,
        };
        cd.set(wal_step);
        assert!(j.rollback(&mut tgt).is_err());
    }
    Ok(())
}

/// Exercises [`coblang_isam::Pager`] coherency, coalesced flush, freelist, and overflow error paths.
///
/// # Errors
///
/// Returns `CoblangError` if baseline pager creation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pager_coherency_coalesced_and_overflow_fault_paths() -> Result<()> {
    use coblang_isam::{
        PageKind, Pager, build_framed_page, decode_free_page, decode_overflow_page,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    assert!(decode_free_page(&[0; PAGE_SIZE], PageId::new(1), "t").is_err());
    assert!(decode_overflow_page(&[0; PAGE_SIZE], PageId::new(1), "t").is_err());

    let schema = sample_schema()?;
    let io_cd = Rc::new(Cell::new(None));
    let disk = MemoryDisk::new("p.isam");
    let mut pager = Pager::create_new(
        Box::new(FaultyPageIo {
            inner: coblang_isam::MemoryPageIo::from_disk(disk.clone()),
            countdown: io_cd.clone(),
        }),
        schema,
    )?;
    pager.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    pager.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);
    io_cd.set(Some(0));
    assert!(pager.refresh_if_generation_changed().is_err());
    let orig_hdr = pager.header().encode_page();
    disk.mutate_raw_page(PageId::HEADER, &mut |p| p.fill(0xEE))?;
    assert!(pager.refresh_if_generation_changed().is_err());
    disk.mutate_raw_page(PageId::HEADER, &mut |p| *p = orig_hdr)?;

    pager.set_write_policy(PageWritePolicy::CoalesceDirtyPages);
    pager.begin_tx();
    let p1 = pager.alloc_page()?;
    pager.stage_raw_page(p1, [0xCC; PAGE_SIZE]);
    assert!(pager.read_verified_page(p1, PageKind::Free).is_err());
    pager.commit_tx()?;
    assert!(pager.read_verified_page(p1, PageKind::Free).is_err());
    io_cd.set(Some(1));
    assert!(pager.sync_storage().is_err());
    pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
    pager.commit_tx()?;
    pager.sync_storage()?;

    disk.mutate_raw_page(p1, &mut |p| p.fill(0xAA))?;
    assert!(pager.read_verified_page(p1, PageKind::Free).is_err());
    pager.header_mut().free_head = Some(p1);
    assert!(pager.write_overflow_chain(b"payload").is_err());
    pager.header_mut().free_head = None;

    let zero_ovf = build_framed_page(PageKind::RecordPayload, p1, &[0_u8; 10]);
    disk.mutate_raw_page(p1, &mut |p| *p = zero_ovf)?;
    assert!(pager.read_overflow_chain(p1, 5).is_err());
    assert!(pager.free_overflow_chain(p1).is_err());
    Ok(())
}

/// Exercises [`coblang_isam::Pager`] WAL attach, before-image logging, commit, and rollback fault paths.
///
/// # Errors
///
/// Returns `CoblangError` if baseline pager creation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pager_wal_attach_commit_and_rollback_fault_paths() -> Result<()> {
    use coblang_isam::Pager;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    let schema = sample_schema()?;
    let io_cd = Rc::new(Cell::new(None));
    let wal_cd = Arc::new(FaultCountdown::default());
    let disk = MemoryDisk::new("pw.isam");
    let mut pager = Pager::create_new(
        Box::new(FaultyPageIo {
            inner: coblang_isam::MemoryPageIo::from_disk(disk.clone()),
            countdown: io_cd.clone(),
        }),
        schema,
    )?;
    pager.set_clean_page_cache_capacity(CleanPageCacheCapacity::DISABLED);
    pager.begin_tx();
    let p1 = pager.alloc_page()?;
    pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
    pager.commit_tx()?;
    let orig_hdr = pager.header().encode_page();

    let bad_wal = InMemoryWalStorage::new("bad.wal");
    bad_wal.set_raw_bytes(vec![0_u8; WAL_HEADER_BYTES]);
    let resume_mode = WalAttachMode::ResumeLiveTransaction;
    assert!(
        pager
            .attach_wal_with_mode(Box::new(bad_wal), resume_mode)
            .is_err()
    );

    let seed_wal = InMemoryWalStorage::new("active.wal");
    let mut sj = WalJournal::new(seed_wal.clone());
    sj.begin_transaction(WalGeneration::INITIAL, 2)?;
    assert!(sj.record_before_image(PageId::HEADER, &orig_hdr)?);
    let active_bytes = seed_wal.read_all()?;
    seed_wal.set_raw_bytes(active_bytes.clone());
    io_cd.set(Some(2));
    assert!(pager.attach_wal(Box::new(seed_wal)).is_err());

    let corrupt_hdr_wal = InMemoryWalStorage::new("corrupt_hdr.wal");
    let mut cj = WalJournal::new(corrupt_hdr_wal.clone());
    cj.begin_transaction(WalGeneration::INITIAL, 2)?;
    assert!(cj.record_before_image(PageId::HEADER, &[0x99; PAGE_SIZE])?);
    assert!(pager.attach_wal(Box::new(corrupt_hdr_wal)).is_err());
    disk.mutate_raw_page(PageId::HEADER, &mut |p| *p = orig_hdr)?;

    for w_fail in [Some(3_usize), None] {
        let inner = InMemoryWalStorage::new("tx.wal");
        pager.set_write_policy(PageWritePolicy::WriteThrough);
        pager.attach_wal(Box::new(FaultyWalStorage {
            inner,
            countdown: wal_cd.clone(),
        }))?;
        pager.begin_tx();
        pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
        if let Some(wf) = w_fail {
            wal_cd.set(Some(wf));
        } else {
            io_cd.set(Some(0));
        }
        assert!(pager.commit_tx().is_err());
    }

    let inner2 = InMemoryWalStorage::new("tx2.wal");
    pager.attach_wal(Box::new(FaultyWalStorage {
        inner: inner2,
        countdown: wal_cd.clone(),
    }))?;
    pager.begin_tx();
    let p2 = pager.alloc_page()?;
    pager.stage_raw_page(p2, coblang_isam::encode_free_page(p2, None));
    pager.commit_tx()?;
    pager.begin_tx();
    pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
    wal_cd.set(Some(0));
    assert!(pager.commit_tx().is_err());

    pager.set_write_policy(PageWritePolicy::CoalesceDirtyPages);
    pager.begin_tx();
    pager.stage_raw_page(p1, coblang_isam::encode_free_page(p1, None));
    pager.commit_tx()?;
    io_cd.set(Some(0));
    assert!(pager.commit_wal_transaction().is_err());
    pager.sync_storage()?;
    io_cd.set(Some(0));
    assert!(pager.commit_wal_transaction().is_err());
    wal_cd.set(Some(0));
    assert!(pager.commit_wal_transaction().is_err());

    let rb_mem = InMemoryWalStorage::new("rb.wal");
    rb_mem.set_raw_bytes(active_bytes.clone());
    let rb_fw = FaultyWalStorage {
        inner: rb_mem.clone(),
        countdown: wal_cd.clone(),
    };
    pager.attach_wal_with_mode(Box::new(rb_fw), resume_mode)?;
    wal_cd.set(Some(0));
    assert!(pager.rollback_wal_transaction().is_err());
    rb_mem.set_raw_bytes(active_bytes);
    io_cd.set(Some(2));
    assert!(pager.rollback_wal_transaction().is_err());
    Ok(())
}

/// Exercises [`IsamFile`] WAL commit/rollback/sync fault propagation and `VerifyGenerationOnRead` refresh errors.
///
/// # Errors
///
/// Returns `CoblangError` if baseline ISAM setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_file_wal_sync_and_generation_refresh_fault_paths() -> Result<()> {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    let schema = sample_schema()?;
    let io_cd = Rc::new(Cell::new(None));
    let wal_cd = Arc::new(FaultCountdown::default());
    let disk = MemoryDisk::uncreated("isam_flt.idx");
    let factory = FaultyMemoryIoFactory {
        disk,
        countdown: io_cd.clone(),
    };
    let mut f = IsamFile::new_with_factory(
        Box::new(factory.clone()),
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(f.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(f.write(b"K001PAYLOAD-0001")?, FileStatusKind::Success00);
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    assert_eq!(f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    f.attach_wal_to_active_session(Box::new(FaultyWalStorage {
        inner: InMemoryWalStorage::new("if.wal"),
        countdown: wal_cd.clone(),
    }))?;
    io_cd.set(Some(0));
    assert!(f.sync_flush().is_err());
    wal_cd.set(Some(0));
    assert!(f.commit_wal_transaction().is_err());
    wal_cd.set(Some(0));
    assert!(f.rollback_wal_transaction().is_err());

    f.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);
    io_cd.set(Some(0));
    assert!(
        f.start(
            KeyIndexId::PRIMARY,
            coblang_isam::StartRelation::Equal,
            b"K001"
        )
        .is_err()
    );
    io_cd.set(Some(0));
    assert!(f.read_next().is_err());
    io_cd.set(Some(0));
    assert!(f.read_by_key(KeyIndexId::PRIMARY, b"K001").is_err());
    io_cd.set(Some(0));
    assert!(f.write(b"K002PAYLOAD-0002").is_err());
    io_cd.set(Some(0));
    assert!(f.rewrite(b"K001PAYLOAD-9999").is_err());
    io_cd.set(Some(0));
    assert!(f.delete_by_primary_key(b"K001").is_err());
    assert_eq!(f.close(CloseDisposition::Normal), FileStatusKind::Success00);

    let mut seq_f = IsamFile::new_with_factory(
        Box::new(factory),
        schema,
        IsamAccessMode::Sequential,
        FileOptionality::Required,
    );
    seq_f.set_shared_coherency(SharedCacheCoherency::CrossProcessGeneration);
    assert_eq!(seq_f.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    io_cd.set(Some(0));
    assert!(seq_f.delete_sequential().is_err());
    Ok(())
}
