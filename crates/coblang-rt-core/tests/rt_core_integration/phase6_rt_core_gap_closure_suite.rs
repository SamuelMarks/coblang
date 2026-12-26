//! Integration tests for `phase6_rt_core_gap_closure_suite` (phase6 rt core gap closure suite).

use coblang_common::Result;
use coblang_decimal::{ArithmeticDialectMode, FloatBinary128, OverpunchDialect, PackedSignPolicy};
use coblang_hir::{FloatBinaryWidth, HirType};
use coblang_pic::MoveFieldDesc;
use coblang_rt_core::{
    CobolRuntimeContext,
    accept_env::{AcceptEnvState, EnvDisplayTarget},
    comm::{
        CommCdDirKind, CommEndpointKind, CommReceiveOutcome, CommReceiveUnitKind,
        CommReceiveWireMeta, CommSendIndWireMode, CommSendPayloadPresence, CommSendWireMeta,
        CommToggleKind, CommToggleWireMeta, McsRouterState,
    },
    desc_codec::{RuntimeFieldSpec, decode_field_spec, encode_field_spec},
    exceptions::{DumpValueSpec, ProfileFrameId, RuntimeProfiler, format_dump_typed_bytes},
    field_ops::{DecimalArithOp, DecimalEvalStack},
    m10_staging::StagedInspectOperand,
    m17_unicode_ops::{CharUnitMode, bytes_to_unit_chars, execute_unicode_inspect_converting},
};

/// Covers `env_overrides` accessors and `COBLANG_FAST_TIME_STEP_SECS` branches in `lib.rs` and `accept_env.rs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cover_env_overrides_and_fast_time_stepping() -> Result<()> {
    let mut ctx = CobolRuntimeContext::new();
    assert!(ctx.env_overrides().is_empty());
    ctx.display_staging_mut().push_raw(b"MY_VAR");
    ctx.flush_display_to_env_target(EnvDisplayTarget::EnvironmentName);
    ctx.display_staging_mut().push_raw(b"VAL1");
    ctx.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
    assert_eq!(
        ctx.env_overrides().get("MY_VAR").map(String::as_str),
        Some("VAL1")
    );

    let mut state = AcceptEnvState::new();
    assert!(state.env_overrides().is_empty());
    let mut err_buf = Vec::new();

    let dt_bad = state.resolve_datetime(
        &mut |k| match k {
            "COB_CURRENT_DATE" => Some(String::from("20260615120000")),
            "COBLANG_FAST_TIME_STEP_SECS" => Some(String::from("not_a_u32")),
            _ => None,
        },
        &mut err_buf,
    );
    assert_eq!((dt_bad.hour, dt_bad.minute, dt_bad.second), (12, 0, 0));

    let dt_zero = state.resolve_datetime(
        &mut |k| match k {
            "COB_CURRENT_DATE" => Some(String::from("20260615120000")),
            "COBLANG_FAST_TIME_STEP_SECS" => Some(String::from("0")),
            _ => None,
        },
        &mut err_buf,
    );
    assert_eq!((dt_zero.hour, dt_zero.minute, dt_zero.second), (12, 0, 0));

    let mut lookup_step5 = |k: &str| match k {
        "COB_CURRENT_DATE" => Some(String::from("20260615235958")),
        "COBLANG_FAST_TIME_STEP_SECS" => Some(String::from("5")),
        _ => None,
    };
    let dt1 = state.resolve_datetime(&mut lookup_step5, &mut err_buf);
    assert_eq!((dt1.hour, dt1.minute, dt1.second), (23, 59, 58));
    let dt2 = state.resolve_datetime(&mut lookup_step5, &mut err_buf);
    assert_eq!((dt2.hour, dt2.minute, dt2.second), (0, 0, 3));
    core::hint::black_box(Ok(()))
}

