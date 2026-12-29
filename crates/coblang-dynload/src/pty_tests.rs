//! Unit tests for `src`.

use super::*;

#[cfg(unix)]
use std::io::{Read, Write};

/// Serializes unit tests that read or override the process-wide [`DynloadFsProbe`] table.
fn lock_dynload_fs_probe_test() -> std::sync::MutexGuard<'static, ()> {
    /// Shared mutex guarding [`register_dynload_fs_probe`] mutations against concurrent probe readers.
    static PROBE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    PROBE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(unix)]
/// Configurable mock [`PtyBackend`] for deterministic error-branch testing.
struct MockPtyBackend {
    /// Return value of `openpt`.
    master_fd: c_int,
    /// Return value of `grant`.
    grant_rc: c_int,
    /// Return value of `unlock`.
    unlock_rc: c_int,
    /// Whether `slave_name` returns a non-null C string.
    has_name: bool,
    /// Return value of `open_slave`.
    slave_fd: c_int,
}

#[cfg(unix)]
impl PtyBackend for MockPtyBackend {
    /// Returns configured `master_fd`.
    fn openpt(&self) -> c_int {
        self.master_fd
    }
    /// Returns configured `grant_rc`.
    ///
    /// # Arguments
    ///
    /// * `_master_fd` - Ignored master PTY descriptor.
    fn grant(&self, _master_fd: c_int) -> c_int {
        self.grant_rc
    }
    /// Returns configured `unlock_rc`.
    ///
    /// # Arguments
    ///
    /// * `_master_fd` - Ignored master PTY descriptor.
    fn unlock(&self, _master_fd: c_int) -> c_int {
        self.unlock_rc
    }
    /// Returns `"/dev/null"` or null based on `has_name`.
    ///
    /// # Arguments
    ///
    /// * `_master_fd` - Ignored master PTY descriptor.
    fn slave_name(&self, _master_fd: c_int) -> *const c_char {
        if self.has_name {
            c"/dev/null".as_ptr()
        } else {
            core::ptr::null()
        }
    }
    /// Returns configured `slave_fd`.
    ///
    /// # Arguments
    ///
    /// * `_path` - Ignored slave path pointer.
    fn open_slave(&self, _path: *const c_char) -> c_int {
        self.slave_fd
    }
    /// No-op close stub.
    ///
    /// # Arguments
    ///
    /// * `_fd` - Ignored descriptor.
    fn close_fd(&self, _fd: c_int) {}
    /// No-op raw mode stub.
    ///
    /// # Arguments
    ///
    /// * `_slave_fd` - Ignored slave descriptor.
    /// * `_ws` - Ignored terminal geometry.
    fn configure_slave_raw(&self, _slave_fd: c_int, _ws: &RawPtyWinsize) {}
    /// No-op nonblocking stub.
    ///
    /// # Arguments
    ///
    /// * `_master_fd` - Ignored master descriptor.
    fn set_master_nonblocking(&self, _master_fd: c_int) {}
}

