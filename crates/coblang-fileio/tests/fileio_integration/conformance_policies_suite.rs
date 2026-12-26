//! Integration tests for `coblang-fileio` conformance policies.
//!
//! Covers `IO_<NAME>` overrides, `$VAR` / `COB_FILE_PATH` / pipe / colon-device / concatenated
//! `ASSIGN` resolution, `CarriageControlTracker`, `SequentialAdvancingMode`, `LineSequential`
//! `I-O` `REWRITE` / split / tab / control-char validation, `sync_flush`, and `delete_file_with_policy`.

use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, FileConnectorId, FileStatusKind, Result};
use coblang_fileio::types::CarriageControlTracker;
use coblang_fileio::{
    AccessMode, AdvancingDeclaration, AdvancingPhase, AdvancingSpec, AssignPrefixPolicy,
    AssignResolutionConfig, AssignResolutionOrigin, AssignSource, CloseDisposition,
    ConnectorStateMachine, ControlCharValidationPolicy, DeleteFileMissingPolicy, FileLockRegistry,
    FileOptionality, FileOrganization, FilePresence, InMemoryFileSystem, IoErrorContext,
    IoFileFormatOverride, LineSequentialConfig, LineSequentialEnvOptions, LineSequentialFileEngine,
    LineSequentialIoPolicy, LineSplitPolicy, LiteralEnvPolicy, MapEnv, NullEscapePolicy, OpenMode,
    PipeDirection, RandomAccessStream, RecordLayout, ReelMediumKind, RelativeFileConfig,
    RelativeFileEngine, ResolvedAssignTarget, SequentialAdvancingMode, SequentialFileConfig,
    SequentialFileEngine, StandardDevice, StorageBackend, StorageOpenRequest, TabHandlingPolicy,
    TrailingSpacePolicy, VaryingHeaderFormat, classify_io_error, env_flag_disabled,
    env_flag_enabled, make_status_code, parse_io_file_override, parse_io_file_override_str,
    resolve_assign_target, resolve_cob_file_path_with_probe, split_concatenated_paths,
};

/// Bitmask of simulated I/O faults injected by [`FaultyBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct FaultInjectionMask(u8);

impl FaultInjectionMask {
    /// Fail `flush_bytes` and `remove_path` with `PermissionDenied`.
    const FLUSH_AND_REMOVE: Self = Self(0x03);
    /// Fail `seek_pos` on the 2nd+ seek (for `REWRITE` seek error).
    const REWRITE_SEEK: Self = Self(0x04);

    /// Returns `true` when `flush_bytes` fault injection is active.
    #[must_use]
    const fn fail_flush(self) -> bool {
        (self.0 & 0x01) != 0
    }

    /// Returns `true` when `remove_path` fault injection is active.
    #[must_use]
    const fn fail_remove_perm(self) -> bool {
        (self.0 & 0x02) != 0
    }

    /// Returns `true` when `REWRITE` 2nd-seek fault injection is active.
    #[must_use]
    const fn fail_rewrite_seek(self) -> bool {
        (self.0 & 0x04) != 0
    }
}

/// Mock [`StorageBackend`] with configurable flush/seek/remove failures for error-branch coverage.
#[derive(Debug, Clone, Default)]
struct FaultyBackend {
    /// Underlying in-memory store.
    inner: InMemoryFileSystem,
    /// Injected fault bitmask.
    faults: FaultInjectionMask,
}

/// Mock [`RandomAccessStream`] wrapping an inner stream with optional fault injection.
#[derive(Debug)]
struct FaultyStream {
    /// Inner stream.
    inner: Box<dyn RandomAccessStream>,
    /// Whether `flush_bytes` fails.
    fail_flush: bool,
    /// Remaining allowed seeks (`None` = unlimited).
    seeks_left: Option<u32>,
}

impl RandomAccessStream for FaultyStream {
    /// Reads bytes from the underlying stream.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination byte buffer.
    fn read_bytes(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.inner.read_bytes(buf)
    }

    /// Writes bytes to the underlying stream.
    ///
    /// # Arguments
    ///
    /// * `buf` - Source byte slice.
    fn write_bytes(&mut self, buf: &[u8]) -> Result<()> {
        self.inner.write_bytes(buf)
    }

    /// Flushes stream bytes, failing when `fail_flush` is set.
    fn flush_bytes(&mut self) -> Result<()> {
        if self.fail_flush {
            return Err(CoblangError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected flush fault",
            )));
        }
        self.inner.flush_bytes()
    }

    /// Seeks within the stream, failing when `seeks_left` reaches `0`.
    ///
    /// # Arguments
    ///
    /// * `pos` - Target [`SeekFrom`].
    fn seek_pos(&mut self, pos: SeekFrom) -> Result<u64> {
        if let Some(rem) = &mut self.seeks_left {
            if *rem == 0 {
                return Err(CoblangError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected seek fault",
                )));
            }
            *rem -= 1;
        }
        self.inner.seek_pos(pos)
    }
}

impl StorageBackend for FaultyBackend {
    /// Checks path existence.
    ///
    /// # Arguments
    ///
    /// * `path` - Target path.
    fn path_exists(&self, path: &Path) -> FilePresence {
        self.inner.path_exists(path)
    }

    /// Opens a [`FaultyStream`].
    ///
    /// # Arguments
    ///
    /// * `path` - Target path.
    /// * `request` - Open mode request.
    fn open_stream(
        &mut self,
        path: &Path,
        request: StorageOpenRequest,
    ) -> Result<Box<dyn RandomAccessStream>> {
        let s = self.inner.open_stream(path, request)?;
        Ok(Box::new(FaultyStream {
            inner: s,
            fail_flush: self.faults.fail_flush(),
            seeks_left: self.faults.fail_rewrite_seek().then_some(1),
        }))
    }

