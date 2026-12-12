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
        let _ = rw.seek_pos(SeekFrom::Start(1))?;
        rw.write_bytes(b"A")?;
    }
    assert_eq!(vfs.read_file(p), Some(b"HALLO".to_vec()));

    {
        let mut ap = vfs.open_stream(p, StorageOpenRequest::AppendExisting)?;
        ap.write_bytes(b"!")?;
    }
    assert_eq!(vfs.read_file(p), Some(b"HALLO!".to_vec()));

    let p2 = Path::new("created_rw.dat");
    let _ = vfs.open_stream(p2, StorageOpenRequest::ReadWriteCreate)?;
    let _ = vfs.open_stream(p2, StorageOpenRequest::CreateTruncateReadWrite)?;
    let p3 = Path::new("created_ap.dat");
    let mut ap_new = vfs.open_stream(p3, StorageOpenRequest::AppendCreate)?;
    ap_new.write_bytes(b"Z")?;
    drop(ap_new);
    vfs.remove_path(p3)?;
    assert_eq!(vfs.path_exists(p3), FilePresence::Absent);
    Ok(())
}

/// Exercises `SEQUENTIAL` and `LINE SEQUENTIAL` engines end-to-end over [`MemoryVfs`].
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
    let _ = rw_st.seek_pos(SeekFrom::Start(u64::from(u32::MAX)))?;
    assert!(rw_st.write_bytes(b"X").is_err());
    Ok(())
}
