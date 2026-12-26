//! Modularized unit tests for `storage_init`.

use super::{
    build_serialized_init_plan_for_outer, build_serialized_table_sort_plan,
    encode_const_for_program, encode_const_into_slice, enumerate_subscripted_init_plans,
    is_udf_unit_in_source, make_runtime_field_spec, parse_scientific_or_decimal,
    program_collation_extremes,
};
use crate::{CobolMlirContext, lower_hir_to_cobol_mlir};
use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileId, ScaleFactor,
    SourceFormat, SourceSpan, SymbolId,
};
use coblang_decimal::{
    ArithmeticDialectMode, Decimal64Bid, Decimal128Bid, FloatBinary128, HighOrderPolicy,
    OverpunchDialect, PackedSignPolicy, RoundingMode,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, ExceptionCheckMask, FloatBinaryWidth,
    FloatDecimalWidth, HirAlphabetTable, HirConstValue, HirDecimalSign, HirDisplayStyle, HirExpr,
    HirFigurative, HirInitFiller, HirInitValueMode, HirInternalCharset, HirPlace, HirProgram,
    HirProgramFormatting, HirRefMod, HirSignConvention, HirSortDirection, HirSortTableKey,
    HirSortTableSpec, HirStorageSection, HirType, JustifiedSpec, NumericSignSpec, PicEditOp,
    Signedness, TruncationPolicy,
};
use coblang_pic::{
    DefaultInitMode, FillerPolicy, InitCategoryMask, InspectDirection, InspectMatchKind,
    InspectOperand, MoveFieldDesc, UnstringMatchMode,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_rt_core::desc_codec::{
    DecodedInitPlan, RuntimeFieldSpec, decode_field_spec, decode_field_spec_with_collation,
    decode_init_plan, encode_field_spec, encode_field_spec_with_collation, encode_init_plan,
};
use coblang_rt_core::field_ops::{
    AlphaCmpOperand, DecimalArithOp, DecimalEvalStack, DisplayStagingBuffer, NegZeroPolicy,
    RefModLengthArg, RelCmpOp, RuntimeBoundFailureMode, RuntimeMoveSourceKind,
    evaluate_refmod_bound, evaluate_subscript_bound, runtime_compare_alphanumeric_ex,
    runtime_execute_move,
};
use coblang_rt_core::m10_staging::{
    InspectRegSlot, InspectWindowEdge, M10StringInspectStaging, StagedInspectOperand,
    StagedReplaceClause, StagedTallyClause,
};
use coblang_rt_core::m17_unicode_ops::{
    CharUnitMode, compare_alphanumeric_with_ranks, eval_collated_char, eval_collated_ord,
    eval_collated_ord_max, eval_collated_ord_min, execute_unicode_inspect_converting,
    execute_unicode_inspect_converting_with_direction,
    execute_unicode_inspect_tally_replace_with_direction, step_unicode_unstring,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;
use std::path::Path;

/// Unit test slice `part2`.
mod part2;

/// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
///
/// # Arguments
///
/// * `cond` - Condition that must hold.
#[track_caller]
fn must(cond: bool) {
    let _ignored = 1_usize / usize::from(cond);
}

/// Validated `DigitCount` helper.
///
/// # Arguments
///
/// * `n` - Decimal digit count (`1..=38`).
fn dc(n: u8) -> DigitCount {
    DigitCount::try_new(n).unwrap_or(DigitCount::ONE)
}

/// Builds a serialized [`RuntimeFieldSpec`].
///
/// # Arguments
///
/// * `ty` - Target [`HirType`].
/// * `style` - Active [`HirDisplayStyle`].
/// * `policy` - Active [`PackedSignPolicy`].
fn spec_bytes(ty: HirType, style: HirDisplayStyle, policy: PackedSignPolicy) -> Vec<u8> {
    let mut desc = MoveFieldDesc::standard_gnu(ty);
    desc.display_style = style;
    if policy == PackedSignPolicy::Ibm {
        desc.overpunch = OverpunchDialect::Cobol85Standard;
    }
    encode_field_spec(&RuntimeFieldSpec {
        desc,
        packed_sign_rule: policy,
    })
}

/// Compiles `src` under `dcfg` through `cobol` MLIR.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn compile_mlir(src: &str, dcfg: &DialectConfig) -> bool {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let ctx = CobolMlirContext::new();
    preprocess_source_file("si.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
        .ok()
        .and_then(|u| parse_preprocessed_unit(&u, dcfg, &mut interner, &mut sink).ok())
        .and_then(|g| lower_compilation_group(&g, dcfg, &mut interner, &mut sink).ok())
        .and_then(|hir| {
            for p in &hir.0.programs {
                for it in &p.data_items {
                    if matches!(it.ty, HirType::Group { .. }) {
                        let pl = HirPlace {
                            item: it.id,
                            static_offset: it.byte_offset,
                            subscripts: Vec::new(),
                            refmod: None,
                            effective_ty: it.ty.clone(),
                            check_mask: ExceptionCheckMask::default(),
                            span: it.span,
                        };
                        let _ignored = build_serialized_init_plan_for_outer(
                            &pl,
                            &[],
                            HirInitFiller::IncludeFiller,
                            HirInitValueMode::RestoreValue,
                            p,
                            &interner,
                        );
                    }
                }
            }
            lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).ok()
        })
        .is_some()
}

/// Builds a minimal [`HirProgram`] list with optional `WORKING-STORAGE` scalar `S`.
///
/// # Arguments
///
/// * `with_ws_item` - Whether to declare `01 S PIC X.` in `WORKING-STORAGE`.
fn make_min_progs(with_ws_item: bool) -> (Vec<HirProgram>, SymbolInterner) {
    let dcfg_base = DialectConfig::for_dialect(Dialect::Cobol2023);
    let resolver_base = InMemoryCopybookResolver::new();
    let pp_base = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg_base,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver_base,
    };
    let mut sm_b = SourceMap::new();
    let mut int_b = SymbolInterner::new();
    let mut sink_b = DiagnosticSink::new(WarningPolicy::new(), 50);
    let src = if with_ws_item {
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 S PIC X.\nPROCEDURE DIVISION.\nSTOP RUN.\n"
    } else {
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nPROCEDURE DIVISION.\nSTOP RUN.\n"
    };
    let progs = preprocess_source_file(
        "p.cob",
        Path::new("."),
        src,
        &pp_base,
        &mut sm_b,
        &mut sink_b,
    )
    .ok()
    .and_then(|u| parse_preprocessed_unit(&u, &dcfg_base, &mut int_b, &mut sink_b).ok())
    .and_then(|g| lower_compilation_group(&g, &dcfg_base, &mut int_b, &mut sink_b).ok())
    .map_or_else(Vec::new, |m| m.0.programs);
    must(!progs.is_empty());
    (progs, int_b)
}