    /// Removes `path`, injecting `PermissionDenied` when `fail_remove_perm` is enabled.
    ///
    /// # Arguments
    ///
    /// * `path` - Target path.
    fn remove_path(&mut self, path: &Path) -> Result<()> {
        if self.faults.fail_remove_perm() {
            return Err(CoblangError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected remove fault",
            )));
        }
        self.inner.remove_path(path)
    }
}

/// Tests `IoFileFormatOverride`, `parse_io_file_override`, `$VAR` expansion, `COB_FILE_PATH`,
/// `:CI:`/`:CO:`/`:CE:`, pipes, concatenated paths, and `LineSequentialEnvOptions`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn assign_overrides_env_expansion_devices_pipes_and_concat() -> Result<()> {
    let mut ov = IoFileFormatOverride::default();
    let full = parse_io_file_override_str(
        "keycheck=maybe,with-rollback=no,keycheck,no-keycheck,trace=yes,format=other,type=other,,unknown=1,format=mf, type=sa, keycheck=off, trace, with-rollback",
    );
    ov.merge_from(full);
    assert_eq!(ov.is_mf_format, Some(true));
    assert_eq!(ov.is_advancing_type, Some(true));
    assert_eq!(ov.keycheck, Some(false));
    assert_eq!(ov.trace_io, Some(true));
    assert_eq!(ov.with_rollback, Some(true));

    let neg =
        parse_io_file_override_str("format=gc;type=sq;keycheck=on;no-trace;no-rollback;bareflag");
    let mut ov2 = ov;
    ov2.merge_from(IoFileFormatOverride::default());
    ov2.merge_from(neg);
    assert_eq!(ov2.is_mf_format, Some(false));
    assert_eq!(ov2.is_advancing_type, Some(false));
    assert_eq!(ov2.keycheck, Some(true));
    assert_eq!(ov2.trace_io, Some(false));
    assert_eq!(ov2.with_rollback, Some(false));

    assert_eq!(
        ov.resolve_advancing_mode(false, AdvancingDeclaration::Unspecified),
        SequentialAdvancingMode::CarriageControlBytes
    );
    assert_eq!(
        ov2.resolve_advancing_mode(true, AdvancingDeclaration::DeclaredLineAdvancing),
        SequentialAdvancingMode::IgnoreAdvancing
    );
    let def_ov = IoFileFormatOverride::default();
    assert_eq!(
        def_ov.resolve_advancing_mode(true, AdvancingDeclaration::Unspecified),
        SequentialAdvancingMode::CarriageControlBytes
    );
    assert_eq!(
        def_ov.resolve_advancing_mode(false, AdvancingDeclaration::DeclaredLineAdvancing),
        SequentialAdvancingMode::ZeroFilledAdvancingRecords
    );
    assert_eq!(
        def_ov.resolve_advancing_mode(false, AdvancingDeclaration::Unspecified),
        SequentialAdvancingMode::IgnoreAdvancing
    );
    let mf_sq = parse_io_file_override_str("format=mf,type=sq");
    assert_eq!(
        mf_sq.resolve_advancing_mode(false, AdvancingDeclaration::Unspecified),
        SequentialAdvancingMode::ZeroFilledAdvancingRecords
    );

    let mut env = MapEnv::new();
    env.insert("IO_MY_FILE", "format=mf");
    env.insert("io_low_file", "trace,no-rollback");
    let merged = parse_io_file_override("MY-FILE", &env);
    assert_eq!(merged.is_mf_format, Some(true));
    let merged_low = parse_io_file_override("LOW-FILE", &env);
    assert_eq!(merged_low.trace_io, Some(true));
    let _ignored = parse_io_file_override("", &env);
    let _ignored = parse_io_file_override("NONE", &env);

    assert!(split_concatenated_paths("a+b", &env).is_none());
    env.insert("COB_SEQ_CONCAT_NAME", "1");
    assert!(split_concatenated_paths("single_only", &env).is_none());
    assert_eq!(
        split_concatenated_paths(" p1 + + p2 ", &env),
        Some(vec![String::from("p1"), String::from("p2")])
    );
    assert!(split_concatenated_paths(" + p1 + ", &env).is_none());
    env.insert("COB_SEQ_CONCAT_SEP", ";");
    assert_eq!(
        split_concatenated_paths("q1;q2", &env),
        Some(vec![String::from("q1"), String::from("q2")])
    );
    core::hint::black_box(Ok(()))
}

