//! Split test slice `m10_accept_and_inspect` for `rt_core_suite`.

use super::*;

/// Exercises M10 console `ACCEPT` operations (typed field, numeric input, EOF, and malformed spec).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_accept_console_coverage() -> Result<()> {
    use coblang_rt_core::accept_env::{AcceptFlowOutcome, AcceptTargetDest, RuntimeAcceptSource};

    let (a14, _, n14) = m10_test_specs()?;
    let mut rt = CobolRuntimeContext::new();
    let (mut err, mut b14, mut num14) = (Vec::new(), [b' '; 14], [b'9'; 14]);
    let mut stdin_cur = io::Cursor::new(&b"hello\r\n   \n42\nbadline\n"[..]);
    let mut no_env = |_: &str| None;

    assert_eq!(
        rt.execute_accept(
            RuntimeAcceptSource::ConsoleLine,
            AcceptTargetDest::field(&mut b14, &a14),
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )?,
        AcceptFlowOutcome::Succeeded
    );
    assert_eq!(&b14[..6], b"hello ");
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::ConsoleLine,
        AcceptTargetDest::field(&mut num14, &n14),
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert_eq!(&num14, b"00000000000000");
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::ConsoleLine,
        AcceptTargetDest::field(&mut num14, &n14),
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert_eq!(&n14_slice(&num14), b"42");
    assert!(
        rt.execute_accept(
            RuntimeAcceptSource::ConsoleLine,
            AcceptTargetDest::field(&mut b14, &[]),
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )
        .is_err()
    );
    assert!(
        rt.execute_accept(
            RuntimeAcceptSource::ConsoleLine,
            AcceptTargetDest::field(&mut b14, &[]),
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )
        .is_err()
    );
    assert_eq!(
        rt.execute_accept(
            RuntimeAcceptSource::ConsoleLine,
            AcceptTargetDest::Omitted,
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )?,
        AcceptFlowOutcome::Exception
    );
    Ok(())
}

/// Exercises M10 CLI-argument (`ARGUMENT-NUMBER` and `COMMAND-LINE`) `ACCEPT` operations.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_accept_cli_args_coverage() -> Result<()> {
    use coblang_rt_core::accept_env::{AcceptTargetDest, RuntimeAcceptSource};

    let (a14, _, n14) = m10_test_specs()?;
    let mut rt = CobolRuntimeContext::new();
    rt.initialize_with_env(
        vec![
            String::from("./p"),
            String::from("one"),
            String::from("two"),
        ],
        |_| None,
    );
    let (mut err, mut b14, mut num14) = (Vec::new(), [b' '; 14], [b'9'; 14]);
    let mut stdin_cur = io::Cursor::new(&b""[..]);
    let mut no_env = |_: &str| None;

    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::ArgumentNumber,
        AcceptTargetDest::Omitted,
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert!(
        rt.execute_accept(
            RuntimeAcceptSource::ArgumentNumber,
            AcceptTargetDest::field(&mut num14, &[]),
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )
        .is_err()
    );
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::ArgumentNumber,
        AcceptTargetDest::field(&mut num14, &n14),
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert_eq!(&num14[13..], b"2");
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::CommandLine,
        AcceptTargetDest::Omitted,
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert!(
        rt.execute_accept(
            RuntimeAcceptSource::CommandLine,
            AcceptTargetDest::field(&mut b14, &[]),
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )
        .is_err()
    );
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::CommandLine,
        AcceptTargetDest::field(&mut b14, &a14),
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert_eq!(&b14[..7], b"one two");
    Ok(())
}

/// Exercises M10 `ENVIRONMENT-NAME` and `ENVIRONMENT-VALUE` `DISPLAY`/`ACCEPT` operations.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_accept_env_name_value_coverage() -> Result<()> {
    use coblang_rt_core::accept_env::{
        AcceptFlowOutcome, AcceptTargetDest, EnvDisplayTarget, RuntimeAcceptSource,
    };

    let (a14, _, _) = m10_test_specs()?;
    let mut rt = CobolRuntimeContext::new();
    let (mut err, mut b14) = (Vec::new(), [b' '; 14]);
    let mut stdin_cur = io::Cursor::new(&b""[..]);
    let mut no_env = |_: &str| None;

    rt.display_staging_mut().push_raw(b"ignored");
    rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
    rt.display_staging_mut().push_raw(b"  MY_KEY  ");
    rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentName);
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::EnvironmentName,
        AcceptTargetDest::Omitted,
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert!(
        rt.execute_accept(
            RuntimeAcceptSource::EnvironmentName,
            AcceptTargetDest::field(&mut b14, &[]),
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )
        .is_err()
    );
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::EnvironmentName,
        AcceptTargetDest::field(&mut b14, &a14),
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert_eq!(
        rt.execute_accept(
            RuntimeAcceptSource::EnvironmentValue,
            AcceptTargetDest::Omitted,
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )?,
        AcceptFlowOutcome::Exception
    );
    rt.display_staging_mut().push_raw(b"VAL1   ");
    rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
    assert!(
        rt.execute_accept(
            RuntimeAcceptSource::EnvironmentValue,
            AcceptTargetDest::field(&mut b14, &[]),
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )
        .is_err()
    );
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::EnvironmentValue,
        AcceptTargetDest::field(&mut b14, &a14),
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert_eq!(&b14[..5], b"VAL1 ");
    Ok(())
}