/// Covers `Utf8Chars` truncation in `desc_codec.rs`, `exceptions.rs` edge cases, and `Utf8FixedChars` in `m17_unicode_ops.rs`.
///
/// # Errors
///
/// Returns an error if valid descriptor decoding fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cover_desc_codec_exceptions_and_m17_utf8_fixed_chars() -> Result<()> {
    let desc = MoveFieldDesc {
        ty: HirType::Utf8Chars {
            max_chars: 4,
            byte_len: 16,
        },
        overpunch: OverpunchDialect::AsciiGnu,
        ..MoveFieldDesc::standard_gnu(HirType::Utf8Chars {
            max_chars: 4,
            byte_len: 16,
        })
    };
    let spec = RuntimeFieldSpec {
        desc: desc.clone(),
        packed_sign_rule: PackedSignPolicy::Gnu,
    };
    let encoded = encode_field_spec(&spec);
    assert_eq!(decode_field_spec(&encoded)?, spec);
    for cut in 0..encoded.len() {
        let prefix = encoded.get(..cut).unwrap_or(&[]);
        assert!(decode_field_spec(prefix).is_err());
    }

    assert_eq!(
        format_dump_typed_bytes(
            &[],
            DumpValueSpec::ZonedDecimal {
                digits: 2,
                scale: 0,
                signed: true,
                leading_sign: false,
                separate_sign: true,
            }
        ),
        Some(String::from("''"))
    );

    let mut prof = RuntimeProfiler::new();
    let _outcome = prof.enter_frame(ProfileFrameId::new(99), "unreg.cob", 1, 0);
    assert_eq!(prof.top_frame_kind_and_module(), None);

    let mode = CharUnitMode::from_desc(Some(&desc));
    assert_eq!(mode, CharUnitMode::Utf8FixedChars(4));
    assert_eq!(bytes_to_unit_chars(b"ab", mode), vec!['a', 'b', ' ', ' ']);
    assert_eq!(bytes_to_unit_chars(b"abcd", mode), vec!['a', 'b', 'c', 'd']);

    let mut target = [b' '; 16];
    target
        .get_mut(..2)
        .unwrap_or(&mut [])
        .copy_from_slice(b"ab");
    execute_unicode_inspect_converting(
        &mut target,
        mode,
        &StagedInspectOperand::Bytes(b"ab".to_vec()),
        &StagedInspectOperand::Bytes(b"XY".to_vec()),
        (None, None),
    );
    assert_eq!(target.get(..4), Some(b"XY  ".as_slice()));
    Ok(())
}

/// Covers `IsoStandardDecimal` and `IsoStandardBinary` error latching and `Bits128` dispatch in `field_ops.rs`.
///
/// # Errors
///
/// Returns an error if valid stack setup or evaluation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cover_field_ops_iso_decimal_and_binary_eval_branches() -> Result<()> {
    let mut dec_stack = DecimalEvalStack::new();
    dec_stack.push_ascii(b"10")?;
    dec_stack.push_ascii(b"0")?;
    dec_stack.apply_binop_with_mode(
        DecimalArithOp::Div,
        ArithmeticDialectMode::IsoStandardDecimal,
    )?;
    dec_stack.push_ascii(b"0")?;
    dec_stack.apply_binop_with_mode(
        DecimalArithOp::Div,
        ArithmeticDialectMode::IsoStandardDecimal,
    )?;

    let mut bin_stack = DecimalEvalStack::new();
    bin_stack.push_ascii(b"10")?;
    bin_stack.push_ascii(b"0")?;
    bin_stack.apply_binop_with_mode(
        DecimalArithOp::Div,
        ArithmeticDialectMode::IsoStandardBinary,
    )?;
    bin_stack.push_ascii(b"0")?;
    bin_stack.apply_binop_with_mode(
        DecimalArithOp::Div,
        ArithmeticDialectMode::IsoStandardBinary,
    )?;

    let f128_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let two_128 = FloatBinary128::from_f64(2.0)?.to_ne_bytes();
    let mut f128_stack = DecimalEvalStack::new();
    f128_stack.push_field(&two_128, &f128_spec)?;
    f128_stack.push_ascii(b"3")?;
    f128_stack.apply_binop_with_mode(
        DecimalArithOp::Add,
        ArithmeticDialectMode::IsoStandardBinary,
    )?;
    f128_stack.push_ascii(b"4")?;
    f128_stack.push_field(&two_128, &f128_spec)?;
    f128_stack.apply_binop_with_mode(
        DecimalArithOp::Mul,
        ArithmeticDialectMode::IsoStandardBinary,
    )?;
    Ok(())
}

/// Builds a space-filled `87`-byte input `CD` buffer with up to 4 hierarchical queue names.
///
/// # Arguments
///
/// * `names` - Slice of up to 4 queue/sub-queue names written at `0..48`.
fn make_input_cd(names: &[&[u8]]) -> [u8; 87] {
    let mut buf = [b' '; 87];
    for (i, &name) in names.iter().take(4).enumerate() {
        let off = i * 12;
        let len = name.len().min(12);
        buf.get_mut(off..off + len)
            .unwrap_or(&mut [])
            .copy_from_slice(name.get(..len).unwrap_or(&[]));
    }
    buf
}