/// Tests `resolve_cob_file_path_with_probe` across anchored, absolute, multi-dir, and non-UTF8 paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cob_file_path_probe_and_literal_only_resolution() -> Result<()> {
    let sep = if cfg!(windows) { ';' } else { ':' };

    let mut env_fp = MapEnv::new();
    assert_eq!(
        resolve_cob_file_path_with_probe(Path::new("f.dat"), &env_fp, true, |_| true),
        PathBuf::from("f.dat")
    );
    env_fp.insert("COB_FILE_PATH", &format!(" {sep}dir1{sep}dir2 "));
    assert_eq!(
        resolve_cob_file_path_with_probe(Path::new("./f.dat"), &env_fp, true, |_| true),
        PathBuf::from("./f.dat")
    );
    assert_eq!(
        resolve_cob_file_path_with_probe(Path::new("/abs/f.dat"), &env_fp, true, |_| true),
        PathBuf::from("/abs/f.dat")
    );
    assert_eq!(
        resolve_cob_file_path_with_probe(Path::new(""), &env_fp, true, |_| true),
        PathBuf::from("dir1")
    );
    assert_eq!(
        resolve_cob_file_path_with_probe(Path::new(r"C:\win.dat"), &env_fp, true, |_| true),
        PathBuf::from(r"C:\win.dat")
    );
    assert_eq!(
        resolve_cob_file_path_with_probe(Path::new("f.dat"), &env_fp, true, |p| {
            p == Path::new("dir2/f.dat")
        }),
        PathBuf::from("dir2/f.dat")
    );
    assert_eq!(
        resolve_cob_file_path_with_probe(Path::new("f.dat"), &env_fp, false, |_| true),
        PathBuf::from("dir1/f.dat")
    );
    assert_eq!(
        resolve_cob_file_path_with_probe(Path::new("1digit.dat"), &env_fp, false, |_| true),
        PathBuf::from("dir1/1digit.dat")
    );
    let cfg_lit_only = AssignResolutionConfig {
        prefix_policy: AssignPrefixPolicy::PreserveFull,
        literal_env_policy: LiteralEnvPolicy::LiteralOnly,
    };
    let _ignored = resolve_assign_target(
        "F",
        &AssignSource::Literal(String::from("/abs/x")),
        cfg_lit_only,
        &env_fp,
    )?;
    let _ignored = resolve_assign_target(
        "F",
        &AssignSource::Literal(String::from("./rel/x")),
        cfg_lit_only,
        &env_fp,
    )?;
    let mut env_blank_fp = MapEnv::new();
    env_blank_fp.insert("COB_FILE_PATH", &format!(" {sep} "));
    assert_eq!(
        resolve_cob_file_path_with_probe(Path::new("f.dat"), &env_blank_fp, true, |_| true),
        PathBuf::from("f.dat")
    );
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        let non_utf8 = Path::new(OsStr::from_bytes(&[0xFF]));
        assert_eq!(
            resolve_cob_file_path_with_probe(non_utf8, &env_fp, true, |_| true),
            non_utf8.to_path_buf()
        );
    }
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt as _;
        let non_utf8_os = OsString::from_wide(&[0xD800]);
        let non_utf8 = Path::new(&non_utf8_os);
        assert_eq!(
            resolve_cob_file_path_with_probe(non_utf8, &env_fp, true, |_| true),
            non_utf8.to_path_buf()
        );
    }
    Ok(())
}

/// Tests `$VAR` / `${VAR}`, first-segment DD mapping, colon devices, pipes, and `LineSequentialEnvOptions`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn assign_dollar_expansion_devices_pipes_and_ls_env_options() -> Result<()> {
    let mut env_m = MapEnv::new();
    env_m.insert("DIRVAR", "mapped_dir");
    env_m.insert("EMPTYV", "");
    env_m.insert("SUBSEG", "real_sub");
    let cfg = AssignResolutionConfig {
        prefix_policy: AssignPrefixPolicy::StripMainframePrefix,
        literal_env_policy: LiteralEnvPolicy::CheckEnvWhenBareName,
    };

    for (lit, exp) in [
        ("$DIRVAR/a.txt", "mapped_dir/a.txt"),
        ("${DIRVAR}/a.txt", "mapped_dir/a.txt"),
        ("${MISSING}/a.txt", "a.txt"),
        ("x/${MISSING}/a.txt", "x//a.txt"),
        ("$MISSING/a.txt", "a.txt"),
        ("x/$MISSING/a.txt", "x//a.txt"),
        ("${}/a.txt", "a.txt"),
        ("abc$def_1/z$", "abc/z$"),
        ("./${unclosed", "./${unclosed"),
        ("SUBSEG/child.dat", "real_sub/child.dat"),
        ("SUBSEG/", "real_sub"),
        ("${EMPTYV}/abs_after_empty", "abs_after_empty"),
        ("./anchored/$DIRVAR", "./anchored/mapped_dir"),
    ] {
        let r = resolve_assign_target("F", &AssignSource::Literal(String::from(lit)), cfg, &env_m)?;
        assert_eq!(
            r.target,
            ResolvedAssignTarget::FilesystemPath(PathBuf::from(exp))
        );
    }
    let _ignored = resolve_assign_target(
        "F",
        &AssignSource::Literal(String::from("$MISSING")),
        cfg,
        &env_m,
    );
    let _ignored = resolve_assign_target(
        "F",
        &AssignSource::ExternalName(String::from("$MISSING")),
        cfg,
        &env_m,
    );
    assert!(
        resolve_assign_target("F", &AssignSource::ExternalName(String::new()), cfg, &env_m)
            .is_err()
    );
    assert!(
        resolve_assign_target(
            "F",
            &AssignSource::DynamicVariable(b"$MISSING".to_vec()),
            cfg,
            &env_m
        )
        .is_err()
    );
    assert!(
        resolve_assign_target(
            "F",
            &AssignSource::DynamicVariable(vec![0, b'a']),
            cfg,
            &env_m
        )
        .is_err()
    );
    assert_standard_devices_pipes_and_ls_env(cfg, &env_m)
}