#[cfg(unix)]
/// Exercises real POSIX PTY allocation and all mock/invalid-fd branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn open_raw_pty_pair_and_all_failure_branches() {
    assert!(open_raw_pty_pair(0, 80, "pty_zero_rows").is_err());
    assert!(open_raw_pty_pair(25, 0, "pty_zero_cols").is_err());
    for (r, c) in [(0_u16, 80_u16), (25_u16, 80_u16)] {
        if let Ok((mut master_file, slave_fd)) = open_raw_pty_pair(r, c, "pty_live") {
            let mut slave_file = std::fs::File::from(slave_fd);
            assert!(slave_file.write_all(b"Z").is_ok());
            let mut buf = [0_u8; 1];
            assert_eq!(master_file.read(&mut buf).ok(), Some(1));
            assert_eq!(buf[0], b'Z');
        }
    }

    // Exercise invalid-fd branches on `PosixPtyBackend` helpers (`close`, `tcgetattr != 0`, `fcntl < 0`).
    let ws = RawPtyWinsize {
        row: 24,
        col: 80,
        xpixel: 0,
        ypixel: 0,
    };
    PosixPtyBackend.close_fd(-1);
    PosixPtyBackend.configure_slave_raw(-1, &ws);
    PosixPtyBackend.set_master_nonblocking(-1);

    assert_eq!(
        open_raw_pty_pair_with_backend(
            25,
            80,
            "t_ok",
            &MockPtyBackend {
                master_fd: 3,
                grant_rc: 0,
                unlock_rc: 0,
                has_name: true,
                slave_fd: 4,
            },
        )
        .ok(),
        Some((3, 4))
    );
    for failing in [
        MockPtyBackend {
            master_fd: -1,
            grant_rc: 0,
            unlock_rc: 0,
            has_name: true,
            slave_fd: 4,
        },
        MockPtyBackend {
            master_fd: 3,
            grant_rc: -1,
            unlock_rc: 0,
            has_name: true,
            slave_fd: 4,
        },
        MockPtyBackend {
            master_fd: 3,
            grant_rc: 0,
            unlock_rc: -1,
            has_name: true,
            slave_fd: 4,
        },
        MockPtyBackend {
            master_fd: 3,
            grant_rc: 0,
            unlock_rc: 0,
            has_name: false,
            slave_fd: 4,
        },
        MockPtyBackend {
            master_fd: 3,
            grant_rc: 0,
            unlock_rc: 0,
            has_name: true,
            slave_fd: -1,
        },
    ] {
        assert!(open_raw_pty_pair_with_backend(25, 80, "t_err", &failing).is_err());
    }
}

#[cfg(windows)]
/// Configurable mock [`Win32ConPtyBackend`] for deterministic error-branch testing.
struct MockWin32ConPtyBackend {
    /// Number of `create_pipe` calls allowed to succeed (`0`, `1`, or `2`).
    pipes_ok: std::cell::Cell<u8>,
    /// `(hresult, hpcon)` returned by `create_pseudo_console`.
    pty_res: (i32, usize),
}

#[cfg(windows)]
impl Win32ConPtyBackend for MockWin32ConPtyBackend {
    /// Succeeds while `pipes_ok > 0` by delegating to [`Kernel32ConPtyBackend`].
    fn create_pipe_raw(&self) -> (c_int, *mut c_void, *mut c_void) {
        let rem = self.pipes_ok.get();
        if rem == 0 {
            (0, core::ptr::null_mut(), core::ptr::null_mut())
        } else {
            self.pipes_ok.set(rem - 1);
            Kernel32ConPtyBackend.create_pipe_raw()
        }
    }

    /// Returns configured `pty_res`.
    ///
    /// # Arguments
    ///
    /// * `_coord` - Ignored terminal size.
    /// * `_pty_in` - Ignored input pipe handle.
    /// * `_pty_out` - Ignored output pipe handle.
    fn create_pseudo_console(
        &self,
        _coord: u32,
        _pty_in: *mut c_void,
        _pty_out: *mut c_void,
    ) -> (i32, usize) {
        self.pty_res
    }
}

