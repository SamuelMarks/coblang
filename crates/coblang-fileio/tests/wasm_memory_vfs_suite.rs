//! Comprehensive unit tests for [`MemoryVfs`], [`VirtualFsBackend`], [`MemoryVfsStream`],
//! and `SEQUENTIAL`, `LINE SEQUENTIAL`, and `RELATIVE` file engines over virtual paged memory.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::io::SeekFrom;
use std::path::{Path, PathBuf};

use coblang_common::{FileConnectorId, FileStatusKind, Result};
use coblang_fileio::{
    AccessMode, AdvancingSpec, BackendWriteBuffering, CloseDisposition, FileLockRegistry,
    FilePresence, LineSequentialConfig, LineSequentialFileEngine, MemoryVfs, OpenMode,
    ReadDirection, ReadLockPolicy, RecordByteLen, RecordLayout, RelativeFileConfig,
    RelativeFileEngine, SequentialFileConfig, SequentialFileEngine, StorageBackend,
    StorageOpenRequest, VFS_PAGE_BYTES, VirtualFsBackend, global_memory_vfs, normalize_vfs_path,
};

/// Exercises [`normalize_vfs_path`], [`MemoryVfs`] equality, and paged `read_at`/`write_at`/`truncate`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn memory_vfs_paged_random_access_and_normalization() -> Result<()> {
    assert_eq!(normalize_vfs_path(Path::new("")), PathBuf::from("."));
    assert_eq!(
        normalize_vfs_path(Path::new("./a/../b/c.dat")),
        PathBuf::from("b/c.dat")
    );
    assert_eq!(
        normalize_vfs_path(Path::new("/tmp/./run.dat")),
        PathBuf::from("/tmp/run.dat")
    );

    let vfs = MemoryVfs::new();
    let cloned = vfs.clone();
    let separate = MemoryVfs::new();
    assert_eq!(vfs, cloned);
    assert_ne!(vfs, separate);

    let p = Path::new("./data/ledger.bin");
    assert!(!vfs.file_exists(p));
    assert_eq!(vfs.file_len(p), None);
    assert_eq!(vfs.read_file(p), None);
    assert!(vfs.read_at(p, 0, &mut [0_u8; 4]).is_err());

    let cross_page = vec![0x5A_u8; VFS_PAGE_BYTES + 300];
    vfs.mount_file(p, &cross_page);
    assert!(cloned.file_exists(Path::new("data/ledger.bin")));
    assert_eq!(vfs.file_len(p), Some((VFS_PAGE_BYTES + 300) as u64));
    assert_eq!(vfs.read_file(p), Some(cross_page));

    // Cross-page overwrite + sparse write past EOF + empty/past-EOF read_at.
    vfs.write_at(p, (VFS_PAGE_BYTES - 2) as u64, b"ABCD")?;
    let mut probe = [0_u8; 4];
    assert_eq!(vfs.read_at(p, (VFS_PAGE_BYTES - 2) as u64, &mut probe)?, 4);
    assert_eq!(&probe, b"ABCD");
    assert_eq!(vfs.read_at(p, 999_999, &mut probe)?, 0);
    assert_eq!(vfs.read_at(p, 0, &mut [])?, 0);

    let new_end = vfs.append_bytes(p, b"TAIL")?;
    assert_eq!(new_end, (VFS_PAGE_BYTES + 304) as u64);

    // Shrink into middle of page 0 (verifying tail zeroing on subsequent grow) and truncate to 0.
    vfs.truncate_file(p, 10)?;
    assert_eq!(vfs.file_len(p), Some(10));
    vfs.truncate_file(p, 16)?;
    let grown = vfs.read_file(p).unwrap_or_default();
    assert_eq!(grown.get(10..16), Some(&[0_u8; 6][..]));
    Ok(())
}