/// Verifies `:CI:`/`:CO:`/`:CE:` devices, pipe prefixes, and `LineSequentialEnvOptions::from_env`.
///
/// # Arguments
///
/// * `cfg` - Test `AssignResolutionConfig` cfg argument.
/// * `env_m` - Test `&MapEnv` env m argument.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_standard_devices_pipes_and_ls_env(
    cfg: AssignResolutionConfig,
    env_m: &MapEnv,
) -> Result<()> {
    for (tok, expected_dev) in [
        (":CI:", StandardDevice::KeyboardStdin),
        (":CO:", StandardDevice::DisplayStdout),
        (":CE:", StandardDevice::SyserrStderr),
    ] {
        assert_eq!(
            resolve_assign_target("F", &AssignSource::Literal(String::from(tok)), cfg, env_m)?
                .target,
            ResolvedAssignTarget::StandardDevice(expected_dev)
        );
        assert_eq!(
            resolve_assign_target(
                "F",
                &AssignSource::ExternalName(String::from(tok)),
                cfg,
                env_m
            )?
            .origin,
            AssignResolutionOrigin::StandardDevice
        );
        assert_eq!(
            resolve_assign_target(
                "F",
                &AssignSource::DynamicVariable(tok.as_bytes().to_vec()),
                cfg,
                env_m
            )?
            .origin,
            AssignResolutionOrigin::StandardDevice
        );
    }
    for (ptok, dir) in [
        ("<cat in.txt", PipeDirection::ReadFromCommand),
        (">cat > out.txt", PipeDirection::WriteToCommand),
        ("|sort", PipeDirection::BidirectionalCommand),
    ] {
        let rl =
            resolve_assign_target("F", &AssignSource::Literal(String::from(ptok)), cfg, env_m)?;
        assert_eq!(rl.origin, AssignResolutionOrigin::PipeCommand);
        let re = resolve_assign_target(
            "F",
            &AssignSource::ExternalName(String::from(ptok)),
            cfg,
            env_m,
        )?;
        assert_eq!(re.origin, AssignResolutionOrigin::PipeCommand);
        let rd = resolve_assign_target(
            "F",
            &AssignSource::DynamicVariable(ptok.as_bytes().to_vec()),
            cfg,
            env_m,
        )?;
        assert!(
            matches!(rd.target, ResolvedAssignTarget::Pipe { direction, .. } if direction == dir)
        );
    }
    let empty_pipe = resolve_assign_target(
        "F",
        &AssignSource::Literal(String::from(">   ")),
        cfg,
        env_m,
    )?;
    assert!(matches!(
        empty_pipe.target,
        ResolvedAssignTarget::FilesystemPath(_)
    ));

    let mut ls_env = MapEnv::new();
    assert!(!env_flag_disabled(&ls_env, "COB_LS_SPLIT"));
    ls_env.insert("COB_LS_SPLIT", "1");
    assert!(!env_flag_disabled(&ls_env, "COB_LS_SPLIT"));
    ls_env.insert("COB_LS_SPLIT", "false");
    ls_env.insert("COB_LS_FIXED", "true");
    ls_env.insert("COB_LS_NULLS", "yes");
    ls_env.insert("COB_LS_INSTAB", "yes");
    ls_env.insert("COB_LS_VALIDATE", "on");
    let opts = LineSequentialEnvOptions::from_env(&ls_env);
    assert_eq!(
        opts.trailing_spaces,
        TrailingSpacePolicy::PreserveFixedSpaces
    );
    assert_eq!(opts.null_escapes, NullEscapePolicy::NullPrefixControlBytes);
    assert_eq!(opts.split_policy, LineSplitPolicy::TruncateWithStatus04);
    assert_eq!(opts.tab_policy, TabHandlingPolicy::InsertAndExpandTabs);
    assert_eq!(
        opts.control_validation,
        ControlCharValidationPolicy::ValidateControlBytes09And71
    );
    assert!(env_flag_enabled(&ls_env, "COB_LS_INSTAB"));
    Ok(())
}

/// Tests status helpers and `CarriageControlTracker` across all `AdvancingSpec` transitions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn carriage_control_tracker_and_status_helpers() -> Result<()> {
    let not_dir_err = io::Error::from(io::ErrorKind::NotADirectory);
    assert_eq!(
        classify_io_error(&not_dir_err, IoErrorContext::Open),
        FileStatusKind::PermanentError30
    );
    assert_eq!(
        make_status_code([0, 0]),
        FileStatusKind::ImplementationDefined91.code()
    );
    let mut sm = ConnectorStateMachine::new(
        FileOrganization::LineSequential,
        AccessMode::Sequential,
        ReelMediumKind::NonReelDisk,
    );
    assert_eq!(sm.record_ascii_status(*b"06").as_bytes(), b"06");
    assert_eq!(
        DeleteFileMissingPolicy::Status05.missing_status_bytes(),
        *b"05"
    );
    assert_eq!(
        DeleteFileMissingPolicy::MfExtended9_013.missing_status_bytes(),
        [b'9', 13]
    );

    let mut cct = CarriageControlTracker::new();
    // `Lines { After }` from `(false, false)`, `(true, false)`, and `(false, true)`.
    let _ignored = cct.frame_record(b"A0", AdvancingSpec::NoneRaw);
    let _ignored = cct.frame_record(
        b"A1",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 1,
        },
    );
    let _ignored = cct.frame_record(
        b"A2",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 1,
        },
    );
    let _ignored = cct.frame_record(b"A3", AdvancingSpec::DefaultSingleLine);
    let _ignored = cct.frame_record(
        b"A4",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 1,
        },
    );
    // `Page { After }` from `(false, false)`, `(true, false)`, and `(false, true)`.
    let _ignored = cct.frame_record(b"P0", AdvancingSpec::NoneRaw);
    let _ignored = cct.frame_record(
        b"P1",
        AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
    );
    let _ignored = cct.frame_record(
        b"P2",
        AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
    );
    let _ignored = cct.frame_record(b"P3", AdvancingSpec::DefaultSingleLine);
    let _ignored = cct.frame_record(
        b"P4",
        AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
    );
    let _ignored = cct.frame_record(
        b"B1",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count: 0,
        },
    );
    let _ignored = cct.frame_record(
        b"B2",
        AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count: 1,
        },
    );
    let _ignored = cct.frame_record(
        b"B3",
        AdvancingSpec::Page {
            phase: AdvancingPhase::Before,
        },
    );
    core::hint::black_box(Ok(()))
}