/// Builds a space-filled output `CD` buffer (`10 + 13 * dests.len()` bytes) with `dest_count` and `text_len`.
///
/// # Arguments
///
/// * `count_raw` - 4-byte `DESTINATION COUNT` ASCII/overpunch slice (`0..4`).
/// * `text_len_raw` - 4-byte `TEXT LENGTH` ASCII slice (`4..8`).
/// * `dests` - Slice of symbolic destination names (`10 + 13 * idx + 1`).
fn make_output_cd(count_raw: &[u8], text_len_raw: &[u8], dests: &[&[u8]]) -> Vec<u8> {
    let mut buf = vec![b' '; 10 + 13 * dests.len().max(1)];
    buf.get_mut(0..4)
        .unwrap_or(&mut [])
        .copy_from_slice(count_raw);
    buf.get_mut(4..8)
        .unwrap_or(&mut [])
        .copy_from_slice(text_len_raw);
    for (idx, &d) in dests.iter().enumerate() {
        let base = 10 + idx * 13 + 1;
        let len = d.len().min(12);
        buf.get_mut(base..base + len)
            .unwrap_or(&mut [])
            .copy_from_slice(d.get(..len).unwrap_or(&[]));
    }
    buf
}

/// Builds a space-filled `33`-byte `I-O` `CD` buffer with `terminal` (`14..26`) and `text_len` (`26..30`).
///
/// # Arguments
///
/// * `terminal` - Symbolic terminal name bytes.
/// * `text_len_raw` - 4-byte `TEXT LENGTH` ASCII slice.
fn make_io_cd(terminal: &[u8], text_len_raw: &[u8]) -> [u8; 33] {
    let mut buf = [b' '; 33];
    let len = terminal.len().min(12);
    buf.get_mut(14..14 + len)
        .unwrap_or(&mut [])
        .copy_from_slice(terminal.get(..len).unwrap_or(&[]));
    buf.get_mut(26..30)
        .unwrap_or(&mut [])
        .copy_from_slice(text_len_raw);
    buf
}

/// Covers all C-ABI enum conversions and packed `i64` wire metadata codecs in `comm.rs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cover_comm_wire_codecs_and_abi_enums() -> Result<()> {
    for (dir, code) in [
        (CommCdDirKind::Input, 0),
        (CommCdDirKind::Output, 1),
        (CommCdDirKind::Io, 2),
    ] {
        assert_eq!(dir.to_abi_code(), code);
        assert_eq!(CommCdDirKind::from_abi_code(code), dir);
    }
    assert_eq!(CommCdDirKind::from_abi_code(99), CommCdDirKind::Input);

    assert_eq!(CommToggleKind::Enable.to_abi_code(), 0);
    assert_eq!(CommToggleKind::Disable.to_abi_code(), 1);
    assert_eq!(CommToggleKind::from_abi_code(0), CommToggleKind::Enable);
    assert_eq!(CommToggleKind::from_abi_code(7), CommToggleKind::Disable);

    for (ep, code) in [
        (CommEndpointKind::InputQueue, 0),
        (CommEndpointKind::InputTerminal, 1),
        (CommEndpointKind::IoTerminal, 2),
        (CommEndpointKind::OutputDestination, 3),
    ] {
        assert_eq!(ep.to_abi_code(), code);
        assert_eq!(CommEndpointKind::from_abi_code(code), ep);
    }
    assert_eq!(
        CommEndpointKind::from_abi_code(99),
        CommEndpointKind::InputQueue
    );

    assert_eq!(CommReceiveOutcome::StatusError.to_abi_code(), 0);
    assert_eq!(CommReceiveOutcome::DeliveredData.to_abi_code(), 1);
    assert_eq!(CommReceiveOutcome::NoDataAvailable.to_abi_code(), 2);

    for ep in [
        CommEndpointKind::InputQueue,
        CommEndpointKind::InputTerminal,
        CommEndpointKind::IoTerminal,
        CommEndpointKind::OutputDestination,
    ] {
        let tm = CommToggleWireMeta {
            action: CommToggleKind::Disable,
            endpoint: ep,
            cd_dir: CommCdDirKind::Io,
            dest_occurs: 3,
        };
        assert_eq!(CommToggleWireMeta::decode(tm.encode()), tm);
    }

    for (payload, ind_mode) in [
        (
            CommSendPayloadPresence::Omitted,
            CommSendIndWireMode::StaticCode,
        ),
        (
            CommSendPayloadPresence::Present,
            CommSendIndWireMode::DynamicVal,
        ),
    ] {
        let sm = CommSendWireMeta {
            cd_dir: CommCdDirKind::Io,
            payload,
            ind_mode,
            dest_occurs: 2,
        };
        assert_eq!(CommSendWireMeta::decode(sm.encode()), sm);
    }

    for (is_initial, unit) in [
        (false, CommReceiveUnitKind::Message),
        (true, CommReceiveUnitKind::Segment),
    ] {
        let rm = CommReceiveWireMeta {
            cd_dir: CommCdDirKind::Io,
            is_initial,
            unit,
        };
        assert_eq!(CommReceiveWireMeta::decode(rm.encode()), rm);
    }
    core::hint::black_box(Ok(()))
}

