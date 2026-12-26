//! Shared test helper functions `helpers_ext` for `hir_cov_suite`.

use super::*;

/// Builds the `ClassCheck` and OO/`M12Call` `Compare` `If` statements.
///
/// # Arguments
///
/// * `syms` - `[psym, trim_sym, num_cls]`.
/// * `p_a4` - 4-byte alphanumeric [`HirPlace`].
/// * `pk_ty` - 5-digit `PackedDecimal` [`HirType`].
/// * `sp` - Source span.
pub(super) fn build_class_and_oo_cmp_stmts(
    syms: [SymbolId; 3],
    p_a4: &HirPlace,
    pk_ty: &HirType,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let [psym, trim_sym, num_cls] = syms;
    let a4 = p_a4.effective_ty.clone();
    let m12_disp_of = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::DisplayOf.to_abi_code(),
        },
        args: Vec::new(),
        refmod: None,
        return_ty: a4.clone(),
        location_sym: psym,
        span: sp,
    }));
    let m12_num = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::Abs.to_abi_code(),
        },
        args: Vec::new(),
        refmod: None,
        return_ty: pk_ty.clone(),
        location_sym: psym,
        span: sp,
    }));
    vec![
        HirStmt::If {
            cond: HirCondition::And(
                Box::new(HirCondition::ClassCheck {
                    expr: m12_disp_of,
                    class_name: num_cls,
                }),
                Box::new(HirCondition::ClassCheck {
                    expr: HirExpr::Const {
                        value: HirConstValue::Bytes(vec![b'1']),
                        span: sp,
                    },
                    class_name: num_cls,
                }),
            ),
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
        HirStmt::If {
            cond: HirCondition::And(
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: m12_num,
                    rhs: mk_oo_inline_invoke(pk_ty.clone(), sp),
                }),
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: mk_oo_inline_invoke(a4, sp),
                    rhs: mk_trim_call_fn(trim_sym, p_a4, b"BOTH", sp),
                }),
            ),
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
    ]
}
