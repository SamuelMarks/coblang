//! Validated IDs, spans, bounds, codepages, sanitizers, and host clock tests.

use std::error::Error as StdError;

use coblang_common::{
    ByteLength, ByteOffset, CleanPagePoolCapacity, CoblangError, CobolExitCode, CodepageId,
    ColumnNumber, DataItemId, DecimalOutlineDigitThreshold, Dialect, DigitCount, ExpansionId,
    FileConnectorId, FileId, FileLockBatchHint, FileStatusCode, FileStatusKind, LevelNumber,
    LineNumber, OptimizationLevel, PointerByteWidth, ProcedureId, ProgramUnitId,
    RecordLockSlotOffset, ReportId, ResolvedLocation, ResourceLimitKind, Result, SanitizerKind,
    SanitizerSet, ScaleFactor, ScopeId, SourceSpan, StandardEra, SymbolId, TargetArch,
    TargetDataModel, TargetEndianness, WalGeneration,
};

/// Exercises every constructor, accessor, and merge branch in `ids` and `span`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn strong_typed_ids_and_spans_roundtrip() -> Result<()> {
    assert_eq!(FileId::new(4).as_u32(), 4);
    assert!(ExpansionId::ROOT.is_root());
    assert!(!ExpansionId::new(2).is_root());
    assert_eq!(ExpansionId::new(2).as_u32(), 2);
    assert_eq!(SymbolId::new(9).as_u32(), 9);
    assert_eq!(ScopeId::new(3).as_u32(), 3);
    assert_eq!(ProgramUnitId::new(1).as_u32(), 1);
    assert_eq!(DataItemId::new(7).as_u32(), 7);
    assert_eq!(ProcedureId::new(5).as_u32(), 5);
    assert_eq!(FileConnectorId::new(6).as_u32(), 6);
    assert_eq!(ReportId::new(8).as_u32(), 8);

    assert_eq!(ByteOffset::ZERO.as_u32(), 0);
    assert_eq!(ByteLength::ZERO.as_u32(), 0);
    let advanced = ByteOffset::new(10).checked_advance(ByteLength::new(5))?;
    assert_eq!(advanced.as_u32(), 15);
    assert_eq!(advanced.checked_sub(ByteLength::new(5))?.as_u32(), 10);
    assert!(
        ByteOffset::new(u32::MAX)
            .checked_advance(ByteLength::new(1))
            .is_err()
    );
    assert!(ByteOffset::new(3).checked_sub(ByteLength::new(4)).is_err());

    let len_sum = ByteLength::new(7).checked_add(ByteLength::new(8))?;
    assert_eq!(len_sum.as_u32(), 15);
    assert_eq!(len_sum.checked_sub(ByteLength::new(8))?.as_u32(), 7);
    assert!(
        ByteLength::new(u32::MAX)
            .checked_add(ByteLength::new(1))
            .is_err()
    );
    assert!(ByteLength::new(2).checked_sub(ByteLength::new(3)).is_err());

    assert_eq!(LineNumber::ONE.get(), 1);
    assert_eq!(LineNumber::from_zero_based(0).get(), 1);
    assert_eq!(LineNumber::from_zero_based(4).get(), 5);
    assert_eq!(LineNumber::try_from_one_based(42)?.get(), 42);
    assert!(LineNumber::try_from_one_based(0).is_err());

    assert_eq!(ColumnNumber::ONE.get(), 1);
    assert_eq!(ColumnNumber::from_zero_based(0).get(), 1);
    assert_eq!(ColumnNumber::from_zero_based(9).get(), 10);
    assert_eq!(ColumnNumber::try_from_one_based(12)?.get(), 12);
    assert!(ColumnNumber::try_from_one_based(0).is_err());

    let sp_a = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(10),
        ByteLength::new(4),
        ExpansionId::ROOT,
    );
    let sp_b = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(20),
        ByteLength::new(5),
        ExpansionId::ROOT,
    );
    let sp_inner = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(11),
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let sp_other_file = SourceSpan::new(
        FileId::new(1),
        ByteOffset::new(0),
        ByteLength::new(3),
        ExpansionId::ROOT,
    );
    assert_eq!(sp_a.merge(sp_b).start.as_u32(), 10);
    assert_eq!(sp_a.merge(sp_b).len.as_u32(), 15);
    assert_eq!(sp_b.merge(sp_a).start.as_u32(), 10);
    assert_eq!(sp_b.merge(sp_a).len.as_u32(), 15);
    assert_eq!(sp_a.merge(sp_inner).len.as_u32(), 4);
    assert_eq!(sp_a.merge(sp_other_file), sp_a);

    let loc = ResolvedLocation {
        file_path: String::from("prog.cob"),
        line: LineNumber::try_from_one_based(7)?,
        column: ColumnNumber::try_from_one_based(8)?,
    };
    assert_eq!(loc.to_header_prefix(), "prog.cob:7:8");
    Ok(())
}