/// Covers `ensure_seeded`, `reset`, and all NIST CCVS-85 `CM101M`..`CM202M` seed profiles in `comm.rs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cover_comm_nist85_seeding_and_cataloged_passwords() -> Result<()> {
    let mut ctx = CobolRuntimeContext::new();
    let mcs = ctx.mcs_mut();
    mcs.ensure_seeded(None);
    mcs.ensure_seeded(Some("NIST85:CM101M"));
    mcs.reset();
    mcs.ensure_seeded(Some("UNRELATED_SEED"));
    mcs.reset();

    for profile in [
        "NIST85:CM101M",
        "NIST85:CM103M",
        "NIST85:CM104M",
        "NIST85:CM105M",
        "NIST85:CM201M",
        "NIST85:CM202M",
        "NIST85:CM999M",
    ] {
        let mut seeded = McsRouterState::new();
        seeded.ensure_seeded(Some(profile));

        let mut in_cd = make_input_cd(&[b"INPUTQUEUE1"]);
        seeded.execute_toggle(
            CommToggleWireMeta {
                action: CommToggleKind::Disable,
                endpoint: CommEndpointKind::InputQueue,
                cd_dir: CommCdDirKind::Input,
                dest_occurs: 1,
            },
            &mut in_cd,
            Some(b"WRONG"),
        );
        assert_eq!(in_cd.get(79..81), Some(b"40".as_slice()));

        let mut term_cd = make_input_cd(&[]);
        term_cd
            .get_mut(62..67)
            .unwrap_or(&mut [])
            .copy_from_slice(b"TERM1");
        seeded.execute_toggle(
            CommToggleWireMeta {
                action: CommToggleKind::Disable,
                endpoint: CommEndpointKind::InputTerminal,
                cd_dir: CommCdDirKind::Input,
                dest_occurs: 1,
            },
            &mut term_cd,
            Some(b"WRONG"),
        );
        assert_eq!(term_cd.get(79..81), Some(b"40".as_slice()));
        seeded.execute_toggle(
            CommToggleWireMeta {
                action: CommToggleKind::Enable,
                endpoint: CommEndpointKind::InputTerminal,
                cd_dir: CommCdDirKind::Input,
                dest_occurs: 1,
            },
            &mut term_cd,
            Some(b"INPUTKEY1"),
        );
        assert_eq!(term_cd.get(79..81), Some(b"00".as_slice()));

        term_cd
            .get_mut(62..67)
            .unwrap_or(&mut [])
            .copy_from_slice(b"TERM9");
        seeded.execute_toggle(
            CommToggleWireMeta {
                action: CommToggleKind::Enable,
                endpoint: CommEndpointKind::InputTerminal,
                cd_dir: CommCdDirKind::Input,
                dest_occurs: 1,
            },
            &mut term_cd,
            None,
        );
        assert_eq!(term_cd.get(79..81), Some(b"21".as_slice()));
    }
    core::hint::black_box(Ok(()))
}