/// Exercises directory listing, rename, unlink, reset, and [`global_memory_vfs`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn memory_vfs_dir_listing_rename_unlink_and_reset() -> Result<()> {
    let vfs = MemoryVfs::new();
    vfs.mount_file(Path::new("in/a.dat"), b"111");
    vfs.mount_file(Path::new("in/b.dat"), b"222");
    vfs.mount_file(Path::new("/abs/c.dat"), b"333");

    assert_eq!(
        vfs.list_dir(Path::new("in")),
        vec![PathBuf::from("in/a.dat"), PathBuf::from("in/b.dat")]
    );
    assert_eq!(
        vfs.list_dir(Path::new(".")),
        vec![PathBuf::from("in/a.dat"), PathBuf::from("in/b.dat")]
    );
    assert_eq!(
        vfs.list_dir(Path::new("")),
        vec![PathBuf::from("in/a.dat"), PathBuf::from("in/b.dat")]
    );
    assert_eq!(
        vfs.list_dir(Path::new("/abs")),
        vec![PathBuf::from("/abs/c.dat")]
    );

    vfs.rename_file(Path::new("in/a.dat"), Path::new("out/a_moved.dat"))?;
    assert!(!vfs.file_exists(Path::new("in/a.dat")));
    assert_eq!(
        vfs.read_file(Path::new("out/a_moved.dat")),
        Some(b"111".to_vec())
    );
    assert!(
        vfs.rename_file(Path::new("missing.dat"), Path::new("x.dat"))
            .is_err()
    );

    vfs.unlink_file(Path::new("in/b.dat"))?;
    assert!(vfs.unlink_file(Path::new("in/b.dat")).is_err());

    vfs.reset_all();
    assert_eq!(vfs.list_dir(Path::new(".")).len(), 0);

    let g = global_memory_vfs();
    g.mount_file(Path::new("__vfs_unit_probe.tmp"), b"OK");
    assert_eq!(
        g.read_file(Path::new("__vfs_unit_probe.tmp")),
        Some(b"OK".to_vec())
    );
    g.unlink_file(Path::new("__vfs_unit_probe.tmp"))?;
    Ok(())
}

/// Exercises [`StorageBackend`] open dispositions and [`MemoryVfsStream`] seek/read/write error branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn memory_vfs_storage_backend_all_dispositions() -> Result<()> {
    let mut vfs = MemoryVfs::new();
    assert_eq!(
        vfs.default_write_buffering(),
        BackendWriteBuffering::DirectPerRecord
    );
    let p = Path::new("stream.dat");
    assert_eq!(vfs.path_exists(p), FilePresence::Absent);
    assert!(vfs.open_stream(p, StorageOpenRequest::ReadOnly).is_err());
    assert!(
        vfs.open_stream(p, StorageOpenRequest::ReadWriteExisting)
            .is_err()
    );
    assert!(
        vfs.open_stream(p, StorageOpenRequest::AppendExisting)
            .is_err()
    );

    {
        let mut s = vfs.open_stream(p, StorageOpenRequest::CreateTruncateWrite)?;
        s.write_bytes(b"HELLO")?;
        s.flush_bytes()?;
        assert_eq!(s.seek_pos(SeekFrom::Start(0))?, 0);
        let mut buf = [0_u8; 5];
        assert_eq!(s.read_bytes(&mut buf)?, 5);
        assert_eq!(&buf, b"HELLO");
    }
    assert_eq!(vfs.path_exists(p), FilePresence::Present);

    {
        let mut ro = vfs.open_stream(p, StorageOpenRequest::ReadOnly)?;
        assert!(ro.write_bytes(b"X").is_err());
        assert!(ro.seek_pos(SeekFrom::Current(-10)).is_err());
        assert_eq!(ro.seek_pos(SeekFrom::End(-2))?, 3);
        assert_eq!(ro.seek_pos(SeekFrom::Current(1))?, 4);
    }

    {
        let mut rw = vfs.open_stream(p, StorageOpenRequest::ReadWriteExisting)?;
        let _ignored = rw.seek_pos(SeekFrom::Start(1))?;
        rw.write_bytes(b"A")?;
    }
    assert_eq!(vfs.read_file(p), Some(b"HALLO".to_vec()));

    {
        let mut ap = vfs.open_stream(p, StorageOpenRequest::AppendExisting)?;
        ap.write_bytes(b"!")?;
    }
    assert_eq!(vfs.read_file(p), Some(b"HALLO!".to_vec()));

    let p2 = Path::new("created_rw.dat");
    let _ignored = vfs.open_stream(p2, StorageOpenRequest::ReadWriteCreate)?;
    let _ignored = vfs.open_stream(p2, StorageOpenRequest::CreateTruncateReadWrite)?;
    let p3 = Path::new("created_ap.dat");
    let mut ap_new = vfs.open_stream(p3, StorageOpenRequest::AppendCreate)?;
    ap_new.write_bytes(b"Z")?;
    drop(ap_new);
    vfs.remove_path(p3)?;
    assert_eq!(vfs.path_exists(p3), FilePresence::Absent);
    Ok(())
}