/// Exercises every constructor, accessor, and validation branch in `bounds`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn strong_typed_bounds_and_file_status_roundtrip() -> Result<()> {
    assert_eq!(LevelNumber::parse(1)?.as_u8(), 1);
    assert_eq!(LevelNumber::parse(49)?.as_u8(), 49);
    assert_eq!(LevelNumber::parse(66)?.as_u8(), 66);
    assert_eq!(LevelNumber::parse(77)?.as_u8(), 77);
    assert_eq!(LevelNumber::parse(78)?.as_u8(), 78);
    assert_eq!(LevelNumber::parse(88)?.as_u8(), 88);
    assert!(LevelNumber::parse(0).is_err());
    assert!(LevelNumber::parse(50).is_err());
    assert!(LevelNumber::parse(99).is_err());

    assert_eq!(DigitCount::ONE.get(), 1);
    let d18 = DigitCount::try_new(18)?.validate_for_dialect(DigitCount::MAX_COBOL85_DIGITS)?;
    assert_eq!(d18.get(), 18);
    let d38 = DigitCount::try_new(38)?.validate_for_dialect(DigitCount::MAX_ISO_DIGITS)?;
    assert_eq!(d38.get(), 38);
    assert!(
        d38.validate_for_dialect(DigitCount::MAX_COBOL85_DIGITS)
            .is_err()
    );
    assert!(DigitCount::try_new(0).is_err());
    assert!(DigitCount::try_new(39).is_err());

    assert_eq!(ScaleFactor::ZERO.get(), 0);
    assert_eq!(ScaleFactor::try_new(-5)?.get(), -5);
    assert_eq!(ScaleFactor::try_new(12)?.get(), 12);
    assert!(ScaleFactor::try_new(-39).is_err());
    assert!(ScaleFactor::try_new(39).is_err());

    assert_eq!(CobolExitCode::SUCCESS.as_u8(), 0);
    assert_eq!(CobolExitCode::ERROR.as_u8(), 1);
    assert_eq!(CobolExitCode::UNIMPLEMENTED.as_u8(), 78);
    assert_eq!(CobolExitCode::new(42).as_u8(), 42);

    assert_eq!(FileStatusKind::ALL.len(), 28);
    for &kind in FileStatusKind::ALL {
        let code = FileStatusCode::from_kind(kind);
        assert_eq!(kind.code(), code);
        assert_eq!(code.kind(), Some(kind));
        assert_eq!(FileStatusCode::try_from_ascii(*code.as_bytes())?, code);
        assert_eq!(code.as_str().len(), 2);
    }
    let custom_status = FileStatusCode::try_from_ascii(*b"99")?;
    assert_eq!(custom_status.kind(), None);
    assert!(FileStatusKind::Success00.code().is_success());
    assert!(!FileStatusKind::FileNotFound35.code().is_success());
    assert!(FileStatusCode::try_from_ascii(*b" 0").is_err());
    assert!(FileStatusCode::try_from_ascii(*b"0 ").is_err());

    assert_eq!(ResourceLimitKind::ALL.len(), 6);
    for &rk in ResourceLimitKind::ALL {
        let err = CoblangError::ResourceLimitExceeded {
            resource: rk,
            limit: 10,
            observed: 11,
        };
        assert!(err.to_string().contains(rk.as_str()));
    }
    Ok(())
}