#[cfg(windows)]
/// Exercises Win32 `ConPTY`, `PeekNamedPipe`, `FormatMessageW`, `LoadLibraryExW`, and `resolve_in_current_process` branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn win32_conpty_and_dl_all_branches() {
    let _probe_guard = lock_dynload_fs_probe_test();
    assert!(open_conpty_session(25, 0, "zero_c").is_err());
    for (r, c) in [(0_u16, 80_u16), (25_u16, 80_u16)] {
        if let Ok(sess) = open_conpty_session(r, c, "live_conpty") {
            assert_eq!(win32_pipe_available_bytes(&sess.host_output), 0);
        }
    }

    for (pipes_ok, pty_res) in [
        (0_u8, (0, 1)),
        (1_u8, (0, 1)),
        (2_u8, (-1, 1)),
        (2_u8, (0, 0)),
    ] {
        let mock = MockWin32ConPtyBackend {
            pipes_ok: std::cell::Cell::new(pipes_ok),
            pty_res,
        };
        assert!(open_conpty_session_with_backend(25, 80, "mock_err", &mock).is_err());
    }

    let reg_path = std::env::temp_dir().join(format!("coblang-peek-{}", std::process::id()));
    let miss_path = reg_path.with_extension("missing");
    let _ignored = std::fs::write(&reg_path, b"not_a_pipe");
    for p in [&miss_path, &reg_path] {
        if let Ok(reg_file) = std::fs::File::open(p) {
            assert_eq!(win32_pipe_available_bytes(&reg_file), 0);
        }
    }
    let _ignored = std::fs::remove_file(&reg_path);

    assert_eq!(format_win32_error_slice(126, &[]), "Win32 error 126");
    assert_eq!(
        format_win32_error_slice(5, &[b'O'.into(), b'K'.into()]),
        "OK"
    );

    assert!(
        open_shared_object_with_scope(Path::new("bad\0.dll"), SymbolVisibilityScope::Local)
            .is_err()
    );
    assert!(
        open_shared_object_with_scope(Path::new("kernel32.dll"), SymbolVisibilityScope::Local)
            .is_ok()
    );
    assert!(
        open_shared_object_with_scope(
            Path::new("C:\\definitely_missing_coblang_mod"),
            SymbolVisibilityScope::Global,
        )
        .is_err()
    );
    assert!(
        open_shared_object_with_scope(
            Path::new("C:\\definitely_missing_coblang_mod.dll"),
            SymbolVisibilityScope::Global,
        )
        .is_err()
    );

    assert!(resolve_in_current_process("BAD\0SYM").is_none());
    assert!(resolve_in_current_process("GetCurrentProcessId").is_some());
    assert!(resolve_in_current_process("DEFINITELY_MISSING_WIN32_SYMBOL_999").is_none());
}

/// Verifies `is_macho_or_elf_file` across missing, short, text, ELF, and Mach-O headers (`0148`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn macho_or_elf_extensionless_binary_probe() {
    let _probe_guard = lock_dynload_fs_probe_test();
    let dir = std::env::temp_dir().join(format!("coblang-binprobe-{}", std::process::id()));
    let _ignored = std::fs::create_dir_all(&dir);
    assert!(!is_macho_or_elf_file(&dir.join("missing")));
    let short_p = dir.join("short");
    let _ignored = std::fs::write(&short_p, b"xy");
    assert!(!is_macho_or_elf_file(&short_p));
    let txt_p = dir.join("text");
    let _ignored = std::fs::write(&txt_p, b"IDENTIFICATION");
    assert!(!is_macho_or_elf_file(&txt_p));
    let elf_p = dir.join("ELFBIN");
    let _ignored = std::fs::write(&elf_p, [0x7F, b'E', b'L', b'F', 0, 0]);
    assert!(is_macho_or_elf_file(&elf_p));
    let macho_p = dir.join("machobin");
    let _ignored = std::fs::write(&macho_p, [0xCF, 0xFA, 0xED, 0xFE, 0, 0]);
    assert!(is_macho_or_elf_file(&macho_p));
    assert!(resolve_and_load_module("ELFBIN", std::slice::from_ref(&dir)).is_err());
    assert!(resolve_and_load_module("MACHObin", std::slice::from_ref(&dir)).is_err());
    let mz_p = dir.join("pebin");
    let _ignored = std::fs::write(&mz_p, [b'M', b'Z', 0x90, 0x00]);
    assert!(is_macho_or_elf_file(&mz_p));
    let _ignored = std::fs::remove_dir_all(&dir);
}