/// Tests `SequentialFileEngine` advancing modes, `sync_flush`, and `delete_file_with_policy`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn sequential_engine_advancing_modes_flush_and_delete() -> Result<()> {
    let fb = FaultyBackend::default();
    let locks = FileLockRegistry::new();
    let p_seq = Path::new("/seq.dat");
    let layout_fix = RecordLayout::fixed_spaces(4)?;
    let mut seq_cfg = SequentialFileConfig::new("SEQ", FileConnectorId::new(100), layout_fix);
    seq_cfg.optionality = FileOptionality::Optional;
    seq_cfg.advancing_mode = SequentialAdvancingMode::IgnoreAdvancing;

    let mut seq = SequentialFileEngine::with_backend(seq_cfg.clone(), Box::new(fb), locks.clone());
    assert_eq!(seq.sync_flush(), FileStatusKind::Success00.code());
    let _ignored = seq.open(Path::new("/seq_absent.dat"), OpenMode::Input);
    assert_eq!(seq.sync_flush(), FileStatusKind::Success00.code());
    let _ignored = seq.close(CloseDisposition::Normal);
    assert_eq!(
        seq.open(p_seq, OpenMode::Output),
        FileStatusKind::Success00.code()
    );
    let _ignored = seq.write_record(b"ABCD", AdvancingSpec::DefaultSingleLine);
    seq.config_mut().advancing_mode = SequentialAdvancingMode::ZeroFilledAdvancingRecords;
    for sp in [
        AdvancingSpec::NoneRaw,
        AdvancingSpec::DefaultSingleLine,
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 0,
        },
        AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count: 1,
        },
        AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
    ] {
        let _ignored = seq.write_record(b"ABCD", sp);
    }
    seq.config_mut().record_layout =
        RecordLayout::varying(2, 4, VaryingHeaderFormat::FourByteBigEndian)?;
    let _ignored = seq.write_record(b"AB", AdvancingSpec::DefaultSingleLine);
    seq.config_mut().advancing_mode = SequentialAdvancingMode::CarriageControlBytes;
    for sp in [
        AdvancingSpec::NoneRaw,
        AdvancingSpec::DefaultSingleLine,
        AdvancingSpec::NoneRaw,
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 1,
        },
        AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: 1,
        },
        AdvancingSpec::DefaultSingleLine,
        AdvancingSpec::DefaultSingleLine,
        AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count: 1,
        },
        AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
        AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
        AdvancingSpec::Page {
            phase: AdvancingPhase::Before,
        },
    ] {
        let _ignored = seq.write_record(b"AB", sp);
    }
    assert_eq!(seq.sync_flush(), FileStatusKind::Success00.code());
    assert_eq!(
        seq.delete_file_with_policy(p_seq, DeleteFileMissingPolicy::Status05),
        *b"41"
    );
    let _ignored = seq.close(CloseDisposition::Normal);
    assert_eq!(
        seq.delete_file_with_policy(p_seq, DeleteFileMissingPolicy::Status05),
        *b"00"
    );
    assert_eq!(
        seq.delete_file_with_policy(p_seq, DeleteFileMissingPolicy::Status05),
        *b"05"
    );

    let fb_err = FaultyBackend {
        inner: InMemoryFileSystem::new(),
        faults: FaultInjectionMask::FLUSH_AND_REMOVE,
    };
    let mut seq_e = SequentialFileEngine::with_backend(seq_cfg, Box::new(fb_err), locks);
    let _ignored = seq_e.open(p_seq, OpenMode::Output);
    assert_eq!(seq_e.sync_flush(), FileStatusKind::PermanentError30.code());
    let _ignored = seq_e.close(CloseDisposition::Normal);
    assert_eq!(
        seq_e.delete_file_with_policy(p_seq, DeleteFileMissingPolicy::Status05),
        *b"37"
    );
    Ok(())
}

/// Tests `RelativeFileEngine` `sync_flush`, `delete_file`, and `delete_file_with_policy`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn relative_engine_flush_and_delete_policies() -> Result<()> {
    let fb = FaultyBackend::default();
    let fb_err = FaultyBackend {
        inner: InMemoryFileSystem::new(),
        faults: FaultInjectionMask::FLUSH_AND_REMOVE,
    };
    let locks = FileLockRegistry::new();
    let layout_fix = RecordLayout::fixed_spaces(4)?;
    let p_rel = Path::new("/rel.dat");
    let mut rel_cfg = RelativeFileConfig::new(
        "REL",
        FileConnectorId::new(101),
        AccessMode::Dynamic,
        layout_fix,
    );
    rel_cfg.optionality = FileOptionality::Optional;
    let mut rel_ok = RelativeFileEngine::with_backend(rel_cfg.clone(), Box::new(fb), locks.clone());
    assert_eq!(rel_ok.sync_flush(), FileStatusKind::Success00.code());
    let _ignored = rel_ok.open(Path::new("/rel_absent.dat"), OpenMode::Input);
    assert_eq!(rel_ok.sync_flush(), FileStatusKind::Success00.code());
    let _ignored = rel_ok.close(CloseDisposition::Normal);

    let _ignored = rel_ok.open(p_rel, OpenMode::Output);
    assert_eq!(rel_ok.sync_flush(), FileStatusKind::Success00.code());
    assert_eq!(
        rel_ok.delete_file(p_rel),
        FileStatusKind::AlreadyOpen41.code()
    );
    assert_eq!(
        rel_ok.delete_file_with_policy(p_rel, DeleteFileMissingPolicy::Status05),
        *b"41"
    );
    let _ignored = rel_ok.close(CloseDisposition::Normal);
    assert_eq!(rel_ok.delete_file(p_rel), FileStatusKind::Success00.code());
    assert_eq!(
        rel_ok.delete_file(p_rel),
        FileStatusKind::FileNotFound35.code()
    );
    let _ignored = rel_ok.open(p_rel, OpenMode::Output);
    let _ignored = rel_ok.close(CloseDisposition::Normal);
    assert_eq!(
        rel_ok.delete_file_with_policy(p_rel, DeleteFileMissingPolicy::Status05),
        *b"00"
    );
    assert_eq!(
        rel_ok.delete_file_with_policy(p_rel, DeleteFileMissingPolicy::MfExtended9_013),
        [b'9', 13]
    );

    let mut rel_err = RelativeFileEngine::with_backend(rel_cfg, Box::new(fb_err), locks);
    let _ignored = rel_err.open(p_rel, OpenMode::Output);
    assert_eq!(
        rel_err.sync_flush(),
        FileStatusKind::PermanentError30.code()
    );
    let _ignored = rel_err.close(CloseDisposition::Normal);
    assert_eq!(
        rel_err.delete_file_with_policy(p_rel, DeleteFileMissingPolicy::Status05),
        *b"37"
    );
    Ok(())
}

