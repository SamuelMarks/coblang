//! Shared test helper functions `helpers_ext` for `mlir_100_cov_suite`.

use super::*;

/// Covers OO template `VALUE` error propagation and M20 special-register lowering in `--test`.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Mutable [`SymbolInterner`].
/// * `cls_sym` - Class [`SymbolId`].
/// * `bad_flt` - Invalid float literal [`SymbolId`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns [`CoblangError`] if expected OO error or special-register lowering fails.
pub(super) fn exercise_oo_class_template_error_in_test(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    interner: &mut SymbolInterner,
    cls_sym: SymbolId,
    bad_flt: SymbolId,
    sp: SourceSpan,
) -> Result<()> {
    let tmpl_sym = interner.intern("__OO_INSTANCE_TEMPLATE")?;
    let eo_sym = interner.intern("EXCEPTION-OBJECT")?;
    let mcs_sym = interner.intern("MCS-STATUS")?;
    let one_sym = interner.intern("1")?;
    let mut bad_tmpl = mk_item(
        0,
        Some(tmpl_sym),
        0,
        1,
        HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    );
    bad_tmpl.initial_value = Some(HirConstValue::Float(bad_flt));
    let bad_cls = HirClass {
        name: cls_sym,
        inherits: Vec::new(),
        methods: Vec::new(),
        oo_spec: Some(HirOoClassSpec {
            external_name: String::from("BADCLS"),
            parent_externals: Vec::new(),
            instance_byte_size: 8,
            instance_template_items: vec![bad_tmpl],
            method_specs: Vec::new(),
        }),
        span: sp,
    };
    let bad_mod = mk_hir_mod(Vec::new(), vec![bad_cls], PointerByteWidth::Bytes8);
    check(
        lower_hir_to_cobol_mlir(ctx, &bad_mod, sm, interner).is_err(),
        "bad oo template err",
    )?;
    exercise_m20_intrinsics_and_inline_invoke_in_test(
        ctx,
        sm,
        interner,
        (cls_sym, eo_sym, mcs_sym, one_sym),
        sp,
    )
}