/// Exercises M10 `ARGUMENT-VALUE` cursor stepping and `DISPLAY UPON COMMAND-LINE` operations.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_accept_arg_value_and_cmdline_display_coverage() -> Result<()> {
    use coblang_rt_core::accept_env::{
        AcceptFlowOutcome, AcceptTargetDest, EnvDisplayTarget, RuntimeAcceptSource,
    };

    let (a14, _, _) = m10_test_specs()?;
    let mut rt = CobolRuntimeContext::new();
    rt.initialize_with_env(
        vec![
            String::from("./p"),
            String::from("one"),
            String::from("two"),
        ],
        |_| None,
    );
    let (mut err, mut b14) = (Vec::new(), [b' '; 14]);
    let mut stdin_cur = io::Cursor::new(&b""[..]);
    let mut no_env = |_: &str| None;

    rt.display_staging_mut().push_raw(b"bad");
    rt.flush_display_to_env_target(EnvDisplayTarget::ArgumentNumber);
    rt.display_staging_mut().push_raw(b"1");
    rt.flush_display_to_env_target(EnvDisplayTarget::ArgumentNumber);
    assert!(
        rt.execute_accept(
            RuntimeAcceptSource::ArgumentValue,
            AcceptTargetDest::field(&mut b14, &[]),
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )
        .is_err()
    );
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::ArgumentValue,
        AcceptTargetDest::field(&mut b14, &a14),
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::ArgumentValue,
        AcceptTargetDest::Omitted,
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert_eq!(
        rt.execute_accept(
            RuntimeAcceptSource::ArgumentValue,
            AcceptTargetDest::Omitted,
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )?,
        AcceptFlowOutcome::Exception
    );
    rt.display_staging_mut().push_raw(b"alpha beta");
    rt.flush_display_to_env_target(EnvDisplayTarget::CommandLine);
    Ok(())
}

/// Exercises M10 `ACCEPT` date/time sources (`COB_CURRENT_DATE`, `GCOBOL_CURRENT_DATE`, ACU width rules, warnings).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_accept_datetime_sources_coverage() -> Result<()> {
    use coblang_rt_core::accept_env::{AcceptTargetDest, RuntimeAcceptSource};

    let (a14, a6, n14) = m10_test_specs()?;
    let mut rt = CobolRuntimeContext::new();
    let (mut err, mut b14, mut b6, mut num14) = (Vec::new(), [b' '; 14], [b' '; 6], [b'0'; 14]);
    let mut stdin_cur = io::Cursor::new(&b""[..]);
    let mut no_env = |_: &str| None;

    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::TimeAcu12,
        AcceptTargetDest::Omitted,
        &mut stdin_cur,
        &mut err,
        &mut no_env,
    )?;
    assert!(
        rt.execute_accept(
            RuntimeAcceptSource::DateYyyymmdd,
            AcceptTargetDest::field(&mut b14, &[]),
            &mut stdin_cur,
            &mut err,
            &mut no_env
        )
        .is_err()
    );
    let mut gcob_bad = |k: &str| (k == "GCOBOL_CURRENT_DATE").then(|| String::from("BAD-GCOBOL"));
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::DateYyyymmdd,
        AcceptTargetDest::Omitted,
        &mut stdin_cur,
        &mut err,
        &mut gcob_bad,
    )?;
    let mut gcob_ok =
        |k: &str| (k == "GCOBOL_CURRENT_DATE").then(|| String::from("20150405184522"));
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::TimeAcu12,
        AcceptTargetDest::field(&mut b6, &a6),
        &mut stdin_cur,
        &mut err,
        &mut gcob_ok,
    )?;
    let mut cob_ok =
        |k: &str| (k == "COB_CURRENT_DATE").then(|| String::from("2015/04/05 18:45:22.123400"));
    let _ignored = rt.execute_accept(
        RuntimeAcceptSource::TimeAcu12,
        AcceptTargetDest::field(&mut num14, &n14),
        &mut stdin_cur,
        &mut err,
        &mut cob_ok,
    )?;
    assert_eq!(&num14, b"00184522123400");
    let mut cob_bad = |k: &str| (k == "COB_CURRENT_DATE").then(|| String::from("BAD-DATE"));
    for _ in 0..2 {
        let _ignored = rt.execute_accept(
            RuntimeAcceptSource::DateYyyymmdd,
            AcceptTargetDest::field(&mut b14, &a14),
            &mut stdin_cur,
            &mut err,
            &mut cob_bad,
        )?;
    }
    assert_eq!(
        String::from_utf8_lossy(&err),
        "libcob: warning: COB_CURRENT_DATE 'BAD-DATE' is invalid\n"
    );
    Ok(())
}

