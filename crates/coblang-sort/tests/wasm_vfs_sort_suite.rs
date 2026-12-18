//! Unit tests for external `SORT` and `MERGE` k-way spill-merge over [`coblang_fileio::MemoryVfs`]
//! and automatic WASI `/tmp` fallback (`SpillStoragePolicy::OsDiskWithMemoryVfsFallback`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::fs;
use std::path::PathBuf;

use coblang_common::Result;
use coblang_fileio::{MemoryVfs, VirtualFsBackend};
use coblang_sort::{
    AlphabetTable, DuplicatesOrder, KeyDirection, RecordLengthBounds, SortComparator, SortKeySpec,
    SortKeyType, SortMemoryLimit, SortSession, SortSessionConfig, SpillStoragePolicy,
};

/// Builds a 4-byte ASCII ascending primary-key [`SortComparator`].
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn ascii4_comparator() -> Result<SortComparator> {
    SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            4,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )
}

/// Exercises multi-run external `SORT` with multi-pass compaction (`fan_in = 2`) purely in [`MemoryVfs`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn external_sort_and_merge_over_memory_vfs() -> Result<()> {
    let vfs = MemoryVfs::new();
    let bounds = RecordLengthBounds::fixed(4)?;
    let cfg = SortSessionConfig::new(bounds)
        .with_memory_limit(SortMemoryLimit::try_new(8)?)
        .with_max_merge_fan_in(2)?
        .with_spill_dir(PathBuf::from("/virtual_tmp"))
        .with_memory_vfs(vfs.clone());
    assert_eq!(
        cfg.spill_policy(),
        &SpillStoragePolicy::MemoryVfs(vfs.clone())
    );

    let cmp = ascii4_comparator()?;
    let mut sort = SortSession::new_sort(cmp.clone(), cfg.clone());
    for rec in [
        b"0009", b"0003", b"0007", b"0001", b"0005", b"0008", b"0002", b"0006", b"0004",
    ] {
        sort.release(rec)?;
    }
    sort.finish_input()?;
    let out = sort.collect_remaining()?;
    assert_eq!(
        out,
        vec![
            b"0001".to_vec(),
            b"0002".to_vec(),
            b"0003".to_vec(),
            b"0004".to_vec(),
            b"0005".to_vec(),
            b"0006".to_vec(),
            b"0007".to_vec(),
            b"0008".to_vec(),
            b"0009".to_vec(),
        ]
    );
    assert_eq!(vfs.list_dir(Path::new("/virtual_tmp")).len(), 0);

    // Multi-run MERGE + early drop cleanup over MemoryVfs.
    let mut merge = SortSession::new_merge(cmp.clone(), cfg.clone());
    merge.add_merge_run(&[b"0002".to_vec(), b"0006".to_vec()])?;
    merge.add_merge_run(&[b"0001".to_vec(), b"0004".to_vec()])?;
    merge.finish_input()?;
    assert_eq!(merge.return_next()?, Some(b"0001".to_vec()));
    drop(merge);
    assert_eq!(vfs.list_dir(Path::new("/virtual_tmp")).len(), 0);

    // Drop before finish_input also cleans up unmerged spill files in MemoryVfs.
    let mut aborted = SortSession::new_sort(cmp, cfg);
    aborted.release(b"B002")?;
    aborted.release(b"A001")?;
    aborted.release(b"C003")?;
    drop(aborted);
    assert_eq!(vfs.list_dir(Path::new("/virtual_tmp")).len(), 0);
    Ok(())
}

use std::path::Path;

/// Exercises automatic fallback from an unavailable OS `spill_dir` to [`MemoryVfs`] (`WASI` without `/tmp`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn automatic_wasi_style_fallback_to_memory_vfs_and_missing_run_guard() -> Result<()> {
    let tmp_dir = std::env::temp_dir().join(format!(
        "coblang-wasm-sort-fb-{}",
        coblang_common::current_process_id_or_sandbox()
    ));
    fs::create_dir_all(&tmp_dir)?;
    let blocker_file = tmp_dir.join("unwritable_tmp_blocker");
    fs::write(&blocker_file, b"file-not-dir")?;

    let vfs = MemoryVfs::new();
    let bounds = RecordLengthBounds::fixed(4)?;
    let cfg = SortSessionConfig::new(bounds)
        .with_memory_limit(SortMemoryLimit::try_new(4)?)
        .with_spill_dir(blocker_file)
        .with_vfs_spill_fallback(vfs.clone());

    let cmp = ascii4_comparator()?;
    let mut sort = SortSession::new_sort(cmp.clone(), cfg.clone());
    sort.release(b"Z999")?;
    sort.release(b"A111")?;
    sort.release(b"M555")?;
    sort.finish_input()?;
    assert_eq!(
        sort.collect_remaining()?,
        vec![b"A111".to_vec(), b"M555".to_vec(), b"Z999".to_vec()]
    );

    // Missing spill run inside MemoryVfs produces a clean Io error rather than panicking.
    let mut broken = SortSession::new_sort(cmp, cfg);
    broken.release(b"K002")?;
    broken.release(b"K001")?;
    vfs.reset_all();
    assert!(broken.finish_input().is_err());

    let _ignored = fs::remove_dir_all(&tmp_dir);
    Ok(())
}
