//! Split test slice `part2` for `mlir_100_cov_suite`.

use super::*;

/// Covers all `lower_cobol2014.rs` dynamic-capacity table branches across little and big endianness.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR lowering fails on either endianness.
#[test]
fn cobol2014_dyntbl_all_branches_suite() -> Result<()> {
    let (sm, sp) = mk_source_env()?;
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("DYN14")?;
    let one_sym = interner.intern("1")?;
    let one_e = mk_int_expr(one_sym, sp);

    let grp8 = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let alp2 = HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    };
    let cap_i64 = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dim_dyn = HirOccursDim {
        min: 0,
        max: 4,
        element_byte_stride: 8,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    let dim_fix = HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 2,
        ..dim_dyn.clone()
    };

    let items = build_cobol2014_test_items(&grp8, &alp2, &cap_i64, &[dim_dyn, dim_fix], sp);
    let stmts = build_cobol2014_test_stmts(&grp8, &alp2, &one_e, sp);

    let ctx = CobolMlirContext::new();
    for end in [TargetEndianness::Little, TargetEndianness::Big] {
        let mut prog = mk_prog(0, p_sym, items.clone(), stmts.clone(), sp);
        prog.formatting.target_endianness = end;
        let mut hir = mk_hir_mod(vec![prog], Vec::new(), PointerByteWidth::Bytes8);
        hir.0.target_endianness = end;
        let _cm = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    }
    Ok(())
}

/// Covers all `lower_cobol2023.rs` transaction, `ASYNC`, `WAIT`, and `MCS` paths plus M20 OO edges.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR or LLVM lowering fails.
#[test]
fn cobol2023_tx_async_mcs_and_m20_suite() -> Result<()> {
    let (sm, sp) = mk_source_env()?;
    let mut interner = SymbolInterner::new();
    let out_sym = interner.intern("OUTERP")?;
    let hid_sym = interner.intern("HIDSUB")?;
    let peer_sym = interner.intern("PEERP")?;
    let ec_sym = interner.intern("ECPEER")?;
    let two_sym = interner.intern("2")?;
    let bad_flt = interner.intern("BAD_OO_FLT")?;
    let two_e = mk_int_expr(two_sym, sp);

    let progs = build_cobol2023_unit_programs((out_sym, hid_sym, peer_sym, ec_sym), &two_e, sp);

    let ctx = CobolMlirContext::new();
    for pw in [PointerByteWidth::Bytes8, PointerByteWidth::Bytes4] {
        let hir = mk_hir_mod(progs.clone(), Vec::new(), pw);
        let cm = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
        if pw == PointerByteWidth::Bytes8 {
            let _lm = lower_cobol_to_llvm_mlir(
                &ctx,
                &cm,
                OptimizationLevel::O0,
                MainEntryMode::OmitMain,
            )?;
        }
    }

    exercise_oo_class_template_error_in_test(&ctx, &sm, &mut interner, out_sym, bad_flt, sp)
}