/// Custom deterministic host clock callback used in [`host_clock_and_sandbox_pid_roundtrip`].
const fn sample_host_clock() -> (i64, u32) {
    (1_750_000_000, 1_500_000_000)
}

/// Custom freestanding environment lookup callback used in [`host_clock_and_sandbox_pid_roundtrip`].
///
/// # Arguments
///
/// * `key` - Environment variable name queried via [`coblang_common::host_env_var`].
fn sample_host_env_lookup(key: &str) -> Option<String> {
    if key == "COBLANG_SMOKE_CUSTOM_ENV" {
        Some(String::from("sandbox-env-value"))
    } else {
        std::env::var(key).ok()
    }
}

/// Exercises `host_clock` overrides, clamping, monotonic freestanding fallback, and sandbox PID.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn host_clock_and_sandbox_pid_roundtrip() -> Result<()> {
    use coblang_common::{
        DEFAULT_FREESTANDING_UNIX_SECS, current_process_id_or_sandbox, current_unix_timestamp_utc,
        host_env_var, next_freestanding_fallback_timestamp, register_host_env_lookup,
        register_host_unix_clock, reset_freestanding_fallback_counter, resolve_wasm_virtual_pid,
        set_static_unix_clock_override, set_wasm_virtual_pid_override,
    };

    reset_freestanding_fallback_counter();
    let (f0_s, f0_n) = next_freestanding_fallback_timestamp();
    let (f1_s, f1_n) = next_freestanding_fallback_timestamp();
    assert_eq!(f0_s, DEFAULT_FREESTANDING_UNIX_SECS);
    assert_eq!(f0_n, 0);
    assert_eq!(f1_s, DEFAULT_FREESTANDING_UNIX_SECS);
    assert_eq!(f1_n, 1_000);

    set_static_unix_clock_override(Some((1_720_000_000, 2_000_000_000)));
    assert_eq!(current_unix_timestamp_utc(), (1_720_000_000, 999_999_999));

    register_host_unix_clock(Some(sample_host_clock));
    assert_eq!(current_unix_timestamp_utc(), (1_750_000_000, 999_999_999));

    register_host_unix_clock(None);
    assert_eq!(current_unix_timestamp_utc(), (1_720_000_000, 999_999_999));

    set_static_unix_clock_override(None);
    let (live_secs, live_nanos) = current_unix_timestamp_utc();
    assert!(live_secs >= DEFAULT_FREESTANDING_UNIX_SECS);
    assert!(live_nanos < 1_000_000_000);
    assert!(current_process_id_or_sandbox() >= 1);

    set_wasm_virtual_pid_override(42);
    assert_eq!(current_process_id_or_sandbox(), 42);
    set_wasm_virtual_pid_override(0);
    assert_eq!(resolve_wasm_virtual_pid(42, Some("99")), 42);
    assert_eq!(resolve_wasm_virtual_pid(0, Some(" 77 ")), 77);
    assert_eq!(resolve_wasm_virtual_pid(0, Some("0")), 1);
    assert_eq!(resolve_wasm_virtual_pid(0, Some("invalid")), 1);
    assert_eq!(resolve_wasm_virtual_pid(0, None), 1);

    register_host_env_lookup(Some(sample_host_env_lookup));
    assert_eq!(
        host_env_var("COBLANG_SMOKE_CUSTOM_ENV").as_deref(),
        Some("sandbox-env-value")
    );
    register_host_env_lookup(None);
    assert_eq!(host_env_var("COBLANG_SMOKE_CUSTOM_ENV"), None);

    assert_eq!(
        coblang_common::resolve_wasm_temp_dir_with(
            Some(std::ffi::OsStr::new("/sandbox/tmp")),
            false,
        ),
        std::path::PathBuf::from("/sandbox/tmp"),
    );
    assert_eq!(
        coblang_common::resolve_wasm_temp_dir_with(Some(std::ffi::OsStr::new("")), true),
        std::path::PathBuf::from("/tmp"),
    );
    assert_eq!(
        coblang_common::resolve_wasm_temp_dir_with(None, false),
        std::path::PathBuf::from("."),
    );
    assert!(
        !coblang_common::temp_dir_or_wasi_fallback()
            .as_os_str()
            .is_empty()
    );
    core::hint::black_box(Ok(()))
}