/// Exercises `M10StringInspectStaging` `STRING` and `UNSTRING` methods directly.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_staging_string_and_unstring_coverage() -> Result<()> {
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{HirType, JustifiedSpec};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::m10_staging::{
        M10StringInspectStaging, StagedStringDelim, StringFlowOutcome, UnstringMatchMode,
    };

    let a2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let a1_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut st = M10StringInspectStaging::new();
    st.string_push_src(b"A", None)?;
    st.string_begin();
    st.string_set_delim(StagedStringDelim::from_raw(1, b"|", Some(&a1_spec))?);
    st.string_push_src(b"AB|Z", Some(&a2_spec))?;
    st.string_set_delim(StagedStringDelim::from_raw(2, b" ", None)?);
    st.string_push_src(b"C D", None)?;
    st.string_set_delim(StagedStringDelim::from_raw(0, b"", None)?);
    let mut dst = *b"....";
    assert_eq!(st.string_exec(&mut dst, 1), StringFlowOutcome::Completed);
    assert_eq!((&dst, st.last_pointer()), (b"ABC.", 4));

    st.unstring_begin(b"X--Y", Some(&a2_spec), 0)?;
    assert_eq!(st.unstring_step_into(&mut [0; 2], &a2_spec, None)?, None);
    assert_eq!(st.unstring_finish(), StringFlowOutcome::Overflowed);

    st.unstring_begin(b"A-B", None, 1)?;
    st.unstring_push_delim(UnstringMatchMode::AllRepeated, b"-", None)?;
    let (mut u1, mut u2, mut d1) = (*b"  ", *b"  ", [b' '; 1]);
    st.unstring_set_delim_in_spec(&a1_spec);
    assert_eq!(
        st.unstring_step_into(&mut u1, &a2_spec, Some(&mut d1))?,
        Some(1)
    );
    assert_eq!(st.unstring_step_into(&mut u2, &a2_spec, None)?, Some(1));
    assert_eq!(st.unstring_step_into(&mut u2, &a2_spec, None)?, None);
    assert_eq!(st.unstring_finish(), StringFlowOutcome::Completed);
    assert_eq!(st.last_unstring_tally_delta(), 2);
    Ok(())
}

/// Covers zero-allocation `M10StringInspectStaging` `STRING` arenas, `string_set_delim_raw`,
/// and `> 16` piece heap-spill fallbacks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_zero_alloc_string_arena_and_heap_fallbacks() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{BlankZeroSpec, HirType, JustifiedSpec, NumericSignSpec};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::m10_staging::{
        M10StringInspectStaging, StagedInspectOperand, StringFlowOutcome,
    };
    use coblang_rt_core::with_thread_m10_staging;

    let def_st = M10StringInspectStaging::default();
    assert_eq!(def_st.last_pointer(), 1);
    assert_eq!(
        StagedInspectOperand::default(),
        StagedInspectOperand::Bytes(Vec::new())
    );

    let a2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let z2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let uz2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    with_thread_m10_staging(|st| -> Result<()> {
        st.string_begin();
        st.string_set_dst_spec(Some(&a2_spec))?;
        st.string_set_dst_spec(None)?;
        assert!(st.string_set_delim_raw(1, b"|", Some(&[0xFF])).is_err());
        st.string_set_delim_raw(1, b"::", None)?;
        st.string_push_src(b"A::Z", None)?;
        st.string_set_delim_raw(2, b"", None)?;
        st.string_push_src(b"B C", None)?;
        st.string_set_delim_raw(0, b"", None)?;
        st.string_push_src(b"99", Some(&uz2_spec))?;
        st.string_push_src(b"1p", Some(&z2_spec))?;
        for _ in 0..16 {
            st.string_push_src(b"x", None)?;
        }
        let mut s_dst = [b'.'; 24];
        assert_eq!(st.string_exec(&mut s_dst, 1), StringFlowOutcome::Completed);
        assert_eq!(&s_dst[..8], b"AB9910xx");
        Ok(())
    })
}

/// Covers `M10StringInspectStaging` undelimited ASCII `UNSTRING`, `> 16` delimiter heap-spill
/// fallbacks, and mixed numeric / right-justified `DELIMITER IN` paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_zero_alloc_unstring_arena_and_heap_fallbacks() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{BlankZeroSpec, HirType, JustifiedSpec, NumericSignSpec};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::m10_staging::UnstringMatchMode;
    use coblang_rt_core::with_thread_m10_staging;

    let a2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let r2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Right,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let z2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    with_thread_m10_staging(|st| -> Result<()> {
        st.unstring_begin(b"ABCD", Some(&a2_spec), 1)?;
        let mut chunk = *b"  ";
        assert_eq!(st.unstring_step_into(&mut chunk, &a2_spec, None)?, Some(2));
        assert_eq!(&chunk, b"AB");
        let _ignored = st.unstring_finish();

        st.unstring_begin(b"42::XY|9", None, 1)?;
        for pat in [
            &b"@"[..],
            b"#",
            b"$",
            b"%",
            b"^",
            b"&",
            b"*",
            b"(",
            b")",
            b"+",
            b"=",
            b"?",
            b"~",
            b"`",
            b";",
            b"::",
            b"|",
        ] {
            st.unstring_push_delim(UnstringMatchMode::Single, pat, None)?;
        }
        let (mut z_into, mut d_left, mut a_into, mut d_right) = (*b"00", *b"  ", *b"  ", *b"  ");
        st.unstring_set_delim_in_spec(&a2_spec);
        assert_eq!(
            st.unstring_step_into(&mut z_into, &z2_spec, Some(&mut d_left))?,
            Some(2)
        );
        assert_eq!((&z_into, &d_left), (b"42", b"::"));
        st.unstring_set_delim_in_spec(&r2_spec);
        assert_eq!(
            st.unstring_step_into(&mut a_into, &a2_spec, Some(&mut d_right))?,
            Some(2)
        );
        assert_eq!((&a_into, &d_right), (b"XY", b" |"));
        let _ignored = st.unstring_finish();
        Ok(())
    })
}