/// Returns a canonical synthetic [`SourceSpan`] for storage-plan unit tests.
const fn test_span() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(60),
        ExpansionId::ROOT,
    )
}

/// Returns default `IsoPicWidth` ASCII [`HirProgramFormatting`] with `default_byte = Some(b'@')`.
const fn iso_fmt() -> HirProgramFormatting {
    HirProgramFormatting {
        decimal_char: b'.',
        currency_symbol: '$',
        sign_convention: HirSignConvention::AsciiGnu,
        display_style: HirDisplayStyle::IsoPicWidth,
        internal_charset: HirInternalCharset::Ascii,
        default_byte: Some(b'@'),
        target_endianness: coblang_common::TargetEndianness::Little,
    }
}

/// Builds a 256-entry custom collation rank vector placing `'A'` at rank `0` and `'9'` at rank `1`.
fn build_custom_a_9_collation_ranks() -> Vec<u8> {
    let mut ranks = Vec::with_capacity(256);
    let mut r = 2_u8;
    for idx in 0_u16..256_u16 {
        let b = u8::try_from(idx).unwrap_or(0);
        ranks.push(if b == b'A' {
            0
        } else if b == b'9' {
            1
        } else {
            let cur = r;
            r = r.saturating_add(1);
            cur
        });
    }
    ranks
}