/// Exercises Phase G0 `CoblangError` variants and `StandardEra` chronological domain algebra.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn phase_g0_errors_and_standard_eras_roundtrip() -> Result<()> {
    let g0_errors = [
        CoblangError::IsamWalJournal {
            path: std::path::PathBuf::from("acct.isam.wal"),
            frame_index: 2,
            reason: String::from("bad crc32"),
        },
        CoblangError::OsRecordLock {
            path: std::path::PathBuf::from("acct.isam"),
            offset: 0x4000_0000_0000_0001,
            reason: String::from("EDEADLK"),
        },
        CoblangError::CodepageConversion {
            codepage: String::from("SHIFT_JIS"),
            byte_offset: 3,
            reason: String::from("truncated lead byte"),
        },
        CoblangError::UnsupportedCodepage {
            requested: String::from("KOI8-U"),
            supported_hint: "EBCDIC, ISO-8859, UTF, Shift_JIS, EUC-JP, GB18030, Big5",
        },
        CoblangError::XmlSchemaValidation {
            schema_label: String::from("order.xsd"),
            line: LineNumber::from_one_based_u32_clamped(14),
            reason: String::from("unexpected element"),
        },
        CoblangError::TerminfoDatabase {
            term_name: String::from("xterm"),
            path: std::path::PathBuf::from("/usr/share/terminfo/78/xterm"),
            reason: String::from("bad magic"),
        },
        CoblangError::ExecPreprocess {
            kind: coblang_common::ExecStatementKind::Sql,
            location: coblang_common::SourceLocus::new(
                "pay.sqb",
                LineNumber::from_one_based_u32_clamped(22),
                ColumnNumber::from_one_based_u32_clamped(9),
            ),
            reason: String::from("missing END-EXEC"),
        },
    ];
    for err in &g0_errors {
        assert_ne!(err.to_string(), "");
        assert!(err.source().is_none());
    }

    assert_eq!(StandardEra::ALL.len(), 10);
    let mut prev_year = 0_u16;
    for &era in StandardEra::ALL {
        assert!(era.publication_year() > prev_year);
        prev_year = era.publication_year();
        let dialect = era.to_dialect();
        assert!(dialect.is_standard_cobol());
        assert_eq!(dialect.standard_era(), Some(era));
    }
    for vendor in [
        Dialect::Default,
        Dialect::Ibm,
        Dialect::MicroFocus,
        Dialect::Gnu,
        Dialect::Bs2000,
        Dialect::Acu,
        Dialect::XOpen,
    ] {
        assert!(!vendor.is_standard_cobol());
        assert_eq!(vendor.standard_era(), None);
    }
    core::hint::black_box(Ok(()))
}

/// Exercises Phase G0 expanded `TargetArch` / `TargetEndianness` triples and `FileLockBatchHint`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn phase_g0_target_architectures_and_lock_hints_roundtrip() -> Result<()> {
    for (triple, expected_arch, expected_endian, expected_ptr, expected_msvc, expected_dm) in [
        (
            "s390x-unknown-linux-gnu",
            TargetArch::S390x,
            TargetEndianness::Big,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "systemz-ibm-zos",
            TargetArch::S390x,
            TargetEndianness::Big,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "powerpc64le-unknown-linux-gnu",
            TargetArch::PowerPc64Le,
            TargetEndianness::Little,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "ppc64le-unknown-linux-gnu",
            TargetArch::PowerPc64Le,
            TargetEndianness::Little,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "powerpc64-ibm-aix",
            TargetArch::PowerPc64,
            TargetEndianness::Big,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "ppc64-unknown-linux-gnu",
            TargetArch::PowerPc64,
            TargetEndianness::Big,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "riscv64gc-unknown-linux-gnu",
            TargetArch::Riscv64,
            TargetEndianness::Little,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "i686-pc-windows-msvc",
            TargetArch::X86,
            TargetEndianness::Little,
            PointerByteWidth::Bytes4,
            "/MACHINE:X86",
            TargetDataModel::Ilp32,
        ),
        (
            "armv7-unknown-linux-gnueabihf",
            TargetArch::Arm32,
            TargetEndianness::Little,
            PointerByteWidth::Bytes4,
            "/MACHINE:ARM",
            TargetDataModel::Ilp32,
        ),
        (
            "thumbv7neon-linux-androideabi",
            TargetArch::Arm32,
            TargetEndianness::Little,
            PointerByteWidth::Bytes4,
            "/MACHINE:ARM",
            TargetDataModel::Ilp32,
        ),
    ] {
        let arch = TargetArch::from_target_triple(triple);
        assert_eq!(arch, expected_arch);
        assert_eq!(arch.endianness(), expected_endian);
        assert_eq!(
            arch.endianness().is_big_endian(),
            expected_endian == TargetEndianness::Big
        );
        assert_eq!(arch.pointer_byte_width(), expected_ptr);
        assert_eq!(arch.msvc_machine_flag(), expected_msvc);
        assert_eq!(TargetDataModel::from_target_triple(triple), expected_dm);
    }

    assert_eq!(FileLockBatchHint::default(), FileLockBatchHint::None);
    assert_ne!(
        FileLockBatchHint::MassUpdate,
        FileLockBatchHint::BulkAddition
    );
    core::hint::black_box(Ok(()))
}