/// Exercises `SEQUENTIAL` and `LINE SEQUENTIAL` engines end-to-end over [`MemoryVfs`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_engines_sequential_and_line_over_memory_vfs() -> Result<()> {
    let vfs = MemoryVfs::new();
    let locks = FileLockRegistry::new();
    let len8 = RecordByteLen::try_new(8)?;

    let seq_path = Path::new("/vfs/seq.dat");
    let seq_cfg = SequentialFileConfig::new(
        "SEQ-F",
        FileConnectorId::new(1),
        RecordLayout::Fixed {
            record_len: len8,
            padding_byte: b' ',
        },
    );
    let mut seq = SequentialFileEngine::with_backend(seq_cfg, Box::new(vfs.clone()), locks.clone());
    assert_eq!(
        seq.open(seq_path, OpenMode::Output),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        seq.write_record(b"REC-0001", AdvancingSpec::NoneRaw).status,
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        seq.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        seq.open(seq_path, OpenMode::Input),
        FileStatusKind::Success00.code()
    );
    assert_eq!(seq.read_next().record.as_deref(), Some(&b"REC-0001"[..]));
    assert_eq!(
        seq.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );

    let ls_path = Path::new("/vfs/lines.txt");
    let ls_cfg = LineSequentialConfig::new(
        "LS-F",
        FileConnectorId::new(2),
        RecordLayout::Fixed {
            record_len: len8,
            padding_byte: b' ',
        },
    );
    let mut ls = LineSequentialFileEngine::with_backend(ls_cfg, Box::new(vfs), locks);
    assert_eq!(
        ls.open(ls_path, OpenMode::Output),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        ls.write_record(b"LINE-A  ", AdvancingSpec::DefaultSingleLine),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        ls.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        ls.open(ls_path, OpenMode::Input),
        FileStatusKind::Success00.code()
    );
    let mut line_buf = [0_u8; 8];
    assert_eq!(
        ls.read_next_into(&mut line_buf).status,
        FileStatusKind::Success00.code()
    );
    assert_eq!(&line_buf, b"LINE-A  ");
    assert_eq!(
        ls.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );
    Ok(())
}