/// Tests `LineSequentialFileEngine` `I-O` `REWRITE`, tab insertion, control validation, and splits.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn line_sequential_io_rewrite_tabs_and_control_validation() -> Result<()> {
    let mut fb = FaultyBackend::default();
    let locks = FileLockRegistry::new();
    let p_ls = Path::new("/ls.txt");
    let mut ls_cfg = LineSequentialConfig::new(
        "LS",
        FileConnectorId::new(102),
        RecordLayout::fixed_spaces(10)?,
    );
    ls_cfg.optionality = FileOptionality::Optional;
    ls_cfg.split_policy = LineSplitPolicy::SplitWithStatus06;
    ls_cfg.tab_policy = TabHandlingPolicy::InsertAndExpandTabs;
    ls_cfg.control_validation = ControlCharValidationPolicy::ValidateControlBytes09And71;
    ls_cfg.mf_line_advancing = true;

    let mut ls = LineSequentialFileEngine::with_backend(ls_cfg, Box::new(fb.clone()), locks);
    assert_eq!(ls.sync_flush(), FileStatusKind::Success00.code());
    assert_eq!(
        ls.rewrite_record(b"x"),
        FileStatusKind::RewriteDeleteWrongOpenMode49.code()
    );
    ls.config_mut().io_policy = LineSequentialIoPolicy::AllowInPlaceRewrite;
    assert_eq!(
        ls.rewrite_record(b"x"),
        FileStatusKind::RewriteDeleteWrongOpenMode49.code()
    );

    assert_eq!(
        ls.open(p_ls, OpenMode::Io),
        FileStatusKind::SuccessOptionalFile05.code()
    );
    let _ignored = ls.close(CloseDisposition::Normal);

    let p_ls_out = Path::new("/ls_out.txt");
    assert_eq!(
        ls.open(p_ls_out, OpenMode::Output),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        ls.write_record(
            &[b'a', 0x01, b'b', b' ', b' ', b' ', b' ', b' ', b' ', b' '],
            AdvancingSpec::DefaultSingleLine,
        )
        .as_bytes(),
        b"71"
    );
    ls.set_runtime_policies(
        TrailingSpacePolicy::PreserveFixedSpaces,
        NullEscapePolicy::RawBytes,
        LineSplitPolicy::SplitWithStatus06,
        TabHandlingPolicy::InsertAndExpandTabs,
    );
    ls.set_control_validation(ControlCharValidationPolicy::ValidateControlBytes09And71);
    assert_eq!(
        ls.write_record(
            &[b'a', 0x02, b'b', b' ', b' ', b' ', b' ', b' ', b' ', b' '],
            AdvancingSpec::DefaultSingleLine,
        )
        .as_bytes(),
        b"71"
    );
    assert_eq!(
        ls.write_record(b"AB      C ", AdvancingSpec::DefaultSingleLine),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        ls.write_record(
            &[b'A', b'B', b'C', b'D', b'E', b'F', b'G', b' ', 0x09, b'Z'],
            AdvancingSpec::DefaultSingleLine,
        ),
        FileStatusKind::Success00.code()
    );
    assert_eq!(ls.sync_flush(), FileStatusKind::Success00.code());
    assert_eq!(
        ls.delete_file_with_policy(p_ls_out, DeleteFileMissingPolicy::Status05),
        *b"41"
    );
    let _ignored = ls.close(CloseDisposition::Normal);
    assert_ls_io_rewrite_and_split(&mut fb, &mut ls, p_ls)
}

/// Verifies `LineSequentialFileEngine` `I-O` `REWRITE` status codes (`43`, `06`, `44`, `09`, `00`).
///
/// # Arguments
///
/// * `fb` - Test `&mut FaultyBackend` fb argument.
/// * `ls` - Test `&mut LineSequentialFileEngine` ls argument.
/// * `p_ls` - Test `&Path` p ls argument.
///
/// # Errors
///
/// Returns `CoblangError` if `open_stream`, `write_bytes` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_ls_io_rewrite_and_split(
    fb: &mut FaultyBackend,
    ls: &mut LineSequentialFileEngine,
    p_ls: &Path,
) -> Result<()> {
    {
        let mut s = fb.open_stream(p_ls, StorageOpenRequest::CreateTruncateWrite)?;
        s.write_bytes(&[
            b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'X', b'Y', 0x0A, b'a',
            0x01, b'b', 0x0A, b'S', b'H', b'O', b'R', b'T', b'L', b'I', b'N', b'E', b'!', 0x0A,
        ])?;
    }
    ls.config_mut().mf_line_advancing = false;
    ls.config_mut().trailing_spaces = TrailingSpacePolicy::StripTrailingSpaces;
    assert_eq!(
        ls.open(p_ls, OpenMode::Io),
        FileStatusKind::Success00.code()
    );
    assert_eq!(
        ls.rewrite_record(b"NEW"),
        FileStatusKind::NoPriorRead43.code()
    );
    assert_eq!(ls.read_next().status.as_bytes(), b"06");
    assert_eq!(ls.rewrite_record(b"NEW").as_bytes(), b"44");
    assert_eq!(ls.read_next().status, FileStatusKind::Success00.code());
    assert_eq!(ls.read_next().status.as_bytes(), b"09");
    assert_eq!(ls.read_next().status, FileStatusKind::Success00.code());
    assert_eq!(
        ls.rewrite_record(b"REPLACED  "),
        FileStatusKind::Success00.code()
    );
    let _ignored = ls.close(CloseDisposition::Normal);
    Ok(())
}

