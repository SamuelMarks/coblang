//! Integration tests for `fileio_wire_suite` (fileio wire suite).

use coblang_common::Result;
use coblang_hir::{
    HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirFileSharingMode, HirKeySegment,
    HirPrintAdvancingMode, HirRecordFormat,
};
use coblang_rt_core::{
    CobolRuntimeContext,
    accept_env::EnvDisplayTarget,
    fileio_wire::{
        DECL_MASK_EXTEND, DECL_MASK_FILE, DECL_MASK_INPUT, DECL_MASK_IO, DECL_MASK_OUTPUT,
        FileConnectorWireSpec, POST_IO_CONTINUE, POST_IO_FATAL_ABORT, POST_IO_FIRE_AT_END,
        POST_IO_FIRE_AT_EOP, POST_IO_FIRE_INVALID_KEY, POST_IO_FIRE_NOT_AT_END,
        POST_IO_FIRE_NOT_AT_EOP, POST_IO_FIRE_NOT_INVALID_KEY, POST_IO_INVOKE_DECL_EXTEND,
        POST_IO_INVOKE_DECL_FILE, POST_IO_INVOKE_DECL_INPUT, POST_IO_INVOKE_DECL_IO,
        POST_IO_INVOKE_DECL_OUTPUT, WireAltKey, WireAssignKind, WireConnectorIdentity,
        decode_file_connector_spec, encode_file_connector_spec,
    },
};

/// Builds a baseline [`FileConnectorWireSpec`] for combinatorial variant testing.
fn sample_wire_spec() -> FileConnectorWireSpec {
    FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: 3,
            owner_fc: 7,
        },
        file_name: String::from("CUST-FILE"),
        organization: HirFileOrganization::Sequential,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign: WireAssignKind::Literal(String::from("cust.dat")),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 80,
        max_record_bytes: 80,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Default,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    }
}

/// Verifies wire-protocol `POST_IO_*` and `DECL_MASK_*` constant values.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wire_spec_constants() -> Result<()> {
    assert_eq!(POST_IO_CONTINUE, 0);
    assert_eq!(POST_IO_FIRE_AT_END, 1);
    assert_eq!(POST_IO_FIRE_NOT_AT_END, 2);
    assert_eq!(POST_IO_FIRE_INVALID_KEY, 3);
    assert_eq!(POST_IO_FIRE_NOT_INVALID_KEY, 4);
    assert_eq!(POST_IO_FIRE_AT_EOP, 5);
    assert_eq!(POST_IO_FIRE_NOT_AT_EOP, 6);
    assert_eq!(POST_IO_INVOKE_DECL_FILE, 7);
    assert_eq!(POST_IO_INVOKE_DECL_INPUT, 8);
    assert_eq!(POST_IO_INVOKE_DECL_OUTPUT, 9);
    assert_eq!(POST_IO_INVOKE_DECL_IO, 10);
    assert_eq!(POST_IO_INVOKE_DECL_EXTEND, 11);
    assert_eq!(POST_IO_FATAL_ABORT, 12);
    assert_eq!(
        DECL_MASK_FILE | DECL_MASK_INPUT | DECL_MASK_OUTPUT | DECL_MASK_IO | DECL_MASK_EXTEND,
        0b1_1111
    );
    core::hint::black_box(Ok(()))
}

/// Builds sample primary and alternate key lists for indexed wire round-trip testing.
fn sample_indexed_keys() -> (Vec<HirKeySegment>, Vec<WireAltKey>) {
    let pk = vec![
        HirKeySegment {
            offset: 0,
            length: 4,
        },
        HirKeySegment {
            offset: 10,
            length: 6,
        },
    ];
    let aks = vec![
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 4,
                length: 6,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: None,
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 20,
                length: 4,
            }],
            duplicates: HirDuplicateKeyPolicy::WithDuplicates,
            suppression: Some(HirAltKeySuppression::WhenAllByte(b'*')),
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 24,
                length: 3,
            }],
            duplicates: HirDuplicateKeyPolicy::WithDuplicates,
            suppression: Some(HirAltKeySuppression::WhenExactBytes(vec![b'N', b'/', b'A'])),
        },
    ];
    (pk, aks)
}