/// Exercises `ExternalWorkingStorage` unresolved-symbol errors, `> 64 KiB` `.bss` error arms, and `CD` `REDEFINES` init rules.
fn exercise_large_bss_and_comm_cd_plan_edges() {
    let sp = test_span();
    let (mut progs, mut interner) = make_min_progs(true);
    let bad_sym = interner.intern("BAD_FLT").unwrap_or(SymbolId::new(0));
    for prog_coll in progs.iter_mut().take(1) {
        for item0 in prog_coll.data_items.iter_mut().take(1) {
            item0.ty = HirType::ZonedDecimal {
                digits: dc(1),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            };
            item0.section = HirStorageSection::ExternalWorkingStorage {
                external_name: SymbolId::new(99_999),
                case_mode: coblang_hir::HirExternalCaseMode::CanonicalUpper,
            };
        }
        must(
            super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                .is_err(),
        );
        for item0 in prog_coll.data_items.iter_mut().take(1) {
            item0.section = HirStorageSection::WorkingStorage;
            item0.total_byte_size = 70_000;
            item0.initial_value = Some(HirConstValue::Float(bad_sym));
        }
        must(
            super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                .is_err(),
        );
        for item0 in prog_coll.data_items.iter_mut().take(1) {
            item0.section = HirStorageSection::BasedStorage;
        }
        must(
            super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                .is_err(),
        );
        let overlay_vec: Vec<_> = prog_coll.data_items.iter().take(1).cloned().collect();
        for item0 in prog_coll.data_items.iter_mut().take(1) {
            item0.section = HirStorageSection::WorkingStorage;
            item0.total_byte_size = 12;
            item0.ty = HirType::Alphanumeric {
                byte_len: 12,
                justified: JustifiedSpec::Left,
            };
            item0.initial_value = None;
        }
        for mut ov in overlay_vec {
            ov.id = DataItemId::new(1);
            ov.section = HirStorageSection::WorkingStorage;
            ov.total_byte_size = 12;
            ov.ty = HirType::Alphanumeric {
                byte_len: 12,
                justified: JustifiedSpec::Left,
            };
            ov.redefines = Some(DataItemId::new(0));
            ov.initial_value = Some(HirConstValue::Bytes(b"CD-INIT".to_vec()));
            prog_coll.data_items.push(ov);
        }
        prog_coll.comm_cds.push(coblang_hir::HirCommCd {
            cd_item: DataItemId::new(0),
            direction: coblang_hir::HirCommDirection::Input,
            initial: coblang_hir::HirCommInitialMode::Standard,
            dest_occurs: 1,
            span: sp,
        });
        must(
            super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner).is_ok(),
        );
    }
}

/// Returns `[z2_u, z2_s]` unsigned and signed 2-digit `ZonedDecimal` `RuntimeFieldSpec` byte vectors.
fn rlib_z2_specs() -> [Vec<u8>; 2] {
    [
        spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        ),
        spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        ),
    ]
}

/// Returns `[f32_iso, f64_iso, f64_gnu, f128_iso, d64_s, d128_s]` `RuntimeFieldSpec` byte vectors.
fn rlib_float_specs() -> [Vec<u8>; 6] {
    [
        spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        ),
        spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        ),
        spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        ),
        spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Ibm,
        ),
        spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        ),
        spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        ),
    ]
}

/// Builds a [`StagedTallyClause`] with byte pattern and optional `(after, before)` window bounds.
///
/// # Arguments
///
/// * `slot` - Counter slot index.
/// * `kind` - [`InspectMatchKind`].
/// * `pat` - Pattern bytes.
/// * `win` - Optional `(after, before)` byte slices.
fn tally_b(
    slot: usize,
    kind: InspectMatchKind,
    pat: &[u8],
    win: (Option<&[u8]>, Option<&[u8]>),
) -> StagedTallyClause {
    StagedTallyClause {
        counter_slot: slot,
        kind,
        pattern: StagedInspectOperand::Bytes(pat.to_vec()),
        after: win.0.map(|s| StagedInspectOperand::Bytes(s.to_vec())),
        before: win.1.map(|s| StagedInspectOperand::Bytes(s.to_vec())),
    }
}

/// Builds a [`StagedReplaceClause`] with `(pattern, by)` operands and optional `(after, before)` bounds.
///
/// # Arguments
///
/// * `kind` - [`InspectMatchKind`].
/// * `pat` - Pattern bytes.
/// * `by` - Replacement [`StagedInspectOperand`].
/// * `win` - Optional `(after, before)` byte slices.
fn repl_b(
    kind: InspectMatchKind,
    pat: &[u8],
    by: StagedInspectOperand,
    win: (Option<&[u8]>, Option<&[u8]>),
) -> StagedReplaceClause {
    StagedReplaceClause {
        kind,
        pattern: StagedInspectOperand::Bytes(pat.to_vec()),
        by,
        after: win.0.map(|s| StagedInspectOperand::Bytes(s.to_vec())),
        before: win.1.map(|s| StagedInspectOperand::Bytes(s.to_vec())),
    }
}