/// Covers cataloged output destination validation and password verification in `comm.rs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cover_comm_cataloged_output_and_adhoc_toggles() -> Result<()> {
    let mut cat = McsRouterState::new();
    cat.ensure_seeded(Some("NIST85:CM101M"));
    let mut out_cd = make_output_cd(b"0002", b"0000", &[b"OUTPUTQUEUE1", b"UNKNOWNDEST"]);
    let out_meta = CommToggleWireMeta {
        action: CommToggleKind::Disable,
        endpoint: CommEndpointKind::OutputDestination,
        cd_dir: CommCdDirKind::Output,
        dest_occurs: 2,
    };
    cat.execute_toggle(out_meta, &mut out_cd, Some(b"BADKEY"));
    assert_eq!(out_cd.get(8..10), Some(b"40".as_slice()));

    let mut uncat_out = make_output_cd(b"0001", b"0000", &[b"UNCAT"]);
    cat.execute_toggle(out_meta, &mut uncat_out, Some(b"BADKEY"));
    assert_eq!(uncat_out.get(8..10), Some(b"40".as_slice()));
    cat.execute_toggle(out_meta, &mut uncat_out, Some(b"OUTPUTKEY1"));
    assert_eq!(uncat_out.get(8..10), Some(b"20".as_slice()));

    cat.execute_toggle(out_meta, &mut out_cd, Some(b"OUTPUTKEY1"));
    assert_eq!(out_cd.get(8..10), Some(b"20".as_slice()));
    assert_eq!(out_cd.get(23), Some(&b'1'));

    let mut bad_in = make_input_cd(&[b"UNKNOWNQ"]);
    cat.execute_toggle(
        CommToggleWireMeta {
            action: CommToggleKind::Enable,
            endpoint: CommEndpointKind::InputQueue,
            cd_dir: CommCdDirKind::Input,
            dest_occurs: 1,
        },
        &mut bad_in,
        None,
    );
    assert_eq!(bad_in.get(79..81), Some(b"20".as_slice()));
    core::hint::black_box(Ok(()))
}

/// Covers ad-hoc `ENABLE`/`DISABLE` for `InputQueue`, `IoTerminal`, and `OutputDestination` in `comm.rs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cover_comm_adhoc_toggle_all_branches() -> Result<()> {
    let mut mcs = McsRouterState::new();
    let in_meta = CommToggleWireMeta {
        action: CommToggleKind::Enable,
        endpoint: CommEndpointKind::InputQueue,
        cd_dir: CommCdDirKind::Input,
        dest_occurs: 1,
    };

    for invalid in [
        make_input_cd(&[]),
        make_input_cd(&[b"GARBAGE"]),
        make_input_cd(&[b"DUMMYNAME"]),
        make_input_cd(&[b"Q1", b"SUB1"]),
    ] {
        let mut cd = invalid;
        mcs.execute_toggle(in_meta, &mut cd, None);
        assert_eq!(cd.get(79..81), Some(b"20".as_slice()));
    }

    let mut q_blank_pw = make_input_cd(&[b"QBLANK"]);
    mcs.execute_toggle(in_meta, &mut q_blank_pw, Some(b"   "));
    assert_eq!(q_blank_pw.get(79..81), Some(b"00".as_slice()));

    let mut q_pw = make_input_cd(&[b"QSEC"]);
    mcs.execute_toggle(in_meta, &mut q_pw, Some(b"PW1"));
    assert_eq!(q_pw.get(79..81), Some(b"00".as_slice()));
    mcs.execute_toggle(in_meta, &mut q_pw, Some(b"WRONG"));
    assert_eq!(q_pw.get(79..81), Some(b"40".as_slice()));
    mcs.execute_toggle(in_meta, &mut q_pw, Some(b"PW1"));
    assert_eq!(q_pw.get(79..81), Some(b"00".as_slice()));

    let io_term_meta = CommToggleWireMeta {
        action: CommToggleKind::Enable,
        endpoint: CommEndpointKind::IoTerminal,
        cd_dir: CommCdDirKind::Io,
        dest_occurs: 1,
    };
    for bad_t in [b"".as_slice(), b"GARBAGE".as_slice()] {
        let mut io_cd = make_io_cd(bad_t, b"0000");
        mcs.execute_toggle(io_term_meta, &mut io_cd, None);
        assert_eq!(io_cd.get(31..33), Some(b"21".as_slice()));
    }
    let mut good_io = make_io_cd(b"IOTERM1", b"0000");
    mcs.execute_toggle(io_term_meta, &mut good_io, None);
    assert_eq!(good_io.get(31..33), Some(b"00".as_slice()));

    let out_meta = CommToggleWireMeta {
        action: CommToggleKind::Disable,
        endpoint: CommEndpointKind::OutputDestination,
        cd_dir: CommCdDirKind::Output,
        dest_occurs: 3,
    };
    let mut out_zero = make_output_cd(b"0000", b"0000", &[b"D1"]);
    mcs.execute_toggle(out_meta, &mut out_zero, None);
    assert_eq!(out_zero.get(8..10), Some(b"30".as_slice()));

    let mut out_over = make_output_cd(b"0004", b"0000", &[b"D1"]);
    mcs.execute_toggle(out_meta, &mut out_over, None);
    assert_eq!(out_over.get(8..10), Some(b"30".as_slice()));

    let mut out_mix = make_output_cd(b"0003", b"0000", &[b"D1", b"GARBAGE", b"DUMMYNAME"]);
    mcs.execute_toggle(out_meta, &mut out_mix, Some(b"   "));
    assert_eq!(out_mix.get(8..10), Some(b"20".as_slice()));

    let mut out_empty_dest = make_output_cd(b"000\xF1", b"0000", &[b""]);
    mcs.execute_toggle(out_meta, &mut out_empty_dest, None);
    assert_eq!(out_empty_dest.get(8..10), Some(b"20".as_slice()));
    core::hint::black_box(Ok(()))
}