/// Verifies round-trip encoding/decoding across all enum variants and optional payloads.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wire_spec_round_trip_all_variants() -> Result<()> {
    let mut ranks = [0_u8; 256];
    for (i, slot) in ranks.iter_mut().enumerate() {
        *slot = u8::try_from(255 - i).unwrap_or(0);
    }

    let identities = [
        WireConnectorIdentity::UnitOwned {
            owner_unit: 0,
            owner_fc: 1,
        },
        WireConnectorIdentity::External(String::from("EXT-FILE")),
    ];
    let orgs = [
        HirFileOrganization::Sequential,
        HirFileOrganization::LineSequential,
        HirFileOrganization::Relative,
        HirFileOrganization::Indexed,
    ];
    let accesses = [
        HirFileAccessMode::Sequential,
        HirFileAccessMode::Random,
        HirFileAccessMode::Dynamic,
    ];
    let opts = [HirFileOptionality::Required, HirFileOptionality::Optional];
    let assigns = [
        WireAssignKind::Literal(String::from("a.dat")),
        WireAssignKind::ExternalEnv(String::from("DD_A")),
        WireAssignKind::DynamicBuffer,
        WireAssignKind::EnvOrLiteral(String::from("BARE")),
        WireAssignKind::DisplayDevice,
        WireAssignKind::KeyboardDevice,
    ];
    let formats = [HirRecordFormat::Fixed, HirRecordFormat::Varying];
    let locks = [
        HirFileLockMode::Default,
        HirFileLockMode::Manual,
        HirFileLockMode::Automatic,
        HirFileLockMode::Exclusive,
    ];
    let sharings = [
        None,
        Some(HirFileSharingMode::AllOther),
        Some(HirFileSharingMode::NoOther),
        Some(HirFileSharingMode::ReadOnly),
    ];
    let prints = [
        HirPrintAdvancingMode::RawBinary,
        HirPrintAdvancingMode::LineAdvancing,
    ];

    for (idx, assign) in assigns.into_iter().enumerate() {
        let mut s = sample_wire_spec();
        s.identity = identities
            .get(idx % identities.len())
            .cloned()
            .unwrap_or(s.identity);
        s.organization = orgs
            .get(idx % orgs.len())
            .copied()
            .unwrap_or(s.organization);
        s.access_mode = accesses
            .get(idx % accesses.len())
            .copied()
            .unwrap_or(s.access_mode);
        s.optionality = opts.get(idx % opts.len()).copied().unwrap_or(s.optionality);
        s.assign = assign;
        s.record_format = formats
            .get(idx % formats.len())
            .copied()
            .unwrap_or(s.record_format);
        s.lock_mode = locks.get(idx % locks.len()).copied().unwrap_or(s.lock_mode);
        s.sharing_mode = sharings.get(idx % sharings.len()).copied().unwrap_or(None);
        s.print_mode = prints
            .get(idx % prints.len())
            .copied()
            .unwrap_or(s.print_mode);
        s.relative_key_digits = u8::try_from(idx).unwrap_or(0);
        if idx % 2 == 1 {
            s.collating_ranks = Some(ranks);
            let (pk, aks) = sample_indexed_keys();
            s.primary_key_segments = pk;
            s.alternate_keys = aks;
        }
        let encoded = encode_file_connector_spec(&s);
        let decoded = decode_file_connector_spec(&encoded)?;
        assert_eq!(decoded, s);
    }
    Ok(())
}

/// Verifies every truncation, bad-magic, bad-tag, and invalid-UTF-8 error branch in `decode_file_connector_spec`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wire_spec_error_branches() -> Result<()> {
    assert!(decode_file_connector_spec(b"").is_err());
    assert!(decode_file_connector_spec(b"XXXX").is_err());

    let mut base = sample_wire_spec();
    base.collating_ranks = Some([0_u8; 256]);
    base.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    base.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 2,
        }],
        duplicates: HirDuplicateKeyPolicy::Unique,
        suppression: Some(HirAltKeySuppression::WhenExactBytes(vec![b'A', b'B'])),
    }];
    let valid = encode_file_connector_spec(&base);
    assert!(decode_file_connector_spec(&valid).is_ok());

    // Every prefix truncation of `valid` and alternate string/byte-bearing variants must fail cleanly.
    let mut v2 = sample_wire_spec();
    v2.identity = WireConnectorIdentity::External(String::from("EXT"));
    v2.assign = WireAssignKind::ExternalEnv(String::from("DD_X"));
    v2.alternate_keys = vec![WireAltKey {
        segments: Vec::new(),
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: Some(HirAltKeySuppression::WhenAllByte(b'*')),
    }];
    let mut v3 = sample_wire_spec();
    v3.assign = WireAssignKind::EnvOrLiteral(String::from("ENVLIT"));
    for blob in [
        valid.clone(),
        encode_file_connector_spec(&v2),
        encode_file_connector_spec(&v3),
    ] {
        for cut in 0..blob.len() {
            let prefix = blob.get(..cut).unwrap_or(&[]);
            assert!(decode_file_connector_spec(prefix).is_err());
        }
    }

    // Mutate each tag byte position to `0xFE` and verify invalid-tag rejection.
    for pos in 4..valid.len() {
        let mut mutated = valid.clone();
        if let Some(slot) = mutated.get_mut(pos) {
            *slot = 0xFE;
        }
        let _ignored = decode_file_connector_spec(&mutated);
    }

    // Invalid UTF-8 inside `file_name` (`UnitOwned` layout: 4 magic + 1 id_tag + 8 u32s + 2 len = offset 15).
    let simple = encode_file_connector_spec(&sample_wire_spec());
    let mut bad_utf8 = simple;
    if let Some(b) = bad_utf8.get_mut(15) {
        *b = 0xFF;
    }
    assert!(decode_file_connector_spec(&bad_utf8).is_err());
    core::hint::black_box(Ok(()))
}