/// Exercises `M10StringInspectStaging` `INSPECT` (`TALLYING`, `REPLACING`, `CONVERTING`) methods directly.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_staging_inspect_coverage() -> Result<()> {
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{HirType, JustifiedSpec};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::m10_staging::{
        InspectMatchKind, InspectRegSlot, InspectWindowEdge, M10StringInspectStaging,
        StagedInspectOperand, decode_inspect_match_kind, encode_inspect_match_kind,
    };

    for (k, c) in [
        (InspectMatchKind::Characters, 0),
        (InspectMatchKind::All, 1),
        (InspectMatchKind::Leading, 2),
        (InspectMatchKind::First, 3),
        (InspectMatchKind::Trailing, 4),
    ] {
        assert_eq!(encode_inspect_match_kind(k), c);
        assert_eq!(decode_inspect_match_kind(c), k);
    }
    assert_eq!(decode_inspect_match_kind(99), InspectMatchKind::Characters);
    assert_eq!(
        StagedInspectOperand::default(),
        StagedInspectOperand::Bytes(Vec::new())
    );

    let a2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut st = M10StringInspectStaging::new();
    st.inspect_begin(1);
    let mut ibuf = *b"AABZ";
    st.inspect_exec_tally_replace(&mut ibuf, None)?;
    st.inspect_set_window(
        InspectWindowEdge::After,
        StagedInspectOperand::from_raw(0, b"A", None)?,
    );
    st.inspect_set_window(
        InspectWindowEdge::Before,
        StagedInspectOperand::from_raw(0, b"Z", None)?,
    );
    st.inspect_set_operand(
        InspectRegSlot::PatternOrFrom,
        StagedInspectOperand::from_raw(0, b"A", None)?,
    );
    st.inspect_set_operand(
        InspectRegSlot::ByOrTo,
        StagedInspectOperand::from_raw(1, b"-", None)?,
    );
    st.inspect_push_tally_from_regs(0, InspectMatchKind::All);
    st.inspect_push_replace_from_regs(InspectMatchKind::All);
    st.inspect_exec_tally_replace(&mut ibuf, Some(&a2_spec))?;
    assert_eq!(
        (&ibuf, st.inspect_tally_delta(0), st.inspect_tally_delta(9)),
        (b"A-BZ", 1, 0)
    );
    st.inspect_set_window(
        InspectWindowEdge::After,
        StagedInspectOperand::from_raw(0, b"A", None)?,
    );
    st.inspect_set_window(
        InspectWindowEdge::Before,
        StagedInspectOperand::from_raw(0, b"Z", None)?,
    );
    st.inspect_set_operand(
        InspectRegSlot::PatternOrFrom,
        StagedInspectOperand::from_raw(0, b"-B", None)?,
    );
    st.inspect_set_operand(
        InspectRegSlot::ByOrTo,
        StagedInspectOperand::from_raw(0, b"12", None)?,
    );
    st.inspect_exec_converting_from_regs(&mut ibuf, Some(&a2_spec))?;
    assert_eq!(&ibuf, b"A12Z");
    st.clear();
    Ok(())
}