/// Exercises `RELATIVE` dynamic random and sequential slot operations over [`MemoryVfs`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_engine_relative_over_memory_vfs() -> Result<()> {
    let vfs = MemoryVfs::new();
    let locks = FileLockRegistry::new();
    let len8 = RecordByteLen::try_new(8)?;
    let rel_path = Path::new("/vfs/rel.dat");
    let rel_cfg = RelativeFileConfig::new(
        "REL-F",
        FileConnectorId::new(3),
        AccessMode::Dynamic,
        RecordLayout::Fixed {
            record_len: len8,
            padding_byte: b' ',
        },
    );
    let mut rel = RelativeFileEngine::with_backend(rel_cfg, Box::new(vfs), locks);
    assert_eq!(
        rel.open(rel_path, OpenMode::Output),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        rel.write_keyed(3, b"SLOT-003").status,
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        rel.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        rel.open(rel_path, OpenMode::Input),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        rel.read_random(3, ReadLockPolicy::DefaultLock)
            .record
            .as_deref(),
        Some(&b"SLOT-003"[..])
    );
    assert_eq!(
        rel.read_sequential(ReadDirection::Next, ReadLockPolicy::DefaultLock)
            .status,
        FileStatusKind::AtEnd10.code()
    );
    assert_eq!(
        rel.close(CloseDisposition::Normal),
        FileStatusKind::Success00.code()
    );

    let mut vfs2 = MemoryVfs::new();
    vfs2.mount_file(Path::new("/vfs/big.bin"), &vec![b'A'; 5000]);
    vfs2.truncate_file(Path::new("/vfs/big.bin"), 4096)?;
    assert_eq!(vfs2.file_len(Path::new("/vfs/big.bin")), Some(4096));
    assert!(
        vfs2.truncate_file(Path::new("/vfs/big.bin"), u64::from(u32::MAX))
            .is_err()
    );
    assert!(
        vfs2.write_at(Path::new("/vfs/big.bin"), u64::MAX, b"X")
            .is_err()
    );
    let mut rw_st = vfs2.open_stream(
        Path::new("/vfs/big.bin"),
        StorageOpenRequest::ReadWriteExisting,
    )?;
    let _ignored = rw_st.seek_pos(SeekFrom::Start(u64::from(u32::MAX)))?;
    assert!(rw_st.write_bytes(b"X").is_err());

    // Ancestor regular-file (`ENOTDIR`) guard on `write_at`, `append_bytes`, `truncate_file`, and `open_stream`:
    assert!(
        vfs2.write_at(Path::new("/vfs/big.bin/child.dat"), 0, b"X")
            .is_err()
    );
    assert!(
        vfs2.append_bytes(Path::new("/vfs/big.bin/child.dat"), b"X")
            .is_err()
    );
    assert!(
        vfs2.truncate_file(Path::new("/vfs/big.bin/child.dat"), 0)
            .is_err()
    );
    assert!(
        vfs2.open_stream(
            Path::new("/vfs/big.bin/child.dat"),
            StorageOpenRequest::CreateTruncateWrite,
        )
        .is_err()
    );
    Ok(())
}

/// Forwarding [`HostFsDelegate`] backed by an isolated [`MemoryVfs`] for host-delegation tests.
#[derive(Debug, Default)]
struct ForwardingHostDelegate {
    /// Backing in-memory virtual store receiving forwarded calls.
    inner: MemoryVfs,
}

impl VirtualFsBackend for ForwardingHostDelegate {
    /// Mounts `bytes` at `path` inside `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `bytes` - Payload bytes.
    fn mount_file(&self, path: &Path, bytes: &[u8]) {
        self.inner.mount_file(path, bytes);
    }

    /// Reads `path` from `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        self.inner.read_file(path)
    }

    /// Checks whether `path` exists in `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn file_exists(&self, path: &Path) -> bool {
        self.inner.file_exists(path)
    }

    /// Queries the byte length of `path` in `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn file_len(&self, path: &Path) -> Option<u64> {
        self.inner.file_len(path)
    }

    /// Reads bytes from `path` at `offset` inside `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `offset` - Zero-based byte offset.
    /// * `dst` - Destination buffer.
    fn read_at(&self, path: &Path, offset: u64, dst: &mut [u8]) -> Result<usize> {
        self.inner.read_at(path, offset, dst)
    }

    /// Writes `src` to `path` at `offset` inside `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `offset` - Zero-based byte offset.
    /// * `src` - Source bytes.
    fn write_at(&self, path: &Path, offset: u64, src: &[u8]) -> Result<()> {
        self.inner.write_at(path, offset, src)
    }

    /// Appends `src` to `path` inside `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `src` - Bytes to append.
    fn append_bytes(&self, path: &Path, src: &[u8]) -> Result<u64> {
        self.inner.append_bytes(path, src)
    }

    /// Truncates `path` to `new_len` inside `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    /// * `new_len` - Target byte length.
    fn truncate_file(&self, path: &Path, new_len: u64) -> Result<()> {
        self.inner.truncate_file(path, new_len)
    }

    /// Unlinks `path` from `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Virtual file path.
    fn unlink_file(&self, path: &Path) -> Result<()> {
        self.inner.unlink_file(path)
    }

    /// Renames `from` to `to` inside `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `from` - Source virtual path.
    /// * `to` - Destination virtual path.
    fn rename_file(&self, from: &Path, to: &Path) -> Result<()> {
        self.inner.rename_file(from, to)
    }

    /// Lists files under `dir` inside `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory prefix.
    fn list_dir(&self, dir: &Path) -> Vec<PathBuf> {
        self.inner.list_dir(dir)
    }

    /// Clears all entries in `self.inner`.
    fn reset_all(&self) {
        self.inner.reset_all();
    }
}