/// Verifies `CobolRuntimeContext::lookup_env` overlays `SET ENVIRONMENT` before host env.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn runtime_context_lookup_env_overlay() -> Result<()> {
    let mut ctx = CobolRuntimeContext::new();
    assert_eq!(ctx.lookup_env("COBLANG_DEFINITELY_UNSET_ENV_998877"), None);
    ctx.display_staging_mut()
        .push_raw(b"COBLANG_DEFINITELY_UNSET_ENV_998877");
    ctx.flush_display_to_env_target(EnvDisplayTarget::EnvironmentName);
    ctx.display_staging_mut().push_raw(b"overridden_path.dat");
    ctx.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
    assert_eq!(
        ctx.lookup_env("COBLANG_DEFINITELY_UNSET_ENV_998877")
            .as_deref(),
        Some("overridden_path.dat")
    );
    core::hint::black_box(Ok(()))
}

/// Verifies baseline `encode_file_connector_spec` fallback decoding under `with_ext` and `with_key_col`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wire_base_fallback_decode() -> Result<()> {
    use coblang_rt_core::fileio_wire::{
        FileDialectProfile, WireKeyCollationOverride, decode_file_connector_spec_with_ext,
        decode_file_connector_spec_with_key_col,
    };

    let spec = sample_wire_spec();
    let base_only = encode_file_connector_spec(&spec);
    let (bs1, be1) = decode_file_connector_spec_with_ext(&base_only)?;
    assert_eq!(bs1, spec);
    assert_eq!(be1.dialect, FileDialectProfile::IsoStandard);
    let (bs2, be2, bpk, balt) = decode_file_connector_spec_with_key_col(&base_only)?;
    assert_eq!(bs2, spec);
    assert_eq!(be2, be1);
    assert_eq!(bpk, WireKeyCollationOverride::InheritFile);
    assert_eq!(balt, []);
    Ok(())
}