/// Covers `execute_send` across `Output` and `Io` `CD`s, error statuses, disabled queues, and short buffers.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cover_comm_send_output_and_io_all_branches() -> Result<()> {
    let mut mcs = McsRouterState::new();
    let stamp = (*b"260615", *b"12000000");
    let present_out = CommSendWireMeta {
        cd_dir: CommCdDirKind::Output,
        payload: CommSendPayloadPresence::Present,
        ind_mode: CommSendIndWireMode::StaticCode,
        dest_occurs: 2,
    };
    let omitted_out = CommSendWireMeta {
        payload: CommSendPayloadPresence::Omitted,
        ..present_out
    };

    let mut cd = make_output_cd(b"0001", b"0003", &[b"DEST1"]);
    mcs.execute_send(present_out, &mut cd, Some(b"ABC"), 99, stamp);
    assert_eq!(cd.get(8..10), Some(b"60".as_slice()));

    let mut short_out = *b"0000000000";
    mcs.execute_send(present_out, &mut short_out, Some(b"A"), 2, stamp);
    assert_eq!(short_out.get(8..10), Some(b"30".as_slice()));

    let mut over_cnt = make_output_cd(b"0003", b"0001", &[b"DEST1"]);
    mcs.execute_send(present_out, &mut over_cnt, Some(b"A"), 2, stamp);
    assert_eq!(over_cnt.get(8..10), Some(b"30".as_slice()));

    let mut over_len = make_output_cd(b"0001", b"0005", &[b"DEST1"]);
    mcs.execute_send(present_out, &mut over_len, Some(b"AB"), 2, stamp);
    assert_eq!(over_len.get(8..10), Some(b"50".as_slice()));

    let mut zero_len = make_output_cd(b"0001", b"0000", &[b"DEST1"]);
    mcs.execute_send(present_out, &mut zero_len, Some(b"AB"), 2, stamp);
    assert_eq!(zero_len.get(8..10), Some(b"60".as_slice()));

    let mut omit_nz = make_output_cd(b"0001", b"0002", &[b"DEST1"]);
    mcs.execute_send(omitted_out, &mut omit_nz, None, 2, stamp);
    assert_eq!(omit_nz.get(8..10), Some(b"60".as_slice()));

    let mut omit_k0 = make_output_cd(b"0001", b"0000", &[b"DEST1"]);
    mcs.execute_send(omitted_out, &mut omit_k0, None, 0, stamp);
    assert_eq!(omit_k0.get(8..10), Some(b"60".as_slice()));
    mcs.execute_send(omitted_out, &mut omit_k0, None, 3, stamp);
    assert_eq!(omit_k0.get(8..10), Some(b"00".as_slice()));
    mcs.execute_send(present_out, &mut omit_k0, None, 3, stamp);
    assert_eq!(omit_k0.get(8..10), Some(b"00".as_slice()));

    let mut dis_cd = make_output_cd(b"0001", b"0000", &[b"DEST1"]);
    mcs.execute_toggle(
        CommToggleWireMeta {
            action: CommToggleKind::Disable,
            endpoint: CommEndpointKind::OutputDestination,
            cd_dir: CommCdDirKind::Output,
            dest_occurs: 1,
        },
        &mut dis_cd,
        None,
    );
    let mut send_dis = make_output_cd(b"0001", b"0002", &[b"DEST1"]);
    mcs.execute_send(present_out, &mut send_dis, Some(b"HI"), 0, stamp);
    assert_eq!(send_dis.get(8..10), Some(b"10".as_slice()));

    let mut send_unk = make_output_cd(b"0001", b"0002", &[b"GARBAGE"]);
    mcs.execute_send(present_out, &mut send_unk, Some(b"HI"), 1, stamp);
    assert_eq!(send_unk.get(8..10), Some(b"20".as_slice()));
    core::hint::black_box(Ok(()))
}