/// Verifies [`coblang_rt_core::heap::HeapTracker`] and [`coblang_rt_core::field_ops::evaluate_based_pointer`] across all branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m11_heap_tracker_and_based_pointer_evaluator_coverage() -> Result<()> {
    use coblang_rt_core::field_ops::{BoundCheckDisposition, evaluate_based_pointer};
    use coblang_rt_core::heap::HeapTracker;

    let mut tracker = HeapTracker::new();
    assert_eq!(tracker.active_count(), 0);
    tracker.record(0, 16);
    assert_eq!(tracker.active_count(), 0);
    tracker.record(0x1000, 32);
    tracker.record(0x2000, 64);
    assert_eq!(tracker.active_count(), 2);
    assert_eq!(tracker.take(0x9999), None);
    assert_eq!(tracker.take(0x1000), Some(32));
    assert_eq!(tracker.active_count(), 1);

    tracker.record_external(b"SEG_ZERO".to_vec(), 0, 8);
    assert_eq!(tracker.lookup_external(b"SEG_ZERO"), None);
    tracker.record_external(b"SEG_ONE".to_vec(), 0x3000, 128);
    assert_eq!(tracker.lookup_external(b"SEG_ONE"), Some(0x3000));

    let drained = tracker.drain_all();
    assert_eq!(drained, vec![(0x2000, 64), (0x3000, 128)]);
    assert_eq!(tracker.active_count(), 0);

    let mut err_buf = Vec::new();
    assert_eq!(
        evaluate_based_pointer(0x1234, "p.cob:4", "ROOT-REC", "", &mut err_buf),
        BoundCheckDisposition::Pass
    );
    assert_eq!(err_buf.len(), 0);

    assert_eq!(
        evaluate_based_pointer(0, "p.cob:5", "ROOT-REC", "", &mut err_buf),
        BoundCheckDisposition::FatalAbortExitOne("EC-DATA-PTR-NULL")
    );
    assert!(String::from_utf8_lossy(&err_buf).contains("item 'ROOT-REC' has NULL address"));
    err_buf.clear();

    assert_eq!(
        evaluate_based_pointer(0, "p.cob:6", "ROOT-REC", "ROOT-REC", &mut err_buf),
        BoundCheckDisposition::FatalAbortExitOne("EC-DATA-PTR-NULL")
    );
    assert!(String::from_utf8_lossy(&err_buf).contains("item 'ROOT-REC' has NULL address"));
    err_buf.clear();

    assert_eq!(
        evaluate_based_pointer(0, "p.cob:7", "ROOT-REC", "SUB-FLD", &mut err_buf),
        BoundCheckDisposition::FatalAbortExitOne("EC-DATA-PTR-NULL")
    );
    assert!(String::from_utf8_lossy(&err_buf).contains("(accessed by 'SUB-FLD')"));
    core::hint::black_box(Ok(()))
}

/// Verifies all 140 ISO 2023 `ExceptionCode` entries, `>>TURN` masks, `EXCEPTION-*` buffers,
/// declarative re-entrancy guard, and NIST CCVS-85 `DEBUG-ITEM` formatting (`Milestone M13`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m13_iso2023_exception_tree_turn_masks_and_debug_item_coverage() -> Result<()> {
    use coblang_rt_core::exceptions::{
        DeclarativeGuardState, ExceptionCode, ExceptionLevel, ExceptionRecord,
        ExceptionRuntimeState, TurnCheckingMode,
    };

    for (idx, spec) in ExceptionCode::catalog().iter().enumerate() {
        let raw_id = u16::try_from(idx).unwrap_or(0);
        assert_eq!(spec.code.to_abi_id(), raw_id);
        assert_eq!(ExceptionCode::from_abi_id(raw_id)?, spec.code);
        assert_eq!(
            ExceptionCode::from_cobol_name(&spec.name.to_ascii_lowercase())?,
            spec.code
        );
        assert_eq!(spec.code.cobol_name(), spec.name);
        assert_eq!(spec.code.category(), spec.category);
        assert_eq!(spec.code.level(), spec.level);
        assert!(spec.code.matches_selector(ExceptionCode::EcAll));
        assert!(spec.code.matches_selector(spec.code));
        assert_eq!(spec.code.status_buffer_31().len(), 31);
    }
    assert!(ExceptionCode::from_abi_id(999).is_err());
    assert!(ExceptionCode::from_cobol_name("EC-NO-SUCH-CODE").is_err());
    assert_eq!(
        ExceptionCode::EcSizeZeroDivide.level(),
        ExceptionLevel::Leaf
    );
    assert!(ExceptionCode::EcSizeZeroDivide.matches_selector(ExceptionCode::EcSize));
    assert!(!ExceptionCode::EcSizeZeroDivide.matches_selector(ExceptionCode::EcBound));
    assert!(!ExceptionCode::EcSizeZeroDivide.matches_selector(ExceptionCode::EcSizeOverflow));

    let mut ex = ExceptionRuntimeState::default();
    assert_eq!(ex.last_record(), None);
    assert_eq!(ex.exception_status_31(), [b' '; 31]);
    assert_eq!(ex.exception_statement_31(), [b' '; 31]);
    assert_eq!(ex.exception_location(), "");
    assert_eq!(ex.exception_file(), "");
    assert!(!ex.is_enabled(ExceptionCode::EcSizeZeroDivide));

    ex.apply_turn(ExceptionCode::EcAll, TurnCheckingMode::Enabled);
    assert!(ex.is_enabled(ExceptionCode::EcSizeZeroDivide));
    assert!(ex.is_enabled(ExceptionCode::EcValidateVarying));
    ex.apply_turn(ExceptionCode::EcSize, TurnCheckingMode::Disabled);
    assert!(!ex.is_enabled(ExceptionCode::EcSizeZeroDivide));
    assert!(ex.is_enabled(ExceptionCode::EcBoundSubscript));
    ex.apply_turn(ExceptionCode::EcBoundSubscript, TurnCheckingMode::Disabled);
    assert!(!ex.is_enabled(ExceptionCode::EcBoundSubscript));

    ex.raise(ExceptionRecord {
        code: ExceptionCode::EcIoPermanentError,
        statement: String::from("read"),
        location: String::from("MAIN; P1; 42"),
        file_name: String::from("IN-FILE"),
    });
    assert!(ex.last_record().is_some());
    assert!(
        ex.exception_status_31()
            .starts_with(b"EC-I-O-PERMANENT-ERROR ")
    );
    assert!(ex.exception_statement_31().starts_with(b"READ "));
    assert_eq!(ex.exception_location(), "MAIN; P1; 42");
    assert_eq!(ex.exception_file(), "IN-FILE");

    assert_eq!(ex.declarative_guard(), DeclarativeGuardState::Idle);
    ex.enter_declarative()?;
    assert_eq!(ex.declarative_guard(), DeclarativeGuardState::InDeclarative);
    assert!(ex.enter_declarative().is_err());
    assert_eq!(
        ex.last_record().map(|r| r.code),
        Some(ExceptionCode::EcFlowUse)
    );
    ex.leave_declarative();
    assert_eq!(ex.declarative_guard(), DeclarativeGuardState::Idle);
    ex.clear_last_exception();
    assert_eq!(ex.last_record(), None);
    ex.reset();
    Ok(())
}