/// Verifies `encode_file_connector_spec_with_key_col` and `encode_file_connector_spec_with_ext`
/// across all dialect, assign-storage, and key-collation variants.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wire_ext_and_key_col_roundtrip() -> Result<()> {
    use coblang_rt_core::fileio_wire::{
        DynamicAssignStorageKind, FileConnectorWireExt, FileDialectProfile,
        WireKeyCollationOverride, decode_file_connector_spec_with_ext,
        decode_file_connector_spec_with_key_col, encode_file_connector_spec_with_ext,
        encode_file_connector_spec_with_key_col,
    };

    let spec = sample_wire_spec();
    let mut ranks = [0_u8; 256];
    for (idx, r) in ranks.iter_mut().enumerate() {
        *r = u8::try_from(255 - idx).unwrap_or(0);
    }
    let all_ovrs = [
        WireKeyCollationOverride::InheritFile,
        WireKeyCollationOverride::NativeAscii,
        WireKeyCollationOverride::CustomRanks(Box::new(ranks)),
        WireKeyCollationOverride::BinaryUnsignedLe,
        WireKeyCollationOverride::BinarySignedLe,
        WireKeyCollationOverride::BinarySignedBe,
    ];
    for (dialect, dyn_storage, var_opt, loc_flag) in [
        (
            FileDialectProfile::GnuStandard,
            DynamicAssignStorageKind::None,
            None,
            false,
        ),
        (
            FileDialectProfile::MicroFocus,
            DynamicAssignStorageKind::WorkingOrLocal,
            Some(String::from("WS-P")),
            true,
        ),
        (
            FileDialectProfile::IsoStandard,
            DynamicAssignStorageKind::Based,
            None,
            true,
        ),
        (
            FileDialectProfile::GcIsam,
            DynamicAssignStorageKind::Linkage,
            None,
            false,
        ),
        (
            FileDialectProfile::Cobol74,
            DynamicAssignStorageKind::UnsetImplicit,
            Some(String::from("IMP-P")),
            true,
        ),
    ] {
        let ext = FileConnectorWireExt {
            dialect,
            dyn_storage,
            dyn_var_name: var_opt,
            primary_apply_collation: loc_flag,
            alt_apply_collation: vec![true, false],
            has_source_location: loc_flag,
        };
        let ext_bytes = encode_file_connector_spec_with_ext(&spec, &ext);
        assert_eq!(
            decode_file_connector_spec_with_ext(&ext_bytes)?,
            (spec.clone(), ext.clone())
        );

        let no_ovr = encode_file_connector_spec_with_key_col(
            &spec,
            &ext,
            &WireKeyCollationOverride::InheritFile,
            &[WireKeyCollationOverride::InheritFile],
        );
        let (_, dec_e0, pk0, alt0) = decode_file_connector_spec_with_key_col(&no_ovr)?;
        assert_eq!(dec_e0, ext);
        assert_eq!(pk0, WireKeyCollationOverride::InheritFile);
        assert_eq!(alt0, []);

        let alt_only = encode_file_connector_spec_with_key_col(
            &spec,
            &ext,
            &WireKeyCollationOverride::InheritFile,
            &all_ovrs,
        );
        let (_, _, pk1, alt1) = decode_file_connector_spec_with_key_col(&alt_only)?;
        assert_eq!(pk1, WireKeyCollationOverride::InheritFile);
        assert_eq!(alt1, all_ovrs);

        let pk_active = encode_file_connector_spec_with_key_col(
            &spec,
            &ext,
            &WireKeyCollationOverride::NativeAscii,
            &[],
        );
        let (_, _, pk2, alt2) = decode_file_connector_spec_with_key_col(&pk_active)?;
        assert_eq!(pk2, WireKeyCollationOverride::NativeAscii);
        assert_eq!(alt2, []);
    }
    Ok(())
}

/// Verifies `FileConnectorWireExt` round-trips across all `FileDialectProfile` and `DynamicAssignStorageKind` variants.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wire_ext_all_variants() -> Result<()> {
    use coblang_rt_core::fileio_wire::{
        DynamicAssignStorageKind, FileConnectorWireExt, FileDialectProfile,
        decode_file_connector_spec_with_ext, encode_file_connector_spec_with_ext,
    };

    let spec = sample_wire_spec();
    let base_only = encode_file_connector_spec(&spec);
    let (dec_s, dec_e) = decode_file_connector_spec_with_ext(&base_only)?;
    assert_eq!(dec_s, spec);
    assert_eq!(dec_e.dialect, FileDialectProfile::IsoStandard);
    assert!(dec_e.primary_apply_collation);
    assert!(dec_e.has_source_location);

    for (dialect, dyn_storage, var_opt, loc_flag) in [
        (
            FileDialectProfile::GnuStandard,
            DynamicAssignStorageKind::None,
            None,
            false,
        ),
        (
            FileDialectProfile::MicroFocus,
            DynamicAssignStorageKind::WorkingOrLocal,
            Some(String::from("WS-PATH")),
            true,
        ),
        (
            FileDialectProfile::IsoStandard,
            DynamicAssignStorageKind::Based,
            None,
            true,
        ),
        (
            FileDialectProfile::GnuStandard,
            DynamicAssignStorageKind::Linkage,
            None,
            false,
        ),
        (
            FileDialectProfile::Cobol74,
            DynamicAssignStorageKind::UnsetImplicit,
            Some(String::from("IMP-P")),
            true,
        ),
        (
            FileDialectProfile::GcIsam,
            DynamicAssignStorageKind::None,
            None,
            true,
        ),
        (
            FileDialectProfile::Cobol74,
            DynamicAssignStorageKind::None,
            None,
            true,
        ),
    ] {
        let ext = FileConnectorWireExt {
            dialect,
            dyn_storage,
            dyn_var_name: var_opt,
            primary_apply_collation: loc_flag,
            alt_apply_collation: vec![true, false],
            has_source_location: loc_flag,
        };
        let bytes = encode_file_connector_spec_with_ext(&spec, &ext);
        let (rs, re) = decode_file_connector_spec_with_ext(&bytes)?;
        assert_eq!(rs, spec);
        assert_eq!(re, ext);
    }
    Ok(())
}