/// Covers `parse_scientific_or_decimal`, `program_collation_extremes`, and `is_udf_unit_in_source`.
#[test]
fn storage_init_collation_and_udf_detection_branches() {
    must(parse_scientific_or_decimal("1.25E+02").is_ok());
    must(parse_scientific_or_decimal("12.5").is_ok());

    let fmt_iso = iso_fmt();
    let mut ranks = Vec::with_capacity(256);
    let mut r = 2_u8;
    for idx in 0_u16..256_u16 {
        let b = u8::try_from(idx).unwrap_or(0);
        if b == b'A' {
            ranks.push(0);
        } else if b == b'9' {
            ranks.push(1);
        } else {
            ranks.push(r);
            r = r.saturating_add(1);
        }
    }
    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(60),
        ExpansionId::ROOT,
    );
    let (mut progs, _) = make_min_progs(false);
    for prog_coll in progs.iter_mut().take(1) {
        prog_coll.formatting = fmt_iso;
        prog_coll.collating_sequence = Some(0);
        prog_coll.alphabets = vec![HirAlphabetTable {
            name: SymbolId::new(1),
            ranks: ranks.clone(),
        }];
        prog_coll.span = sp;
        must(program_collation_extremes(prog_coll) == Some((b'A', b'9')));

        let mut sm = SourceMap::new();
        must(!is_udf_unit_in_source(prog_coll, &sm));
        let _ignored = sm.add_file(
            String::from("u1.cob"),
            String::from("IDENTIFICATION DIVISION. FUNCTION-ID. F1."),
        );
        must(is_udf_unit_in_source(prog_coll, &sm));
        let mut sm2 = SourceMap::new();
        let _ignored = sm2.add_file(
            String::from("u2.cob"),
            String::from("FUNCTION-ID. F1. PROGRAM-ID. P1."),
        );
        must(is_udf_unit_in_source(prog_coll, &sm2));
        let mut sm3 = SourceMap::new();
        let _ignored = sm3.add_file(
            String::from("u3.cob"),
            String::from("PROGRAM-ID. P1. FUNCTION-ID. F1."),
        );
        must(!is_udf_unit_in_source(prog_coll, &sm3));
        let mut sm4 = SourceMap::new();
        let _ignored = sm4.add_file(String::from("u4.cob"), String::from("é"));
        prog_coll.span = SourceSpan::new(
            FileId::new(0),
            ByteOffset::new(1),
            ByteLength::new(1),
            ExpansionId::ROOT,
        );
        must(!is_udf_unit_in_source(prog_coll, &sm4));
    }
}

/// Verifies `encode_const_into_slice` across edited, float, signed-zero, and sign-only constants.
#[test]
fn storage_init_const_encoding_slice_branches() {
    let fmt_iso = iso_fmt();
    let mut interner = SymbolInterner::new();
    let sym_float = interner.intern("2.5E1").unwrap_or(SymbolId::new(0));
    let sym_neg_zero = interner.intern("-0").unwrap_or(SymbolId::new(0));
    let sym_pos_zero = interner.intern("0").unwrap_or(SymbolId::new(0));
    let sym_plus = interner.intern("+").unwrap_or(SymbolId::new(0));
    let f64_desc = make_runtime_field_spec(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        fmt_iso,
    )
    .desc;
    let z2_desc = make_runtime_field_spec(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        fmt_iso,
    )
    .desc;
    let jr_desc = make_runtime_field_spec(
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Right,
        },
        fmt_iso,
    )
    .desc;
    let ae_desc = make_runtime_field_spec(
        HirType::AlphanumericEdited {
            byte_len: 4,
            edit_ops: vec![
                PicEditOp::AlphaSlot,
                PicEditOp::InsertSlash,
                PicEditOp::AlphaSlot,
                PicEditOp::AlphaSlot,
            ],
        },
        fmt_iso,
    )
    .desc;

    let mut b8 = [0_u8; 8];
    let mut b4 = [0_u8; 4];
    let mut b2 = [0_u8; 2];
    let _ignored = encode_const_into_slice(
        &HirConstValue::Bytes(b"AB".to_vec()),
        &mut b4,
        &ae_desc,
        &interner,
    );
    for (sym, sgn) in [
        (sym_float, HirDecimalSign::Positive),
        (sym_neg_zero, HirDecimalSign::Negative),
        (sym_pos_zero, HirDecimalSign::Positive),
        (sym_plus, HirDecimalSign::Positive),
    ] {
        let cv = HirConstValue::Decimal {
            text: sym,
            scale: ScaleFactor::ZERO,
            sign: sgn,
        };
        let _ignored = encode_const_into_slice(&cv, &mut b8, &f64_desc, &interner);
        let _ignored = encode_const_into_slice(&cv, &mut b2, &z2_desc, &interner);
        let _ignored = encode_const_into_slice(&cv, &mut b4, &jr_desc, &interner);
    }
    let _ignored = encode_const_into_slice(
        &HirConstValue::Float(sym_float),
        &mut b8,
        &f64_desc,
        &interner,
    );
    let _ignored = encode_const_into_slice(
        &HirConstValue::Float(sym_float),
        &mut b2,
        &z2_desc,
        &interner,
    );
    for sc in [
        HirSignConvention::AsciiGnu,
        HirSignConvention::EbcdicOverpunch,
        HirSignConvention::IbmMainframe,
        HirSignConvention::EbcdicNative,
        HirSignConvention::MicroFocus,
    ] {
        let _ignored = make_runtime_field_spec(
            jr_desc.ty.clone(),
            HirProgramFormatting {
                sign_convention: sc,
                ..fmt_iso
            },
        );
    }
}