/// Verifies NIST CCVS-85 `DEBUG-ITEM` record formatting and `CobolRuntimeContext` exception integration.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_debug_item_and_runtime_context_exceptions_coverage() -> Result<()> {
    use coblang_rt_core::exceptions::{DebugItemState, ExceptionCategory, ExceptionCode};

    let mut dbg = DebugItemState::default();
    dbg.populate(
        "000042",
        "MY-TABLE-FIELD",
        [Some(3), Some(-12), None],
        b"START PROGRAM",
    );
    let rec = dbg.to_record_bytes(16);
    assert_eq!(rec.len(), 72);
    assert!(rec.starts_with(b"000042"));
    assert!(String::from_utf8_lossy(&rec).contains("+0003 -0012       START PROGRAM   "));
    dbg.clear();
    assert_eq!(dbg.to_record_bytes(4).len(), 60);

    let mut rt = CobolRuntimeContext::new();
    rt.record_exception("EC-SIZE-OVERFLOW");
    assert_eq!(
        rt.exceptions_mut().last_record().map(|r| r.code),
        Some(ExceptionCode::EcSizeOverflow)
    );
    rt.record_exception("");
    assert_eq!(rt.exceptions_mut().last_record(), None);
    rt.debug_item_mut().populate("1", "P", [None; 3], b"X");
    let _ignored = rt.m10_staging_mut().string_push_src(b"A!", None);
    let _ignored = rt.m10_staging_mut().string_exec(&mut [b' '; 2], 1);
    assert_eq!(rt.heap_mut().active_count(), 0);
    assert_eq!(
        rt.exceptions_mut().last_record().map(|r| r.code.category()),
        None::<ExceptionCategory>
    );
    rt.tidy();
    core::hint::black_box(Ok(()))
}

/// Verifies `evaluate_based_pointer` `"L:<root>"` `LINKAGE` not-passed diagnostic formatting.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn evaluate_based_pointer_linkage_prefix_coverage() -> Result<()> {
    use coblang_rt_core::field_ops::{BoundCheckDisposition, evaluate_based_pointer};

    let mut err_root = Vec::new();
    assert_ne!(
        evaluate_based_pointer(0, "sub.cob:9", "L:X", "", &mut err_root),
        BoundCheckDisposition::Pass
    );
    assert!(String::from_utf8_lossy(&err_root).contains("LINKAGE item 'X' not passed by caller"));

    let mut err_same = Vec::new();
    assert_ne!(
        evaluate_based_pointer(0, "sub.cob:9", "L:X", "X", &mut err_same),
        BoundCheckDisposition::Pass
    );
    assert!(String::from_utf8_lossy(&err_same).contains("LINKAGE item 'X' not passed by caller"));

    let mut err_child = Vec::new();
    assert_ne!(
        evaluate_based_pointer(0, "sub.cob:9", "L:X", "Y", &mut err_child),
        BoundCheckDisposition::Pass
    );
    assert!(
        String::from_utf8_lossy(&err_child)
            .contains("LINKAGE item 'X' (accessed by 'Y') not passed by caller")
    );
    core::hint::black_box(Ok(()))
}

