//! Unit test slice `part2` for `lower_m11`.

use super::*;

/// Verifies that `drop_one_unpatched_disp` evicts destroyed operation addresses from
/// [`PatchedOpSet`] prior to removal so recycled heap allocations cannot collide (ABA).
#[test]
fn drop_unpatched_disp_evicts_patched_ops_before_destruction() {
    let ctx = CobolMlirContext::new();
    let raw = ctx.raw();
    let loc = Location::unknown(raw);
    let region = Region::new();
    let block = region.append_block(Block::new(&[]));

    let ptr_ty = llvm_ptr_type(&ctx);
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();
    let p0_op = block.append_operation(llvm::zero(ptr_ty, loc));
    let len_op = block.append_operation(arith::constant(
        raw,
        IntegerAttribute::new(i64_ty, 1).into(),
        loc,
    ));
    let checked_evict =
        p0_op
            .result(0)
            .ok()
            .zip(len_op.result(0).ok())
            .is_some_and(|(p0_res, len_res)| {
                let p0_val: Value<'_, '_> = p0_res.into();
                let len_val: Value<'_, '_> = len_res.into();
                (CobolRtDispatchOp {
                    target: RtDispatchTarget::DispPushRaw,
                    operands: &[p0_val, len_val],
                })
                .build(&ctx, loc)
                .is_ok_and(|raw_disp| {
                    let disp_ref = block.append_operation(raw_disp);
                    let disp_addr = disp_ref.to_raw().ptr as usize;

                    let mut patched = PatchedOpSet::default();
                    must(patched.mark_if_new(&disp_ref));
                    must(!patched.mark_if_new(&disp_ref));
                    must(patched.live_addrs.contains(&disp_addr));

                    let narg_set = std::collections::BTreeSet::new();
                    let mut any_map = std::collections::BTreeMap::new();
                    let _ignored = any_map.insert(p0_val.to_raw().ptr as usize, 39_u32);

                    must(drop_one_unpatched_disp(
                        block.first_operation_mut(),
                        false,
                        &narg_set,
                        &any_map,
                        &mut patched,
                    ));
                    must(!patched.live_addrs.contains(&disp_addr));
                    must(!drop_one_unpatched_disp(
                        block.first_operation_mut(),
                        false,
                        &narg_set,
                        &any_map,
                        &mut patched,
                    ));
                    true
                })
            });
    must(checked_evict);
}

/// Verifies that multi-`ENTRY` subprograms displaying `ANY LENGTH` parameters retain their
/// rewritten `coblang_rt_disp_push_raw` call in every entry body (regression for `0193`).
#[test]
fn multi_entry_any_length_preserves_display_in_all_bodies() {
    let ctx = CobolMlirContext::new();
    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB.
DATA DIVISION.
LINKAGE SECTION.
01 N PIC 9(8).
01 X PIC X ANY LENGTH.
01 Z PIC X ANY LENGTH.
01 CN PIC 9(9) COMP-5.
PROCEDURE DIVISION USING BY VALUE N, BY REFERENCE X.
DISPLAY N X.
EXIT PROGRAM.
ENTRY 'SUB2' USING Z, BY VALUE N.
DISPLAY N Z.
EXIT PROGRAM.
ENTRY 'CSUB5' USING BY VALUE CN, BY REFERENCE Z.
DISPLAY CN Z.
EXIT PROGRAM.
END PROGRAM SUB.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Ibm);
    let checked_multi_entry = build_hir(src, &dcfg).is_some_and(|(h, sm, interner)| {
        lower_hir_to_cobol_mlir(&ctx, &h, &sm, &interner).is_ok_and(|vm| {
            let rendered = vm.as_module().as_operation().to_string();
            must(rendered.matches("m11_any_fixed").count() == 3);
            lower_cobol_to_llvm_mlir(&ctx, &vm, OptimizationLevel::O0, MainEntryMode::EmitMain)
                .is_ok_and(|lm| {
                    let ll = lm.as_module().as_operation().to_string();
                    ll.matches("coblang_rt_disp_push_raw").count() >= 3
                })
        })
    });
    must(checked_multi_entry);
}