impl coblang_fileio::HostFsDelegate for ForwardingHostDelegate {
    /// Opens a delegated stream on a cloned handle of `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target file path.
    /// * `request` - Open request mode.
    fn open_host_stream(
        &self,
        path: &Path,
        request: StorageOpenRequest,
    ) -> Result<Box<dyn coblang_fileio::RandomAccessStream>> {
        let mut handle = self.inner.clone();
        handle.open_stream(path, request)
    }
}

/// Exercises `MemoryVfs` host-delegate forwarding, small-ceiling append overflow, and FCD/varying guards.
///
/// # Errors
///
/// Returns `CoblangError` if any expected-ok VFS or stream operation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn memory_vfs_host_delegate_append_ceiling_and_fcd_varying_guards() -> Result<()> {
    use coblang_fileio::{DecodedFcd, VaryingHeaderFormat};
    use std::sync::Arc;

    assert!(DecodedFcd::decode(&[0_u8; 4]).is_err());
    assert!(RecordLayout::varying(4, 0, VaryingHeaderFormat::TwoByteBigEndian).is_err());

    let mut vfs = MemoryVfs::new();
    let delegate = Arc::new(ForwardingHostDelegate::default());
    vfs.install_host_delegate(Some(delegate));
    assert_eq!(
        vfs.default_write_buffering(),
        BackendWriteBuffering::SlabBuffered
    );

    let p1 = Path::new("/host/a.dat");
    let p2 = Path::new("/host/b.dat");
    vfs.mount_file(p1, b"AB");
    assert!(vfs.file_exists(p1));
    assert_eq!(vfs.file_len(p1), Some(2));
    assert_eq!(vfs.read_file(p1).as_deref(), Some(b"AB".as_slice()));
    let mut rbuf = [0_u8; 2];
    assert_eq!(vfs.read_at(p1, 0, &mut rbuf)?, 2);
    assert_eq!(&rbuf, b"AB");
    vfs.write_at(p1, 2, b"CD")?;
    assert_eq!(vfs.append_bytes(p1, b"EF")?, 6);
    vfs.truncate_file(p1, 4)?;
    vfs.rename_file(p1, p2)?;
    assert_eq!(vfs.list_dir(Path::new("/host")).len(), 1);
    let mut stream = vfs.open_stream(p2, StorageOpenRequest::ReadOnly)?;
    assert_eq!(stream.read_bytes(&mut rbuf)?, 2);
    vfs.unlink_file(p2)?;
    vfs.mount_file(p1, b"Z");
    vfs.reset_all();
    assert!(!vfs.file_exists(p1));
    vfs.install_host_delegate(None);

    let mut capped = MemoryVfs::with_max_file_bytes(6);
    let cp = Path::new("/cap.dat");
    capped.mount_file(cp, b"12345");
    assert!(capped.append_bytes(cp, b"67").is_err());
    let mut app_st = capped.open_stream(cp, StorageOpenRequest::AppendExisting)?;
    assert!(app_st.write_bytes(b"67").is_err());
    Ok(())
}