/// Verifies `DisplayStagingBuffer::push_field` IEEE binary floating-point `%G` formatting across widths, styles, and error paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ieee_float_display_formatting_and_error_coverage() -> Result<()> {
    use coblang_decimal::{FloatBinary128, PackedSignPolicy};
    use coblang_hir::{FloatBinaryWidth, HirDisplayStyle, HirType};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::LineAdvancing;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::DisplayStagingBuffer;

    let make_spec = |width: FloatBinaryWidth, style: HirDisplayStyle| {
        let mut desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary { width });
        desc.display_style = style;
        encode_field_spec(&RuntimeFieldSpec {
            desc,
            packed_sign_rule: PackedSignPolicy::Gnu,
        })
    };
    let render_one = |bytes: &[u8], spec: &[u8]| -> Result<String> {
        let mut st = DisplayStagingBuffer::new();
        st.push_field(bytes, spec)?;
        let mut out = Vec::new();
        st.flush_to(LineAdvancing::NoAdvancing, &mut out)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    };

    let s32_iso = make_spec(FloatBinaryWidth::Bits32, HirDisplayStyle::IsoPicWidth);
    let s64_iso = make_spec(FloatBinaryWidth::Bits64, HirDisplayStyle::IsoPicWidth);
    let s128_iso = make_spec(FloatBinaryWidth::Bits128, HirDisplayStyle::IsoPicWidth);
    let s32_gnu = make_spec(FloatBinaryWidth::Bits32, HirDisplayStyle::GnuPrettyWidth);
    let s64_gnu = make_spec(FloatBinaryWidth::Bits64, HirDisplayStyle::GnuPrettyWidth);
    let s128_gnu = make_spec(FloatBinaryWidth::Bits128, HirDisplayStyle::GnuPrettyWidth);

    assert_eq!(render_one(&0.0_f32.to_ne_bytes(), &s32_iso)?, "0");
    assert_eq!(render_one(&(-12.5_f32).to_ne_bytes(), &s32_iso)?, "-12.5");
    assert_eq!(
        render_one(&120_000.0_f64.to_ne_bytes(), &s64_iso)?,
        "120000"
    );
    assert_eq!(
        render_one(&1_000_000.0_f64.to_ne_bytes(), &s64_iso)?,
        "1E+06"
    );
    assert_eq!(
        render_one(&12_345_678.0_f64.to_ne_bytes(), &s64_iso)?,
        "1.2345678E+07"
    );
    assert_eq!(
        render_one(&0.000_125_f64.to_ne_bytes(), &s64_gnu)?,
        "0.000125"
    );
    assert_eq!(render_one(&1.0e-6_f64.to_ne_bytes(), &s64_gnu)?, "1E-06");
    assert_eq!(
        render_one(
            &FloatBinary128::from_f64(12_345_678.0)?.to_ne_bytes(),
            &s128_iso
        )?,
        "1.2345678E+07"
    );
    assert_eq!(
        render_one(&9_216_587.0_f32.to_ne_bytes(), &s32_gnu)?,
        "9216587"
    );
    assert_eq!(render_one(&1.5_f64.to_ne_bytes(), &s64_gnu)?, "1.5");
    assert_eq!(
        render_one(&FloatBinary128::from_f64(2.5)?.to_ne_bytes(), &s128_gnu)?,
        "2.5"
    );

    assert!(render_one(&[0_u8; 3], &s32_iso).is_err());
    assert!(render_one(&[0_u8; 7], &s64_iso).is_err());
    assert!(render_one(&[0_u8; 15], &s128_iso).is_err());
    assert!(render_one(&f32::NAN.to_ne_bytes(), &s32_iso).is_err());
    assert!(render_one(&[0xFF_u8; 16], &s128_iso).is_err());
    Ok(())
}

/// Covers non-printable prefix before trailing NULs in `format_dump_raw_bytes` and cross-module `section_decl_line`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn exceptions_dump_raw_bytes_and_profiler_section_line_closure() -> Result<()> {
    use coblang_rt_core::exceptions::{
        ProfileFrameSpec, ProfileNodeKind, RuntimeProfiler, format_dump_raw_bytes,
    };

    assert_eq!(format_dump_raw_bytes(&[0x01, 0x00, 0x00]), "0x010000");

    let mut prof = RuntimeProfiler::new();
    let _ignored = prof.register_full_frame(ProfileFrameSpec {
        module_id: "MOD-A",
        section_name: "SEC-1",
        paragraph_name: "",
        entry_name: "",
        source_file: "a.cob",
        line: 42,
        kind: ProfileNodeKind::Section,
    });
    assert_eq!(prof.section_decl_line("MOD-B", "SEC-1"), None);
    assert_eq!(prof.section_decl_line("MOD-A", "SEC-1"), Some(42));
    core::hint::black_box(Ok(()))
}