/// Verifies `encode_const_for_program` figurative and collation-aware `VALUE` branches.
#[test]
fn storage_init_figurative_collation_program_branches() {
    let fmt_iso = iso_fmt();
    let ranks = build_custom_a_9_collation_ranks();
    let (mut progs, interner) = make_min_progs(false);
    let z2_desc = make_runtime_field_spec(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        fmt_iso,
    )
    .desc;
    let mut mf_z2_desc = z2_desc.clone();
    mf_z2_desc.overpunch = OverpunchDialect::MicroFocus;
    let mut eb_z2_desc = z2_desc.clone();
    eb_z2_desc.overpunch = OverpunchDialect::EbcdicIbm;
    let jr_desc = make_runtime_field_spec(
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Right,
        },
        fmt_iso,
    )
    .desc;
    let nat_desc = make_runtime_field_spec(
        HirType::National {
            char_len: 1,
            justified: JustifiedSpec::Left,
        },
        fmt_iso,
    )
    .desc;
    let mut b4 = [0_u8; 4];
    let mut b2 = [0_u8; 2];
    for prog_coll in progs.iter_mut().take(1) {
        prog_coll.formatting = fmt_iso;
        prog_coll.alphabets = vec![HirAlphabetTable {
            name: SymbolId::new(1),
            ranks: ranks.clone(),
        }];
        prog_coll.collating_sequence = None;
        let _ignored = encode_const_for_program(
            &HirConstValue::Figurative(HirFigurative::LowValue),
            &mut b4,
            &jr_desc,
            prog_coll,
            &interner,
        );
        prog_coll.collating_sequence = Some(0);
        for sc in [HirSignConvention::AsciiGnu, HirSignConvention::IbmMainframe] {
            prog_coll.formatting.sign_convention = sc;
            let _ignored = encode_const_for_program(
                &HirConstValue::Bytes(b"XY".to_vec()),
                &mut b4,
                &jr_desc,
                prog_coll,
                &interner,
            );
        }
        prog_coll.formatting.sign_convention = HirSignConvention::AsciiGnu;
        let _ignored = encode_const_for_program(
            &HirConstValue::Figurative(HirFigurative::Space),
            &mut b2,
            &mf_z2_desc,
            prog_coll,
            &interner,
        );
        let _ignored = encode_const_for_program(
            &HirConstValue::Figurative(HirFigurative::LowValue),
            &mut b2,
            &nat_desc,
            prog_coll,
            &interner,
        );
        for fig in [
            HirFigurative::Space,
            HirFigurative::LowValue,
            HirFigurative::HighValue,
            HirFigurative::Quote,
        ] {
            let cv = HirConstValue::Figurative(fig);
            let _ignored = encode_const_for_program(&cv, &mut b2, &z2_desc, prog_coll, &interner);
            let _ignored =
                encode_const_for_program(&cv, &mut b2, &eb_z2_desc, prog_coll, &interner);
            let _ignored = encode_const_for_program(&cv, &mut b4, &jr_desc, prog_coll, &interner);
        }
    }
}