/// Covers [`register_static_tu_entry`], [`lookup_static_tu_entry`], and [`lookup_static_tu_code_ptr`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn static_tu_entry_registration_and_lookup_coverage() {
    /// Sample static TU entrypoint returning `17`.
    extern "C" fn sample_tu_fn() -> i32 {
        17
    }
    /// Second sample static TU entrypoint returning `23`.
    extern "C" fn sample_tu_alias_fn() -> i32 {
        23
    }
    let sym = ResolvedEntrySymbol::from_cobol_in_binary(sample_tu_fn, None, None);
    let sym_alias =
        ResolvedEntrySymbol::from_cobol_in_binary(sample_tu_alias_fn, Some(0xCAFE_1234), None);
    register_static_tu_entry("   ", sym);
    assert!(lookup_static_tu_entry("   ").is_none());
    assert!(lookup_static_tu_code_ptr(0).is_none());
    register_static_tu_entry("WASM_STATIC_TU_ALIAS", sym_alias);
    register_static_tu_entry("WASM_STATIC_TU_PROG", sym);
    let found = lookup_static_tu_entry(" wasm_static_tu_prog ");
    assert_eq!(found.map(ResolvedEntrySymbol::call), Some(17));
    assert_eq!(
        lookup_static_tu_entry("WASM_STATIC_TU_ALIAS").map(ResolvedEntrySymbol::call),
        Some(23)
    );
    let fn_addr = sym.as_fn_ptr().expose_provenance();
    assert_eq!(
        lookup_static_tu_code_ptr(fn_addr).map(|(_, n)| n),
        Some(String::from("WASM_STATIC_TU_PROG"))
    );
    assert_eq!(
        lookup_static_tu_code_ptr(0xCAFE_1234).map(|(_, n)| n),
        Some(String::from("WASM_STATIC_TU_ALIAS"))
    );
    assert!(lookup_static_tu_code_ptr(0xDEAD_9999).is_none());
}

/// Exercises custom [`DynloadFsProbe`] registration and reset to [`DynloadFsProbe::std_fs`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn custom_dynload_fs_probe_registration_and_reset() {
    /// Synthetic `is_file` probe returning `true` only for `"virtual.wasm"`.
    ///
    /// # Arguments
    ///
    /// * `p` - Candidate path.
    fn fake_is_file(p: &Path) -> bool {
        p == Path::new("virtual.wasm")
    }
    /// Synthetic `is_dir` probe returning `true` only for `"vdir"`.
    ///
    /// # Arguments
    ///
    /// * `p` - Candidate path.
    fn fake_is_dir(p: &Path) -> bool {
        p == Path::new("vdir")
    }
    /// Synthetic `read_dir` probe returning `"vdir"` for `"."`.
    ///
    /// # Arguments
    ///
    /// * `p` - Directory path.
    fn fake_read_dir(p: &Path) -> Option<Vec<PathBuf>> {
        (p == Path::new(".")).then(|| vec![PathBuf::from("vdir")])
    }
    /// Synthetic `read_prefix4` probe returning `\0asm` for `"vdir/sub.wasm"` and `"virtual.wasm"`.
    ///
    /// # Arguments
    ///
    /// * `p` - File path.
    fn fake_prefix4(p: &Path) -> Option<[u8; 4]> {
        (p == Path::new("vdir/sub.wasm") || p == Path::new("virtual.wasm")).then_some(*b"\0asm")
    }
    /// Synthetic `current_dir` probe returning `"/virtual_pwd"`.
    fn fake_cwd() -> PathBuf {
        PathBuf::from("/virtual_pwd")
    }

    let _probe_guard = lock_dynload_fs_probe_test();
    register_dynload_fs_probe(Some(DynloadFsProbe {
        is_file: fake_is_file,
        is_dir: fake_is_dir,
        read_dir: fake_read_dir,
        read_prefix4: fake_prefix4,
        current_dir: fake_cwd,
    }));
    assert!(dynload_is_file(Path::new("virtual.wasm")));
    assert!(!dynload_is_file(Path::new("other.wasm")));
    assert!(dynload_is_dir(Path::new("vdir")));
    assert_eq!(
        dynload_read_dir(Path::new(".")),
        Some(vec![PathBuf::from("vdir")])
    );
    assert_eq!(dynload_read_dir(Path::new("missing")), None);
    assert_eq!(
        dynload_read_prefix4(Path::new("virtual.wasm")),
        Some(*b"\0asm")
    );
    assert_eq!(
        dynload_read_prefix4(Path::new("vdir/sub.wasm")),
        Some(*b"\0asm")
    );
    assert_eq!(dynload_read_prefix4(Path::new("other.wasm")), None);
    assert_eq!(dynload_current_dir(), PathBuf::from("/virtual_pwd"));
    assert!(is_macho_or_elf_file(Path::new("virtual.wasm")));
    assert_eq!(
        expand_preload_placeholders("$PWD/mod"),
        String::from("/virtual_pwd/mod")
    );

    register_dynload_fs_probe(None);
    assert!(!dynload_is_file(Path::new(
        "/definitely/missing/virtual.wasm"
    )));
}