/// Exercises Phase G0 `CodepageId`, `SanitizerSet`, and WAL/lock/pool/decimal bounds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g0_codepages_sanitizers_and_bounds_roundtrip() -> Result<()> {
    assert_eq!(CodepageId::ALL.len(), 28);
    for &cp in CodepageId::ALL {
        assert_ne!(cp.canonical_name(), "");
        assert_eq!(CodepageId::from_ccsid(cp.ccsid()), Some(cp));
        assert_eq!(CodepageId::from_alias(cp.canonical_name()), Some(cp));
        assert_eq!(CodepageId::from_alias(&cp.ccsid().to_string()), Some(cp));
        let _ignored = cp.is_ebcdic();
        let _ignored = cp.is_multibyte();
    }
    assert!(CodepageId::Ibm1140.is_ebcdic());
    assert!(!CodepageId::Utf8.is_ebcdic());
    assert!(CodepageId::ShiftJisCp932.is_multibyte());
    assert!(!CodepageId::Windows1252.is_multibyte());
    assert_eq!(
        CodepageId::from_alias("IBM-1140//TRANSLIT"),
        Some(CodepageId::Ibm1140)
    );
    assert_eq!(CodepageId::from_alias("ebcdic"), Some(CodepageId::Ibm037));
    assert_eq!(
        CodepageId::from_alias("latin9"),
        Some(CodepageId::Iso8859_15)
    );
    assert_eq!(
        CodepageId::from_alias("cp932"),
        Some(CodepageId::ShiftJisCp932)
    );
    assert_eq!(CodepageId::from_alias("gbk"), Some(CodepageId::Gb18030));
    assert_eq!(
        CodepageId::from_alias("ANSI_X3.4-1968"),
        Some(CodepageId::Ascii)
    );
    assert_eq!(CodepageId::from_ccsid(999_999), None);
    assert_eq!(CodepageId::from_alias("unknown-charset"), None);

    let mut sans = SanitizerSet::default();
    assert!(sans.is_empty());
    assert!(!sans.apply_cli_flag("-O2")?);
    assert!(sans.apply_cli_flag("-fsanitize=address,undefined")?);
    assert!(!sans.is_empty());
    assert!(sans.contains(SanitizerKind::Address));
    assert!(sans.contains(SanitizerKind::Undefined));
    assert!(sans.apply_cli_flag("-fno-sanitize=address")?);
    assert!(!sans.contains(SanitizerKind::Address));
    assert!(sans.contains(SanitizerKind::Undefined));
    assert!(sans.apply_cli_flag("-fno-sanitize=all")?);
    assert!(sans.is_empty());
    assert!(sans.apply_cli_flag("-fsanitize=").is_err());
    assert!(sans.apply_cli_flag("-fsanitize=all").is_err());
    assert!(sans.apply_cli_flag("-fsanitize=thread").is_err());

    assert_eq!(WalGeneration::INITIAL.get(), 1);
    assert_eq!(WalGeneration::try_new(42)?.get(), 42);
    assert_eq!(WalGeneration::INITIAL.next_checked()?.get(), 2);
    assert!(WalGeneration::try_new(0).is_err());
    assert!(WalGeneration::try_new(u64::MAX)?.next_checked().is_err());

    let slot_a = RecordLockSlotOffset::from_key_bytes(b"CUST-0001");
    let slot_b = RecordLockSlotOffset::from_relative_slot(17);
    assert_eq!(RecordLockSlotOffset::try_new(slot_a.get())?, slot_a);
    assert!(slot_a.as_posix_off_t() >= 0x4000_0000_0000_0000);
    assert_ne!(slot_a, slot_b);
    assert!(RecordLockSlotOffset::try_new(0).is_err());
    assert!(RecordLockSlotOffset::try_new(u64::MAX).is_err());

    assert_eq!(CleanPagePoolCapacity::DEFAULT_COMPACT.get(), 64);
    assert_eq!(
        CleanPagePoolCapacity::DEFAULT_MASS_UPDATE.max_bytes(),
        256 * 4096
    );
    assert_eq!(CleanPagePoolCapacity::try_new(128)?.get(), 128);
    assert!(CleanPagePoolCapacity::try_new(8).is_err());
    assert!(CleanPagePoolCapacity::try_new(20_000).is_err());

    assert_eq!(DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2.get(), 19);
    assert_eq!(DecimalOutlineDigitThreshold::DEFAULT_INLINED_O3.get(), 38);
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::O0),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::O1),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::O2),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::Os),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::Oz),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::O3),
        DecimalOutlineDigitThreshold::DEFAULT_INLINED_O3
    );
    assert_eq!(DecimalOutlineDigitThreshold::try_new(25)?.get(), 25);
    assert!(DecimalOutlineDigitThreshold::try_new(0).is_err());
    assert!(DecimalOutlineDigitThreshold::try_new(39).is_err());
    Ok(())
}