/// Covers `execute_io_send`, `execute_receive`, `execute_io_receive`, `execute_purge`, and `execute_message_count`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cover_comm_io_send_receive_purge_and_message_count() -> Result<()> {
    let mut mcs = McsRouterState::new();
    let stamp = (*b"260615", *b"12000000");
    let io_send = CommSendWireMeta {
        cd_dir: CommCdDirKind::Io,
        payload: CommSendPayloadPresence::Present,
        ind_mode: CommSendIndWireMode::StaticCode,
        dest_occurs: 1,
    };

    for bad_t in [b"".as_slice(), b"GARBAGE".as_slice()] {
        let mut cd = make_io_cd(bad_t, b"0001");
        mcs.execute_send(io_send, &mut cd, Some(b"A"), 2, stamp);
        assert_eq!(cd.get(31..33), Some(b"20".as_slice()));
    }
    let mut io_over = make_io_cd(b"T1", b"0005");
    mcs.execute_send(io_send, &mut io_over, Some(b"AB"), 2, stamp);
    assert_eq!(io_over.get(31..33), Some(b"50".as_slice()));

    let mut io_zero = make_io_cd(b"T1", b"0000");
    mcs.execute_send(io_send, &mut io_zero, Some(b"AB"), 2, stamp);
    assert_eq!(io_zero.get(31..33), Some(b"60".as_slice()));
    mcs.execute_send(io_send, &mut io_zero, None, 0, stamp);
    assert_eq!(io_zero.get(31..33), Some(b"60".as_slice()));
    mcs.execute_send(io_send, &mut io_zero, None, 2, stamp);
    assert_eq!(io_zero.get(31..33), Some(b"00".as_slice()));

    let mut io_nz_none = make_io_cd(b"T1", b"0002");
    mcs.execute_send(io_send, &mut io_nz_none, None, 2, stamp);
    assert_eq!(io_nz_none.get(31..33), Some(b"60".as_slice()));

    let mut io_ok = make_io_cd(b"T1", b"0004");
    mcs.execute_send(io_send, &mut io_ok, Some(b"PING"), 2, stamp);
    assert_eq!(io_ok.get(31..33), Some(b"00".as_slice()));

    let io_rcv = CommReceiveWireMeta {
        cd_dir: CommCdDirKind::Io,
        is_initial: false,
        unit: CommReceiveUnitKind::Message,
    };
    let mut into = [0_u8; 8];
    for bad_t in [b"".as_slice(), b"GARBAGE".as_slice()] {
        let mut cd = make_io_cd(bad_t, b"0000");
        assert_eq!(
            mcs.execute_receive(io_rcv, &mut cd, &mut into),
            CommReceiveOutcome::StatusError
        );
    }
    let mut miss_io = make_io_cd(b"NO_SUCH_T", b"0000");
    assert_eq!(
        mcs.execute_receive(io_rcv, &mut miss_io, &mut into),
        CommReceiveOutcome::NoDataAvailable
    );

    let mut t1_cd = make_io_cd(b"T1", b"0000");
    assert_eq!(
        mcs.execute_receive(io_rcv, &mut t1_cd, &mut into),
        CommReceiveOutcome::DeliveredData
    );
    let mut short_io_cd = [b' '; 26];
    short_io_cd
        .get_mut(14..16)
        .unwrap_or(&mut [])
        .copy_from_slice(b"T1");
    assert_eq!(
        mcs.execute_receive(io_rcv, &mut short_io_cd, &mut into),
        CommReceiveOutcome::DeliveredData
    );
    assert_eq!(
        mcs.execute_receive(io_rcv, &mut t1_cd, &mut into),
        CommReceiveOutcome::NoDataAvailable
    );
    core::hint::black_box(Ok(()))
}