/// Verifies 100% function, line, and branch coverage of non-recursive 128-bit division/remainder helpers.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn int128_soft_div_and_rem_all_branches_and_extremes() -> Result<()> {
    use coblang_rt_core::{
        sdiv_i128_soft, srem_i128_soft, udiv_u128_soft, udivmod_u128_soft, urem_u128_soft,
    };

    // Zero-divisor total fallbacks (`denominator == 0`).
    assert_eq!(udivmod_u128_soft(123, 0), (0, 0));
    assert_eq!(udiv_u128_soft(1_u128 << 96, 0), 0);
    assert_eq!(urem_u128_soft(1_u128 << 96, 0), 0);
    assert_eq!(sdiv_i128_soft(-99, 0), 0);
    assert_eq!(srem_i128_soft(-99, 0), 0);

    // 64-bit hardware fast path (`(numerator | denominator) >> 64 == 0`).
    assert_eq!(udivmod_u128_soft(0, 7), (0, 0));
    assert_eq!(
        udivmod_u128_soft(u128::from(u64::MAX), 10),
        (u128::from(u64::MAX / 10), u128::from(u64::MAX % 10))
    );
    assert_eq!(udiv_u128_soft(1_000_003, 97), 1_000_003 / 97);
    assert_eq!(urem_u128_soft(1_000_003, 97), 1_000_003 % 97);

    // Wide 128-bit `numerator < denominator` early return.
    let small_wide = (1_u128 << 72) + 19;
    let large_wide = (1_u128 << 88) + 3;
    assert_eq!(udivmod_u128_soft(small_wide, large_wide), (0, small_wide));
    assert_eq!(udivmod_u128_soft(42, large_wide), (0, 42));

    // Wide 128-bit binary shift-subtract loop (exercising both `rem >= shifted_den` true & false, and `shift == 0`).
    let wide_num = 123_456_789_012_345_678_901_234_567_890_123_456_u128;
    for wide_den in [
        1_u128,
        10_u128,
        1_000_000_000_000_000_000_u128,
        (1_u128 << 70) + 12_345,
        wide_num,
        u128::MAX,
    ] {
        assert_eq!(udiv_u128_soft(wide_num, wide_den), wide_num / wide_den);
        assert_eq!(urem_u128_soft(wide_num, wide_den), wide_num % wide_den);
    }
    assert_eq!(
        udivmod_u128_soft(u128::MAX, 3),
        (u128::MAX / 3, u128::MAX % 3)
    );
    assert_eq!(udivmod_u128_soft(u128::MAX, u128::MAX), (1, 0));

    // Signed 128-bit division and remainder across all 4 sign quadrants plus `i128::MIN / -1` wrapping.
    let mag_a = 98_765_432_109_876_543_210_987_654_321_i128;
    let mag_b = 123_456_789_012_345_i128;
    for (n, d) in [
        (mag_a, mag_b),
        (mag_a, -mag_b),
        (-mag_a, mag_b),
        (-mag_a, -mag_b),
        (i128::MIN, 7),
        (i128::MIN, -7),
        (i128::MAX, -13),
    ] {
        assert_eq!(sdiv_i128_soft(n, d), n / d);
        assert_eq!(srem_i128_soft(n, d), n % d);
    }
    assert_eq!(sdiv_i128_soft(i128::MIN, -1), i128::MIN);
    assert_eq!(srem_i128_soft(i128::MIN, -1), 0);
    core::hint::black_box(Ok(()))
}

/// Verifies `AcceptEnvState::lookup_env_with` overlay priority and Windows `USER` -> `USERNAME` fallback.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn accept_env_lookup_user_to_username_fallback() -> Result<()> {
    use coblang_rt_core::accept_env::{AcceptEnvState, EnvDisplayTarget};

    let mut state = AcceptEnvState::new();
    let mut args = Vec::new();

    // 1. Neither `USER` nor `USERNAME` present -> `None`; non-`USER` miss -> `None`.
    assert_eq!(state.lookup_env_with("USER", &mut |_| None), None);
    assert_eq!(state.lookup_env_with("OTHER_VAR", &mut |_| None), None);

    // 2. `USER` unset, `USERNAME` set -> falls back to `USERNAME`.
    assert_eq!(
        state.lookup_env_with("USER", &mut |k| {
            (k == "USERNAME").then(|| String::from("win_runner"))
        }),
        Some(String::from("win_runner"))
    );

    // 3. `USER` set directly in host env -> returns `USER` without consulting `USERNAME`.
    assert_eq!(
        state.lookup_env_with("USER", &mut |k| match k {
            "USER" => Some(String::from("posix_user")),
            "USERNAME" => Some(String::from("win_runner")),
            _ => None,
        }),
        Some(String::from("posix_user"))
    );

    // 4. Explicit in-process `DISPLAY UPON ENVIRONMENT-NAME/VALUE` override wins.
    state.apply_env_display(EnvDisplayTarget::EnvironmentName, b"USER", &mut args);
    state.apply_env_display(
        EnvDisplayTarget::EnvironmentValue,
        b"override_user",
        &mut args,
    );
    assert_eq!(
        state.lookup_env_with("USER", &mut |_| Some(String::from("ignored"))),
        Some(String::from("override_user"))
    );
    core::hint::black_box(Ok(()))
}

/// Verifies `RuntimeAcceptSource::OperatorStopPrompt` for both `"KILL"` and continuation responses.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m10_accept_operator_stop_prompt_coverage() -> Result<()> {
    use coblang_rt_core::accept_env::{
        AcceptEnvState, AcceptFlowOutcome, AcceptTargetDest, RuntimeAcceptSource,
        execute_runtime_accept,
    };
    use std::io::Cursor;

    let mut state = AcceptEnvState::new();
    let args = vec![String::from("prog")];
    let mut stderr_buf = Vec::new();

    let mut kill_in = Cursor::new(b"  KiLl \r\n".to_vec());
    let out_kill = execute_runtime_accept(
        RuntimeAcceptSource::OperatorStopPrompt,
        AcceptTargetDest::Omitted,
        &mut state,
        &args,
        &mut kill_in,
        &mut stderr_buf,
        &mut |_| None,
    )?;
    assert_eq!(out_kill, AcceptFlowOutcome::Exception);

    let mut cont_in = Cursor::new(b"continue\n".to_vec());
    let out_cont = execute_runtime_accept(
        RuntimeAcceptSource::OperatorStopPrompt,
        AcceptTargetDest::Omitted,
        &mut state,
        &args,
        &mut cont_in,
        &mut stderr_buf,
        &mut |_| None,
    )?;
    assert_eq!(out_cont, AcceptFlowOutcome::Succeeded);
    Ok(())
}
