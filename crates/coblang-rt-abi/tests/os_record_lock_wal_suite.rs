//! Real multi-process OS byte-range record-lock (`fcntl(F_SETLK)` / `LockFileEx`) contention
//! verification for [`coblang_rt::fileio_abi::new_os_byte_range_lock_registry`] (`Phase G2`).

#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{FileConnectorId, FileStatusKind, RecordLockSlotOffset, Result};
use coblang_fileio::LockOutcome;
use coblang_rt::fileio_abi::new_os_byte_range_lock_registry;

/// Monotonic nonce for isolated multi-process lock directories.
static PROC_LOCK_SEQ: AtomicU64 = AtomicU64::new(1);

/// Allocates a fresh temporary directory for cross-process lock testing.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_lock_dir() -> Result<PathBuf> {
    let id = PROC_LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-os-rlock-{}-{id}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Verifies true cross-process OS kernel byte-range record locking (`"51"` contention & unlock).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cross_process_os_byte_range_record_lock_contention() -> Result<()> {
    let slot = RecordLockSlotOffset::from_key_bytes(b"ACCT-PRIMARY-0001");
    if let Ok(lock_dir_str) = std::env::var("COBLANG_CHILD_RLOCK_DIR") {
        let lock_dir = PathBuf::from(lock_dir_str);
        let data_file = lock_dir.join("shared.isam");
        let reg = new_os_byte_range_lock_registry(lock_dir);
        let outcome = reg.acquire_record_lock_slot(&data_file, FileConnectorId::new(1), slot);
        assert_eq!(outcome, LockOutcome::Granted);
        println!("LOCKED");
        std::io::stdout().flush()?;
        let mut line = String::new();
        let _ignored = std::io::stdin().read_line(&mut line)?;
        reg.release_single_lock_slot(&data_file, FileConnectorId::new(1), slot);
        println!("RELEASED");
        std::io::stdout().flush()?;
        return Ok(());
    }

    let lock_dir = make_lock_dir()?;
    let data_file = lock_dir.join("shared.isam");
    std::fs::write(&data_file, b"stub")?;

    let exe = std::env::current_exe()?;
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "cross_process_os_byte_range_record_lock_contention",
            "--nocapture",
        ])
        .env("COBLANG_CHILD_RLOCK_DIR", &lock_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;

    let Some(child_out) = child.stdout.take() else {
        let _ignored = child.kill();
        let _ignored = child.wait();
        return Ok(());
    };
    let mut reader = BufReader::new(child_out);
    let mut ready = String::new();
    while reader.read_line(&mut ready)? > 0 {
        if ready.contains("LOCKED") {
            break;
        }
        ready.clear();
    }
    assert!(ready.contains("LOCKED"));

    let parent_reg = new_os_byte_range_lock_registry(lock_dir.clone());
    let other_slot = RecordLockSlotOffset::from_key_bytes(b"ACCT-PRIMARY-0002");

    // Parent process must be denied `"51"` on `slot`, while `other_slot` is granted `"00"`!
    assert_eq!(
        parent_reg.check_slot_not_locked_by_other(&data_file, FileConnectorId::new(9), slot),
        LockOutcome::Denied(FileStatusKind::RecordLocked51)
    );
    assert_eq!(
        parent_reg.acquire_record_lock_slot(&data_file, FileConnectorId::new(9), slot),
        LockOutcome::Denied(FileStatusKind::RecordLocked51)
    );
    assert_eq!(
        parent_reg.acquire_record_lock_slot(&data_file, FileConnectorId::new(9), other_slot),
        LockOutcome::Granted
    );
    parent_reg.release_single_lock_slot(&data_file, FileConnectorId::new(9), other_slot);

    if let Some(mut sin) = child.stdin.take() {
        sin.write_all(b"GO\n")?;
        sin.flush()?;
    }
    let status = child.wait()?;
    assert!(status.success());

    // Once child releases `slot`, parent immediately acquires `"00"`!
    assert_eq!(
        parent_reg.acquire_record_lock_slot(&data_file, FileConnectorId::new(9), slot),
        LockOutcome::Granted
    );
    parent_reg.release_all_record_locks(&data_file, FileConnectorId::new(9));

    std::fs::remove_dir_all(&lock_dir)?;
    Ok(())
}