/// Exercises M20 special registers, `LENGTH`/`BYTE-LENGTH`, and `OoInlineInvoke` across pointer widths.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Active [`SymbolInterner`].
/// * `syms` - `(cls_sym, eo_sym, mcs_sym, one_sym)` symbol tuple.
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR lowering fails.
pub(super) fn exercise_m20_intrinsics_and_inline_invoke_in_test(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    interner: &SymbolInterner,
    syms: (SymbolId, SymbolId, SymbolId, SymbolId),
    sp: SourceSpan,
) -> Result<()> {
    let (cls_sym, eo_sym, mcs_sym, one_sym) = syms;
    let alp4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let u8_ty = HirType::Utf8Chars {
        max_chars: 4,
        byte_len: 16,
    };
    let nat_ty = HirType::National {
        char_len: 2,
        justified: JustifiedSpec::Left,
    };
    let items = vec![
        mk_item(0, Some(eo_sym), 0, 4, alp4.clone(), sp),
        mk_item(1, Some(mcs_sym), 4, 4, alp4.clone(), sp),
        mk_item(2, None, 8, 16, u8_ty.clone(), sp),
        mk_item(3, None, 24, 4, nat_ty.clone(), sp),
    ];
    let eo_pl = mk_place(0, 0, alp4.clone(), sp);
    let mcs_pl = mk_place(1, 4, alp4.clone(), sp);
    let u8_pl = mk_place(2, 8, u8_ty.clone(), sp);
    let mut u8_rm = mk_place(2, 8, u8_ty, sp);
    u8_rm.refmod = Some(HirRefMod {
        offset: Box::new(mk_int_expr(one_sym, sp)),
        length: None,
    });
    let nat_pl = mk_place(3, 24, nat_ty, sp);
    let bit_e = HirExpr::M20(Box::new(HirM20Expr::Bit(Box::new(HirBitExpr::Literal {
        bits: vec![b'1'],
        span: sp,
    }))));
    let inv_e = build_m20_inline_invoke_expr(&bit_e, &eo_pl, one_sym, sp);
    let mut stmts = vec![
        HirStmt::Display {
            operands: vec![
                HirExpr::Place(eo_pl.clone()),
                HirExpr::Place(mcs_pl),
                bit_e.clone(),
            ],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::NoAdvancing,
            span: sp,
        },
        HirStmt::AssignArith {
            expr: bit_e,
            targets: vec![(eo_pl.clone(), HirRounding::Truncate)],
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
        HirStmt::M20(Box::new(HirM20Stmt::OoSetRef(Box::new((
            eo_pl.clone(),
            inv_e,
            sp,
        ))))),
    ];
    append_m20_length_intrinsic_stmts(
        &mut stmts,
        &[u8_pl, u8_rm, nat_pl],
        &eo_pl,
        &alp4,
        cls_sym,
        sp,
    );
    for pw in [PointerByteWidth::Bytes8, PointerByteWidth::Bytes4] {
        let m20_mod = mk_hir_mod(
            vec![mk_prog(0, cls_sym, items.clone(), stmts.clone(), sp)],
            Vec::new(),
            pw,
        );
        let _cm = lower_hir_to_cobol_mlir(ctx, &m20_mod, sm, interner)?;
    }
    Ok(())
}

/// Appends `LENGTH` and `BYTE-LENGTH` intrinsic assignment statements to `stmts`.
///
/// # Arguments
///
/// * `stmts` - Destination statement vector.
/// * `places` - `[u8_pl, u8_rm, nat_pl]` storage places.
/// * `eo_pl` - Target [`HirPlace`].
/// * `ret_ty` - Return [`HirType`].
/// * `loc_sym` - Exception location [`SymbolId`].
/// * `sp` - Source span.
pub(super) fn append_m20_length_intrinsic_stmts(
    stmts: &mut Vec<HirStmt>,
    places: &[HirPlace; 3],
    eo_pl: &HirPlace,
    ret_ty: &HirType,
    loc_sym: SymbolId,
    sp: SourceSpan,
) {
    let [u8_pl, u8_rm, nat_pl] = places;
    for (id, pl) in [
        (IntrinsicId::Length, u8_pl.clone()),
        (IntrinsicId::Length, u8_rm.clone()),
        (IntrinsicId::Length, nat_pl.clone()),
        (IntrinsicId::Length, eo_pl.clone()),
        (IntrinsicId::ByteLength, u8_pl.clone()),
    ] {
        stmts.push(HirStmt::AssignArith {
            expr: HirExpr::M12Call(Box::new(HirM12FunctionCall {
                callee: HirM12Callee::Intrinsic {
                    abi_code: id.to_abi_code(),
                },
                args: vec![HirM12Arg::RawStoragePlace(pl)],
                refmod: None,
                return_ty: ret_ty.clone(),
                location_sym: loc_sym,
                span: sp,
            })),
            targets: vec![(eo_pl.clone(), HirRounding::Truncate)],
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        });
    }
}

/// Builds an `OoInlineInvoke` expression exercising `BY CONTENT` (`Place` & `Bytes`) and `BY VALUE` args.
///
/// # Arguments
///
/// * `bit_e` - Receiver [`HirExpr`].
/// * `eo_pl` - Argument [`HirPlace`].
/// * `one_sym` - Integer `1` [`SymbolId`].
/// * `sp` - Source span.
pub(super) fn build_m20_inline_invoke_expr(
    bit_e: &HirExpr,
    eo_pl: &HirPlace,
    one_sym: SymbolId,
    sp: SourceSpan,
) -> HirExpr {
    HirExpr::M20(Box::new(HirM20Expr::OoInlineInvoke(Box::new(
        HirOoInlineInvokeExpr {
            receiver: HirOoReceiver::ObjectExpr(bit_e.clone()),
            method_name: HirExpr::Const {
                value: HirConstValue::Bytes(b"M".to_vec()),
                span: sp,
            },
            args: vec![
                HirCallArg::ByContent(HirExpr::Place(eo_pl.clone())),
                HirCallArg::ByContent(HirExpr::Const {
                    value: HirConstValue::Bytes(b"X".to_vec()),
                    span: sp,
                }),
                HirCallArg::ByValue(mk_int_expr(one_sym, sp)),
            ],
            return_ty: HirType::ObjectRef { class_sym: None },
            span: sp,
        },
    ))))
}