/// Verifies `SsrangeMode::default()` and `SsrangeMode::parse_directive_option` across levels `1..=3` and invalid inputs.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn ssrange_mode_directive_parsing() -> Result<()> {
    assert_eq!(
        coblang_common::SsrangeMode::default(),
        coblang_common::SsrangeMode::Off
    );
    assert_eq!(
        coblang_common::SsrangeMode::parse_directive_option(" 1 "),
        Some(coblang_common::SsrangeMode::Level1)
    );
    assert_eq!(
        coblang_common::SsrangeMode::parse_directive_option("2"),
        Some(coblang_common::SsrangeMode::Level2)
    );
    assert_eq!(
        coblang_common::SsrangeMode::parse_directive_option("3"),
        Some(coblang_common::SsrangeMode::Level3)
    );
    assert_eq!(
        coblang_common::SsrangeMode::parse_directive_option("0"),
        None
    );
    core::hint::black_box(Ok(()))
}

/// Verifies `PointerByteWidth::from_usize_byte_width` and `TargetEndianness::from_target_triple` across 32-bit, 64-bit, big-endian, and little-endian triples.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn pointer_byte_width_and_target_endianness_helpers() -> Result<()> {
    assert_eq!(
        PointerByteWidth::from_usize_byte_width(4),
        PointerByteWidth::Bytes4
    );
    assert_eq!(
        PointerByteWidth::from_usize_byte_width(8),
        PointerByteWidth::Bytes8
    );
    assert_eq!(
        PointerByteWidth::default(),
        PointerByteWidth::from_usize_byte_width(size_of::<usize>())
    );
    assert_eq!(
        TargetEndianness::from_target_triple("s390x-unknown-linux-gnu"),
        TargetEndianness::Big
    );
    assert_eq!(
        TargetEndianness::from_target_triple("powerpc64-unknown-linux-gnu"),
        TargetEndianness::Big
    );
    assert_eq!(
        TargetEndianness::from_target_triple("powerpc64le-unknown-linux-gnu"),
        TargetEndianness::Little
    );
    core::hint::black_box(Ok(()))
}