/// Tests `LineSequentialFileEngine` varying splits, literal-tab scrubbing, and stream fault injection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn line_sequential_varying_splits_and_fault_injection() -> Result<()> {
    let mut fb = FaultyBackend::default();
    let fb_err = FaultyBackend {
        inner: InMemoryFileSystem::new(),
        faults: FaultInjectionMask::FLUSH_AND_REMOVE,
    };
    let locks = FileLockRegistry::new();
    let p_ls = Path::new("/ls2.txt");
    let mut ls_cfg = LineSequentialConfig::new(
        "LS",
        FileConnectorId::new(102),
        RecordLayout::fixed_spaces(10)?,
    );
    ls_cfg.optionality = FileOptionality::Optional;
    ls_cfg.split_policy = LineSplitPolicy::SplitWithStatus06;
    ls_cfg.tab_policy = TabHandlingPolicy::InsertAndExpandTabs;
    ls_cfg.control_validation = ControlCharValidationPolicy::ValidateControlBytes09And71;
    let mut ls =
        LineSequentialFileEngine::with_backend(ls_cfg.clone(), Box::new(fb.clone()), locks.clone());
    ls.config_mut().io_policy = LineSequentialIoPolicy::AllowInPlaceRewrite;

    {
        let mut s = fb.open_stream(p_ls, StorageOpenRequest::CreateTruncateWrite)?;
        s.write_bytes(&[
            b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'A', b'B', 0x0A, b'a',
            0x01, 0x0A, b'H', 0x09, b'I', 0x0A,
        ])?;
    }
    ls.config_mut().record_layout =
        RecordLayout::varying(1, 10, VaryingHeaderFormat::FourByteBigEndian)?;
    assert_eq!(
        ls.open(p_ls, OpenMode::Io),
        FileStatusKind::Success00.code()
    );
    assert_eq!(ls.read_next().status.as_bytes(), b"06");
    let _ignored = ls.read_next();
    assert_eq!(ls.read_next().status.as_bytes(), b"09");
    let tab_expanded = ls.read_next();
    assert_eq!(tab_expanded.status, FileStatusKind::Success00.code());
    assert_eq!(
        tab_expanded.record.as_deref(),
        Some(b"H       I".as_slice())
    );
    assert_eq!(ls.rewrite_record(b"TOOLONG").as_bytes(), b"44");
    let _ignored = ls.close(CloseDisposition::Normal);

    ls.config_mut().split_policy = LineSplitPolicy::SplitWithStatus00;
    ls.config_mut().tab_policy = TabHandlingPolicy::PreserveLiteralBytes;
    {
        let mut s = fb.open_stream(p_ls, StorageOpenRequest::CreateTruncateWrite)?;
        s.write_bytes(&[
            b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'A', b'B', 0x0A, 0x09,
            0x01, 0x0A,
        ])?;
    }
    assert_eq!(
        ls.open(p_ls, OpenMode::Input),
        FileStatusKind::Success00.code()
    );
    assert_eq!(ls.read_next().status, FileStatusKind::Success00.code());
    let _ignored = ls.read_next();
    assert_eq!(ls.read_next().status.as_bytes(), b"09");
    let _ignored = ls.close(CloseDisposition::Normal);
    assert_eq!(
        ls.delete_file_with_policy(p_ls, DeleteFileMissingPolicy::Status05),
        *b"00"
    );
    assert_eq!(
        ls.delete_file_with_policy(p_ls, DeleteFileMissingPolicy::Status05),
        *b"05"
    );
    assert_ls_flush_delete_and_seek_faults(ls_cfg, fb_err, &mut ls, p_ls, locks)
}

/// Verifies `LineSequentialFileEngine` flush, delete-permission, and rewrite-seek fault paths.
///
/// # Arguments
///
/// * `ls_cfg` - Test `LineSequentialConfig` ls cfg argument.
/// * `fb_err` - Test `FaultyBackend` fb err argument.
/// * `ls` - Test `&mut LineSequentialFileEngine` ls argument.
/// * `p_ls` - Test `&Path` p ls argument.
/// * `locks` - Test `FileLockRegistry` locks argument.
///
/// # Errors
///
/// Returns `CoblangError` if `open_stream`, `write_bytes` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_ls_flush_delete_and_seek_faults(
    ls_cfg: LineSequentialConfig,
    fb_err: FaultyBackend,
    ls: &mut LineSequentialFileEngine,
    p_ls: &Path,
    locks: FileLockRegistry,
) -> Result<()> {
    let mut ls_err =
        LineSequentialFileEngine::with_backend(ls_cfg.clone(), Box::new(fb_err), locks.clone());
    ls_err.config_mut().io_policy = LineSequentialIoPolicy::AllowInPlaceRewrite;
    let _ignored = ls_err.open(p_ls, OpenMode::Output);
    assert_eq!(ls_err.sync_flush(), FileStatusKind::PermanentError30.code());
    let _ignored = ls_err.close(CloseDisposition::Normal);
    assert_eq!(
        ls_err.delete_file_with_policy(p_ls, DeleteFileMissingPolicy::Status05),
        *b"37"
    );

    let _ignored = ls.open(Path::new("/missing_opt.txt"), OpenMode::Input);
    assert_eq!(ls.sync_flush(), FileStatusKind::Success00.code());
    assert_eq!(
        ls.rewrite_record(b"x"),
        FileStatusKind::RewriteDeleteWrongOpenMode49.code()
    );
    let _ignored = ls.close(CloseDisposition::Normal);

    let mut fb_seek = FaultyBackend {
        inner: InMemoryFileSystem::new(),
        faults: FaultInjectionMask::REWRITE_SEEK,
    };
    {
        let mut s = fb_seek
            .inner
            .open_stream(p_ls, StorageOpenRequest::CreateTruncateWrite)?;
        s.write_bytes(&[b'A', b'B', b'C', b'D', 0x0A])?;
    }
    let mut ls_sk = LineSequentialFileEngine::with_backend(ls_cfg, Box::new(fb_seek), locks);
    ls_sk.config_mut().io_policy = LineSequentialIoPolicy::AllowInPlaceRewrite;
    ls_sk.config_mut().control_validation = ControlCharValidationPolicy::AllowAllBytes;
    assert_eq!(
        ls_sk.open(p_ls, OpenMode::Io),
        FileStatusKind::Success00.code()
    );
    let _ignored = ls_sk.read_next();
    assert_eq!(
        ls_sk.rewrite_record(b"XY"),
        FileStatusKind::PermanentError30.code()
    );
    Ok(())
}