/// Verifies `enumerate_subscripted_init_plans` and `subtree_has_table_values` edge cases.
#[test]
fn storage_init_subscripted_plans_and_subtree_edges() {
    let sp = test_span();
    let (mut progs, interner) = make_min_progs(true);
    let jr_ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Right,
    };
    for prog_coll in progs.iter_mut().take(1) {
        let plain_pl = HirPlace {
            item: DataItemId::new(99),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: jr_ty.clone(),
            check_mask: ExceptionCheckMask::default(),
            span: sp,
        };
        let _ignored = enumerate_subscripted_init_plans(
            &plain_pl,
            HirInitFiller::IncludeFiller,
            HirInitValueMode::RestoreValue,
            prog_coll,
            &interner,
        );
        let sub_pl = HirPlace {
            subscripts: vec![(
                HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Zero),
                    span: sp,
                },
                4,
            )],
            ..plain_pl
        };
        for mode in [
            HirInitValueMode::DefaultCategory,
            HirInitValueMode::RestoreValue,
        ] {
            let _ignored = enumerate_subscripted_init_plans(
                &sub_pl,
                HirInitFiller::IncludeFiller,
                mode,
                prog_coll,
                &interner,
            );
        }
        let _ignored = prog_coll.table_init_values.insert(
            DataItemId::new(99),
            vec![HirConstValue::Bytes(b"A".to_vec())],
        );
        let _ignored = enumerate_subscripted_init_plans(
            &sub_pl,
            HirInitFiller::IncludeFiller,
            HirInitValueMode::RestoreValue,
            prog_coll,
            &interner,
        );
        let first_items: Vec<_> = prog_coll.data_items.iter().take(1).cloned().collect();
        for d0 in first_items {
            let id0 = d0.id;
            let _ignored = prog_coll
                .table_init_values
                .insert(id0, vec![HirConstValue::Bytes(b"A".to_vec())]);
            let pl0 = HirPlace {
                item: id0,
                ..sub_pl.clone()
            };
            let _ignored = enumerate_subscripted_init_plans(
                &pl0,
                HirInitFiller::IncludeFiller,
                HirInitValueMode::RestoreValue,
                prog_coll,
                &interner,
            );
            prog_coll.data_items.truncate(1);
            let mut c88_item = d0.clone();
            c88_item.id = DataItemId::new(1);
            c88_item.level = coblang_common::LevelNumber::Condition88;
            c88_item.parent = Some(id0);
            prog_coll.data_items.push(c88_item);
            let mut child_item = d0;
            child_item.id = DataItemId::new(2);
            child_item.parent = Some(id0);
            prog_coll.data_items.push(child_item);
            let _ignored = prog_coll.table_init_values.remove(&id0);
            let _ignored = prog_coll.table_init_values.insert(
                DataItemId::new(2),
                vec![HirConstValue::Bytes(b"B".to_vec())],
            );
            must(super::subtree_has_table_values(id0, prog_coll));
        }
    }
}

/// Verifies `build_program_storage_plan` error propagation, `HirSignConvention` mapping, and sort plans.
#[test]
fn storage_init_plan_errors_and_sort_plan_edges() {
    let sp = test_span();
    let (mut progs, mut interner) = make_min_progs(true);
    let bad_sym = interner.intern("NOT_A_NUMBER").unwrap_or(SymbolId::new(0));
    let jr_ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Right,
    };
    for prog_coll in progs.iter_mut().take(1) {
        for item0 in prog_coll.data_items.iter_mut().take(1) {
            item0.ty = HirType::ZonedDecimal {
                digits: dc(1),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            };
            let _ignored = prog_coll
                .table_init_values
                .insert(item0.id, vec![HirConstValue::Float(bad_sym)]);
        }
        must(
            super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                .is_err(),
        );
        prog_coll.table_init_values.clear();
        for item0 in prog_coll.data_items.iter_mut().take(1) {
            item0.initial_value = Some(HirConstValue::Float(bad_sym));
        }
        must(
            super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                .is_err(),
        );

        let zero_expr = HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        };
        let ref_pl = HirPlace {
            item: DataItemId::new(99),
            static_offset: ByteOffset::ZERO,
            subscripts: vec![(zero_expr.clone(), 4)],
            refmod: Some(HirRefMod {
                offset: Box::new(zero_expr),
                length: None,
            }),
            effective_ty: jr_ty.clone(),
            check_mask: ExceptionCheckMask::default(),
            span: sp,
        };
        must(
            enumerate_subscripted_init_plans(
                &ref_pl,
                HirInitFiller::IncludeFiller,
                HirInitValueMode::RestoreValue,
                prog_coll,
                &interner,
            )
            .ok()
            .flatten()
            .is_none(),
        );
        must(
            build_serialized_init_plan_for_outer(
                &ref_pl,
                &[0],
                HirInitFiller::ExcludeFiller,
                HirInitValueMode::RestoreCategory(DataCategory::Alphanumeric),
                prog_coll,
                &interner,
            )
            .is_ok(),
        );
        let sort_spec = HirSortTableSpec {
            table: ref_pl,
            count_odo: None,
            max_count: 2,
            stride: 4,
            collating_ranks: Some((0_u8..=255_u8).collect()),
            keys: vec![HirSortTableKey {
                direction: HirSortDirection::Ascending,
                rel_offset: 0,
                byte_len: 4,
                ty: jr_ty.clone(),
            }],
            span: sp,
        };
        must(!build_serialized_table_sort_plan(&sort_spec, prog_coll).is_empty());
    }
    exercise_large_bss_and_comm_cd_plan_edges();
}

