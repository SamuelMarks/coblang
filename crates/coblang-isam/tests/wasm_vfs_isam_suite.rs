//! Unit tests for `INDEXED` B+Tree [`IsamFile::new_vfs`], [`VfsIoFactory`], and [`VfsPageIo`]
//! over 4096-byte CRC32 pages in [`coblang_fileio::MemoryVfs`].

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{FileStatusKind, Result};
use coblang_fileio::{MemoryVfs, VirtualFsBackend};
use coblang_isam::{
    CloseDisposition, CollatingSequence, DiskAccessPerm, DuplicateKeyPolicy, FileOptionality,
    IsamAccessMode, IsamFile, IsamOpenMode, IsamSchema, KeyIndexId, KeySegmentSpec, KeySpec,
    PAGE_SIZE, PageId, PageIoFactory, RecordBounds, StartRelation, VfsIoFactory, VfsPageIo,
};

/// Builds a 16-byte record schema with a 4-byte unique primary key (`0..4`) and 4-byte duplicate alternate key (`4..8`).
///
/// # Errors
///
/// Returns `CoblangError` if `fixed`, `try_new` or a downstream fallible operation fails.
fn make_test_schema() -> Result<IsamSchema> {
    let bounds = RecordBounds::fixed(16)?;
    let pk = KeySpec::try_new(
        vec![KeySegmentSpec::try_new(0, 4)?],
        DuplicateKeyPolicy::Unique,
    )?;
    let ak = KeySpec::try_new(
        vec![KeySegmentSpec::try_new(4, 4)?],
        DuplicateKeyPolicy::AllowedFifo,
    )?;
    IsamSchema::try_new(bounds, pk, vec![ak], CollatingSequence::native())
}

/// Exercises `IsamFile::new_vfs` primary & alternate duplicate keys across `OPEN`/`WRITE`/`READ`/`REWRITE`/`DELETE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn isam_btree_primary_and_duplicate_keys_over_memory_vfs() -> Result<()> {
    let vfs = MemoryVfs::new();
    let path = Path::new("/vfs/accounts.idx");
    let schema = make_test_schema()?;

    let mut isam = IsamFile::new_vfs(
        vfs.clone(),
        path,
        schema.clone(),
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(isam.open(IsamOpenMode::Output)?, FileStatusKind::Success00);
    assert_eq!(isam.write(b"K001DEPTALPHA   ")?, FileStatusKind::Success00);
    assert_eq!(
        isam.write(b"K002DEPTBETA    ")?,
        FileStatusKind::SuccessDuplicateKey02
    );
    assert_eq!(isam.write(b"K003OTHRGAMMA   ")?, FileStatusKind::Success00);
    assert_eq!(
        isam.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    assert!(vfs.file_exists(path));
    assert_eq!(vfs.file_len(path).unwrap_or(0) % (PAGE_SIZE as u64), 0);

    // Reopen I-O from MemoryVfs, query by alternate key with duplicates, rewrite, and delete.
    let mut reopened = IsamFile::new_vfs(
        vfs,
        path,
        schema,
        IsamAccessMode::Dynamic,
        FileOptionality::Required,
    );
    assert_eq!(reopened.open(IsamOpenMode::Io)?, FileStatusKind::Success00);
    assert_eq!(
        reopened.start(KeyIndexId::alternate(0)?, StartRelation::Equal, b"DEPT")?,
        FileStatusKind::Success00
    );
    let (st1, rec1) = reopened.read_next()?;
    assert_eq!(st1, FileStatusKind::SuccessDuplicateKey02);
    assert_eq!(rec1.as_deref(), Some(&b"K001DEPTALPHA   "[..]));
    let (st2, rec2) = reopened.read_next()?;
    assert_eq!(st2, FileStatusKind::Success00);
    assert_eq!(rec2.as_deref(), Some(&b"K002DEPTBETA    "[..]));

    assert_eq!(
        reopened.rewrite(b"K002DEPTUPDATED ")?,
        FileStatusKind::SuccessDuplicateKey02
    );
    assert_eq!(
        reopened.delete_by_primary_key(b"K003")?,
        FileStatusKind::Success00
    );
    assert_eq!(
        reopened.close(CloseDisposition::Normal),
        FileStatusKind::Success00
    );
    Ok(())
}

/// Exercises all error and guard branches of [`VfsIoFactory`] and [`VfsPageIo`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn vfs_page_io_error_and_permission_guards() -> Result<()> {
    let vfs = MemoryVfs::new();
    let path = Path::new("/vfs/raw_pages.idx");
    let factory = VfsIoFactory::new(vfs.clone(), path);
    assert!(!factory.exists());
    assert!(factory.open_existing(DiskAccessPerm::ReadOnly).is_err());
    assert!(VfsPageIo::open_existing(vfs.clone(), path, DiskAccessPerm::ReadOnly).is_err());

    vfs.mount_file(Path::new("/vfs/blocker.bin"), b"x");
    let blocked_factory = VfsIoFactory::new(vfs.clone(), Path::new("/vfs/blocker.bin/child.idx"));
    assert!(blocked_factory.create_truncated().is_err());

    let mut writable_handle = factory.create_truncated()?;
    assert!(factory.exists());
    assert_eq!(writable_handle.path_label(), "/vfs/raw_pages.idx");
    assert_eq!(writable_handle.page_count()?, 0);

    let sample_page = [0xAB_u8; PAGE_SIZE];
    writable_handle.write_raw_page(PageId::new(0), &sample_page)?;
    assert_eq!(writable_handle.page_count()?, 1);

    let mut out_page = [0_u8; PAGE_SIZE];
    writable_handle.read_raw_page(PageId::new(0), &mut out_page)?;
    assert_eq!(out_page, sample_page);

    // Out-of-bounds short read, u64 byte-offset overflow, read-only write denial, non-4096 size, and unlinked file.
    assert!(
        writable_handle
            .read_raw_page(PageId::new(5), &mut out_page)
            .is_err()
    );
    assert!(
        writable_handle
            .read_raw_page(PageId::new(u64::MAX), &mut out_page)
            .is_err()
    );

    let mut readonly_handle = factory.open_existing(DiskAccessPerm::ReadOnly)?;
    assert!(
        readonly_handle
            .write_raw_page(PageId::new(0), &sample_page)
            .is_err()
    );

    vfs.append_bytes(path, b"not-aligned")?;
    assert!(readonly_handle.page_count().is_err());

    writable_handle.truncate_pages(0)?;
    assert_eq!(writable_handle.page_count()?, 0);
    assert!(
        writable_handle
            .write_raw_page(PageId::new(u64::MAX), &sample_page)
            .is_err()
    );
    assert!(writable_handle.truncate_pages(u64::MAX).is_err());

    vfs.unlink_file(path)?;
    assert!(readonly_handle.page_count().is_err());
    assert!(
        readonly_handle
            .read_raw_page(PageId::new(0), &mut out_page)
            .is_err()
    );
    Ok(())
}