/// Verifies Windows `COB_FILE_PATH` drive-letter splitting, `NUL` device paths, NTFS flags, share modes,
/// and `LINE SEQUENTIAL` `64 KiB` slab CRLF boundary splitting (`\r` at byte `65535`, `\n` at byte `65536`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn windows_file_paths_ntfs_flags_and_64kib_crlf_slab_boundary() -> Result<()> {
    use coblang_common::IoSlabCapacity;
    use coblang_fileio::{
        LockSharingMode, RecordByteLen, is_null_device_path, ntfs_cache_flags_for_request,
        split_cob_file_path_entries, win32_share_mode_for_sharing,
    };

    assert_eq!(
        split_cob_file_path_entries(r"C:\data;D:/arch:E:\more${PATHSEP}rel:1:/x:ab:C:$PATHSEP"),
        vec![
            String::from(r"C:\data"),
            String::from("D:/arch"),
            String::from(r"E:\more"),
            String::from("rel"),
            String::from("1"),
            String::from("/x"),
            String::from("ab"),
            String::from("C"),
        ]
    );
    assert_eq!(split_cob_file_path_entries("  ; :  "), Vec::<String>::new());

    assert!(is_null_device_path("/dev/null"));
    assert!(is_null_device_path("NUL"));
    assert!(is_null_device_path("nul"));
    assert!(is_null_device_path(r"\\.\NUL"));
    assert!(!is_null_device_path("normal.dat"));

    let mut env_nul = MapEnv::new();
    env_nul.insert("COB_FILE_PATH", r"C:\data;D:\backup");
    let nul_res = resolve_assign_target(
        "FNUL",
        &AssignSource::Literal(String::from("NUL")),
        AssignResolutionConfig::default(),
        &env_nul,
    )?;
    assert_eq!(
        nul_res.target,
        ResolvedAssignTarget::FilesystemPath(PathBuf::from("NUL"))
    );

    assert_eq!(
        ntfs_cache_flags_for_request(StorageOpenRequest::ReadOnly),
        0x0800_0000
    );
    assert_eq!(
        ntfs_cache_flags_for_request(StorageOpenRequest::ReadWriteExisting),
        0x1000_0000
    );
    assert_eq!(win32_share_mode_for_sharing(LockSharingMode::NoOther), 0);
    assert_eq!(
        win32_share_mode_for_sharing(LockSharingMode::ReadOnly),
        0x05
    );
    assert_eq!(
        win32_share_mode_for_sharing(LockSharingMode::AllOther),
        0x07
    );

    let max_rec = RecordByteLen::try_new(70_000)?;
    let min_rec = RecordByteLen::try_new(1)?;
    let cfg = LineSequentialConfig::new(
        "EDGE",
        FileConnectorId::new(901),
        RecordLayout::Varying {
            min_len: min_rec,
            max_len: max_rec,
            header_format: VaryingHeaderFormat::FourByteBigEndian,
        },
    )
    .with_slab_capacity(IoSlabCapacity::DEFAULT_64_KIB);

    let mut mem = InMemoryFileSystem::new();
    let p_edge = Path::new("/crlf_64kib_edge.txt");
    {
        let mut raw = vec![b'A'; 65_535];
        raw.extend_from_slice(b"\r\nSECOND\r\n");
        let mut s = mem.open_stream(p_edge, StorageOpenRequest::CreateTruncateWrite)?;
        s.write_bytes(&raw)?;
    }

    let mut eng =
        LineSequentialFileEngine::with_backend(cfg, Box::new(mem), FileLockRegistry::new());
    assert_eq!(eng.current_stream_offset(), 0);
    eng.seek_stream_offset(0);
    assert_eq!(
        eng.open(p_edge, OpenMode::Input),
        FileStatusKind::Success00.code()
    );
    let r1 = eng.read_next();
    assert_eq!(r1.status, FileStatusKind::Success00.code());
    assert_eq!(r1.actual_len, Some(65_535));
    let r2 = eng.read_next();
    assert_eq!(r2.status, FileStatusKind::Success00.code());
    assert_eq!(r2.record.as_deref(), Some(b"SECOND".as_slice()));
    let r3 = eng.read_next();
    assert_eq!(r3.status, FileStatusKind::AtEnd10.code());
    assert!(eng.current_stream_offset() > 0);
    eng.seek_stream_offset(0);
    assert_eq!(eng.current_stream_offset(), 0);
    let _ignored = eng.close(CloseDisposition::Normal);
    Ok(())
}
