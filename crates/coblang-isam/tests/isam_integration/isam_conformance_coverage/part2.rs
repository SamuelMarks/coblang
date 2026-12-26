//! Split test slice `part2` for `isam_conformance_coverage`.

use super::*;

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