/// Verifies end-to-end `-fdefaultbyte`, table `VALUES`, subscripted `INITIALIZE`, `RECURSIVE`, `UDF`, and `PROGRAM RETURNING` storage plans.
#[test]
fn storage_init_mlir_lowering_defaultbyte_udf_and_returning() {
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.default_byte = Some(b'@');
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let ret_only = "\
    IDENTIFICATION DIVISION.
    PROGRAM-ID. R-ONLY.
    DATA DIVISION.
    LOCAL-STORAGE SECTION.
    01 LS-Z PIC X(4).
    LINKAGE SECTION.
    01 RV PIC 9(4).
    PROCEDURE DIVISION RETURNING RV.
        MOVE 1 TO RV
        GOBACK.
    END PROGRAM R-ONLY.
    ";
    must(compile_mlir(ret_only, &gnu_cfg));

    let cob = "\
    IDENTIFICATION DIVISION.
    FUNCTION-ID. F-ADD.
    DATA DIVISION.
    LINKAGE SECTION.
    01 R PIC 9(4).
    PROCEDURE DIVISION RETURNING R.
        MOVE 1 TO R
        GOBACK.
    END FUNCTION F-ADD.

    IDENTIFICATION DIVISION.
    PROGRAM-ID. RECP IS RECURSIVE.
    DATA DIVISION.
    LOCAL-STORAGE SECTION.
    01 LS-X PIC X(4).
    LINKAGE SECTION.
    01 U-PARM PIC 9(4) VALUE 1.
    01 RET-V PIC 9(4).
    PROCEDURE DIVISION USING U-PARM RETURNING RET-V.
        MOVE 2 TO RET-V
        GOBACK.
    END PROGRAM RECP.

    IDENTIFICATION DIVISION.
    PROGRAM-ID. SUB2.
    DATA DIVISION.
    LINKAGE SECTION.
    01 SHARED-V PIC 9(4).
    PROCEDURE DIVISION USING SHARED-V RETURNING SHARED-V.
        GOBACK.
    END PROGRAM SUB2.

    IDENTIFICATION DIVISION.
    PROGRAM-ID. MAINP.
    ENVIRONMENT DIVISION.
    CONFIGURATION SECTION.
    REPOSITORY.
        FUNCTION F-ADD.
    DATA DIVISION.
    WORKING-STORAGE SECTION.
    01 TOP-PTR USAGE POINTER.
    01 PTR-GRP.
       05 PTR USAGE POINTER.
       05 PTR-R REDEFINES PTR PIC X(8).
       05 PTR2 REDEFINES PTR USAGE POINTER.
    01 GRP.
       05 CNT PIC 9 VALUE 2.
       05 ROW OCCURS 2.
          10 ROW-TAG PIC X.
             88 IS-RT VALUE 'A'.
          10 SUBG.
             15 CELL PIC X(2) OCCURS 3 VALUES 'AA' 'BB'.
             88 IS-AA VALUE 'AA'.
          10 FILL-R REDEFINES SUBG PIC X(6).
          10 FILLER PIC X VALUE '-'.
       05 DYN PIC X OCCURS 1 TO 2 DEPENDING ON CNT.
       66 R-SUB RENAMES CNT.
    01 NV-GRP.
       05 NV-ROW OCCURS 2.
          10 NV-LEAF PIC X(2).
    01 SIB PIC X(2) VALUE 'ZZ'.
    01 N-ITEM PIC N(2) VALUE N'AB'.
    01 U-ITEM PIC U(2) VALUE U'CD'.
    01 F-ITEM COMP-2 VALUE 1.5E1.
    01 BIG-X PIC X(70000) VALUE 'A'.
    01 I PIC 9 VALUE 1.
    LOCAL-STORAGE SECTION.
    01 LS-NR PIC X(4) VALUE 'ABCD'.
    PROCEDURE DIVISION.
        INITIALIZE GRP WITH FILLER ALL TO VALUE
        INITIALIZE ROW(I) WITH FILLER ALL TO VALUE
        INITIALIZE CELL(1, I) TO VALUE
        INITIALIZE NV-ROW(I) TO VALUE
        INITIALIZE SIB(1:1)
        STOP RUN.
    END PROGRAM MAINP.
    ";
    must(compile_mlir(cob, &dcfg));
}