/// Covers multi-segment coalescing, short-buffer slicing, `FOR INITIAL`, `PURGE`, and `MESSAGE COUNT`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cover_comm_initial_receive_coalesce_purge_and_count() -> Result<()> {
    let mut mcs = McsRouterState::new();
    let stamp = (*b"260615", *b"12000000");
    let init_rcv = CommReceiveWireMeta {
        cd_dir: CommCdDirKind::Input,
        is_initial: true,
        unit: CommReceiveUnitKind::Message,
    };
    let mut into_small = [0_u8; 3];
    let mut blank_cd = make_input_cd(&[]);
    assert_eq!(
        mcs.execute_receive(init_rcv, &mut blank_cd, &mut into_small),
        CommReceiveOutcome::StatusError
    );
    let mut blank_cnt = make_input_cd(&[]);
    mcs.execute_message_count(true, &mut blank_cnt);
    assert_eq!(blank_cnt.get(79..81), Some(b"20".as_slice()));

    let q_empty = [
        String::from("AA"),
        String::from("S1"),
        String::new(),
        String::new(),
    ];
    let q_ready = [
        String::from("AA"),
        String::from("S2"),
        String::new(),
        String::new(),
    ];
    mcs.enqueue_raw_segment(q_empty, "SRC0", b"PART", b'0', stamp);
    assert_eq!(
        mcs.execute_receive(init_rcv, &mut make_input_cd(&[]), &mut into_small),
        CommReceiveOutcome::NoDataAvailable
    );
    assert_eq!(
        mcs.execute_receive(
            CommReceiveWireMeta {
                is_initial: false,
                ..init_rcv
            },
            &mut make_input_cd(&[b"NO_SUCH_Q"]),
            &mut into_small,
        ),
        CommReceiveOutcome::NoDataAvailable
    );

    mcs.enqueue_raw_segment(q_ready.clone(), "SRC1", b"AB", b'1', stamp);
    mcs.enqueue_raw_segment(q_ready.clone(), "SRC2", b"CD", b'1', stamp);
    mcs.enqueue_raw_segment(q_ready, "SRC3", b"EF", b'2', stamp);

    let mut cnt_blank = make_input_cd(&[]);
    mcs.execute_message_count(true, &mut cnt_blank);
    assert_eq!(cnt_blank.get(79..81), Some(b"00".as_slice()));
    let mut cnt_named = make_input_cd(&[b"AA"]);
    mcs.execute_message_count(true, &mut cnt_named);
    assert_eq!(cnt_named.get(81..87), Some(b"000001".as_slice()));

    let mut short_20 = [b' '; 20];
    assert_eq!(
        mcs.execute_receive(init_rcv, &mut short_20, &mut into_small),
        CommReceiveOutcome::DeliveredData
    );
    assert_eq!(&into_small, b"ABC");

    let mut into_rest = [0_u8; 8];
    let mut short_48 = [b' '; 48];
    short_48
        .get_mut(0..2)
        .unwrap_or(&mut [])
        .copy_from_slice(b"AA");
    let seg_rcv = CommReceiveWireMeta {
        unit: CommReceiveUnitKind::Segment,
        ..init_rcv
    };
    assert_eq!(
        mcs.execute_receive(seg_rcv, &mut short_48, &mut into_rest),
        CommReceiveOutcome::DeliveredData
    );
    assert_eq!(into_rest.get(..3), Some(b"DEF".as_slice()));
    core::hint::black_box(Ok(()))
}

/// Covers `PURGE` and `ACCEPT ... MESSAGE COUNT` non-matching queue filters and error paths in `comm.rs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cover_comm_purge_and_message_count_variants() -> Result<()> {
    let mut mcs = McsRouterState::new();
    let stamp = (*b"260615", *b"12000000");
    mcs.enqueue_raw_segment(
        [
            String::from("AA"),
            String::new(),
            String::new(),
            String::new(),
        ],
        "S",
        b"X",
        b'2',
        stamp,
    );
    mcs.enqueue_raw_segment(
        [
            String::from("BB"),
            String::new(),
            String::new(),
            String::new(),
        ],
        "S",
        b"Y",
        b'0',
        stamp,
    );

    let mut cnt_aa = make_input_cd(&[b"AA"]);
    mcs.execute_message_count(false, &mut cnt_aa);
    assert_eq!(cnt_aa.get(81..87), Some(b"000001".as_slice()));
    let mut into_one = [0_u8; 4];
    let full_rcv = CommReceiveWireMeta {
        cd_dir: CommCdDirKind::Input,
        unit: CommReceiveUnitKind::Message,
        is_initial: false,
    };
    assert_eq!(
        mcs.execute_receive(full_rcv, &mut cnt_aa, &mut into_one),
        CommReceiveOutcome::DeliveredData
    );
    assert_eq!(cnt_aa.get(78), Some(&b'2'));

    let mut cnt_bad = make_input_cd(&[b"GARBAGE"]);
    mcs.execute_message_count(false, &mut cnt_bad);
    assert_eq!(cnt_bad.get(79..81), Some(b"20".as_slice()));

    let mut out_p = make_output_cd(b"0002", b"0000", &[b"BB", b"NONE"]);
    mcs.execute_purge(CommCdDirKind::Output, 2, &mut out_p);
    mcs.execute_purge(CommCdDirKind::Input, 1, &mut make_input_cd(&[b"AA"]));
    mcs.execute_purge(CommCdDirKind::Io, 1, &mut make_io_cd(b"BB", b"0000"));
    mcs.execute_purge(CommCdDirKind::Io, 1, &mut make_io_cd(b"NONE", b"0000"));
    core::hint::black_box(Ok(()))
}