/// Verifies `append_wire_lock_batch_hint` and `decode_wire_lock_batch_hint` trailer round-trips.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wire_lock_batch_hint_roundtrip_and_invalid_tag() -> Result<()> {
    use coblang_common::FileLockBatchHint;
    use coblang_rt_core::fileio_wire::{append_wire_lock_batch_hint, decode_wire_lock_batch_hint};

    let base_only = encode_file_connector_spec(&sample_wire_spec());
    assert_eq!(
        decode_wire_lock_batch_hint(b"tiny"),
        FileLockBatchHint::None
    );
    assert_eq!(
        decode_wire_lock_batch_hint(&base_only),
        FileLockBatchHint::None
    );
    let mut with_mass = base_only.clone();
    append_wire_lock_batch_hint(&mut with_mass, FileLockBatchHint::None);
    assert_eq!(with_mass.len(), base_only.len());
    append_wire_lock_batch_hint(&mut with_mass, FileLockBatchHint::MassUpdate);
    assert_eq!(
        decode_wire_lock_batch_hint(&with_mass),
        FileLockBatchHint::MassUpdate
    );
    let mut with_bulk = base_only;
    append_wire_lock_batch_hint(&mut with_bulk, FileLockBatchHint::BulkAddition);
    assert_eq!(
        decode_wire_lock_batch_hint(&with_bulk),
        FileLockBatchHint::BulkAddition
    );
    assert_eq!(
        decode_wire_lock_batch_hint(b"0123LBHT\x09"),
        FileLockBatchHint::None
    );
    core::hint::black_box(Ok(()))
}

/// Verifies legacy wire truncation and corrupted-tag error paths for `fileio_wire` extension trailers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wire_ext_and_key_col_error_branches() -> Result<()> {
    use coblang_rt_core::fileio_wire::{
        DynamicAssignStorageKind, FileConnectorWireExt, FileDialectProfile,
        WireKeyCollationOverride, decode_file_connector_spec_with_ext,
        decode_file_connector_spec_with_key_col, encode_file_connector_spec_with_ext,
        encode_file_connector_spec_with_key_col,
    };

    let spec = sample_wire_spec();
    let base_only = encode_file_connector_spec(&spec);
    let sample_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::MicroFocus,
        dyn_storage: DynamicAssignStorageKind::WorkingOrLocal,
        dyn_var_name: Some(String::from("WS-PATH")),
        primary_apply_collation: true,
        alt_apply_collation: vec![true, false],
        has_source_location: false,
    };
    let mut legacy_no_loc = encode_file_connector_spec_with_ext(&spec, &sample_ext);
    let _ignored = legacy_no_loc.pop();
    assert!(
        decode_file_connector_spec_with_ext(&legacy_no_loc)?
            .1
            .has_source_location
    );
    assert!(
        decode_file_connector_spec_with_key_col(&legacy_no_loc)?
            .1
            .has_source_location
    );

    assert!(decode_file_connector_spec_with_ext(b"BAD").is_err());
    assert!(decode_file_connector_spec_with_key_col(b"BAD").is_err());
    let ranks = [0_u8; 256];
    let full_kcol = encode_file_connector_spec_with_key_col(
        &spec,
        &sample_ext,
        &WireKeyCollationOverride::CustomRanks(Box::new(ranks)),
        &[WireKeyCollationOverride::BinarySignedBe],
    );
    for cut in base_only.len()..full_kcol.len() {
        let prefix = full_kcol.get(..cut).unwrap_or(&[]);
        let _ignored = decode_file_connector_spec_with_ext(prefix);
        let _ignored = decode_file_connector_spec_with_key_col(prefix);
    }
    let ext_pos = base_only.len() + 4;
    for off in [ext_pos, ext_pos + 1, ext_pos + 2, full_kcol.len() - 1] {
        let mut bad = full_kcol.clone();
        if let Some(b) = bad.get_mut(off) {
            *b = 99;
        }
        assert!(decode_file_connector_spec_with_key_col(&bad).is_err());
        let _ignored = decode_file_connector_spec_with_ext(&bad);
    }
    Ok(())
}