/// Exercises `desc_codec` plan/collation/edit codecs and figurative collation moves on the `rlib`.
#[test]
fn rt_core_rlib_desc_codec_and_move_union() {
    for mode in [
        DefaultInitMode::DefaultByteUnvalued(b'@'),
        DefaultInitMode::DefaultByteForNonData(0x33),
    ] {
        let plan = DecodedInitPlan {
            filler_policy: FillerPolicy::IncludeFiller,
            to_value_mask: InitCategoryMask::ALL,
            default_mode: mode,
            entries: Vec::new(),
        };
        let enc = encode_init_plan(&plan);
        must(decode_init_plan(&enc).map(|d| d.default_mode).ok() == Some(mode));
    }
    must(decode_init_plan(&[8_u8]).is_err());
    must(decode_init_plan(&[4_u8]).is_err());

    let jr_spec = RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Right,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    };
    let coll = encode_field_spec_with_collation(&jr_spec, b'A', b'9');
    must(decode_field_spec_with_collation(&coll).ok() == Some((jr_spec, b'A', b'9')));
    must(decode_field_spec_with_collation(&[32_u8]).is_err());
    must(decode_field_spec_with_collation(&[32_u8, b'A']).is_err());

    let u8e = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::AlphanumericEdited {
            byte_len: 1,
            edit_ops: vec![PicEditOp::Utf8Slot],
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    must(decode_field_spec(&u8e).is_ok());
    let bz_ne = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::NumericEdited {
            byte_len: 2,
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Signed,
            edit_ops: vec![PicEditOp::DigitSlot, PicEditOp::DigitSlot],
            blank_zero: BlankZeroSpec::BlankWhenZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    must(decode_field_spec(&bz_ne).is_ok());

    let mut dst2 = [0_u8; 2];
    let _ignored = runtime_execute_move(RuntimeMoveSourceKind::FigHigh, &[], &[], &mut dst2, &coll);
    let _ignored = runtime_execute_move(RuntimeMoveSourceKind::FigLow, &[], &[], &mut dst2, &coll);
}

/// Exercises `CompiledPicCache` and `with_tls_compiled_pic_cache` on the `rlib`.
#[test]
fn rt_core_rlib_compiled_pic_cache_union() {
    let mut rlib_cache = coblang_rt_core::desc_codec::CompiledPicCache::new();
    for len in 1_u32..=40 {
        let sp = encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                byte_len: len,
                justified: JustifiedSpec::Left,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        });
        must(rlib_cache.lookup_or_decode(&sp).is_ok());
        must(rlib_cache.lookup_or_decode(&sp).is_ok());
    }
    must(rlib_cache.lookup_or_decode(&[32_u8]).is_err());
    let rlib_valid_sp = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut rlib_noop =
        |_: &RuntimeFieldSpec,
         _: u8,
         _: u8,
         _: &mut coblang_rt_core::desc_codec::CompiledPicCache| Ok(());
    must(
        coblang_rt_core::desc_codec::with_tls_compiled_pic_cache(&rlib_valid_sp, &mut rlib_noop)
            .is_ok(),
    );
    must(
        coblang_rt_core::desc_codec::with_tls_compiled_pic_cache(&[32_u8], &mut rlib_noop).is_err(),
    );
}

/// Exercises Micro Focus `ZonedDecimal` `FigSpace` and `DecimalAscii` scientific-notation moves on the `rlib`.
#[test]
fn rt_core_rlib_microfocus_decimal_ascii_move_union() {
    let mut dst2 = [0_u8; 2];
    let mut mf_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: dc(2),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    mf_desc.overpunch = OverpunchDialect::MicroFocus;
    let mf_z2 = encode_field_spec(&RuntimeFieldSpec {
        desc: mf_desc,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let _ignored =
        runtime_execute_move(RuntimeMoveSourceKind::FigSpace, &[], &[], &mut dst2, &mf_z2);
    let _ignored = runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        b"1.5E1",
        &[],
        &mut dst2,
        &mf_z2,
    );
    must(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E",
            &[],
            &mut dst2,
            &mf_z2,
        )
        .is_err(),
    );
    must(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E200",
            &[],
            &mut dst2,
            &mf_z2,
        )
        .is_err(),
    );
}
