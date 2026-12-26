//! Cohesive `op_lowering_part2` submodule for `lower_to_llvm`.

use super::entry_and_globals::{emit_decl_list, emit_raw_byte_global};
use super::op_lowering::emit_func_symbol_ptr;
use super::runtime_decls::build_op;
use super::{
    GlobalMutability, LlvmRewriteState, TuRegistrationSpec, append_res0,
    decode_mangled_cobol_prog_suffix, emit_addressof,
};
use crate::context::CobolMlirContext;
use crate::ops::llvm_ptr_type;
use coblang_common::LlvmToolchainVersion;
use melior::dialect::{arith, func, llvm};
use melior::ir::attribute::{
    FlatSymbolRefAttribute, IntegerAttribute, StringAttribute, TypeAttribute,
};
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::{FunctionType, IntegerType};
use melior::ir::{Attribute, Block, Identifier, Module, Region, RegionLike, Type};

/// Synthesizes `func.func private @__coblang_register_tu()` registering every externally callable
/// `PROGRAM-ID` and `ENTRY` in the translation unit via `@coblang_rt_register_static_entry`.
///
/// Returns `true` when `@__coblang_register_tu` was emitted (at least one entry decoded cleanly).
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
pub(super) fn emit_tu_registration_ctor_func(rw: &LlvmRewriteState<'_>) -> bool {
    let specs = collect_tu_registration_specs(rw);
    if specs.is_empty() {
        return false;
    }

    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let usize_ty = rw.usize_ty();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let entry_fn_ty = FunctionType::new(raw, &[], &[i32_ty]);
    let cancel_fn_ty = FunctionType::new(raw, &[], &[]);

    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    let null_op = blk.append_operation(llvm::zero(ptr_ty, loc));
    for null_ptr in (0..1).filter_map(|i| null_op.result(i).ok().map(Into::into)) {
        for (idx, (wire_name, prog_sym, alias_opt, cancel_opt)) in specs.iter().enumerate() {
            let g_sym = format!("__coblang_tu_reg_name_{idx}");
            let name_bytes = wire_name.as_bytes();
            emit_raw_byte_global(
                rw,
                &g_sym,
                name_bytes,
                1,
                1,
                GlobalMutability::ReadOnly,
                loc,
            );
            let name_ptr = emit_addressof(rw.ctx, blk, &g_sym, null_ptr, loc);
            let name_len = append_res0(
                blk,
                arith::constant(
                    raw,
                    IntegerAttribute::new(usize_ty, i64::try_from(name_bytes.len()).unwrap_or(0))
                        .into(),
                    loc,
                ),
                null_ptr,
            );
            let entry_ptr =
                emit_func_symbol_ptr(raw, blk, prog_sym, entry_fn_ty, ptr_ty, null_ptr, loc);
            let alias_ptr = match alias_opt
                .as_deref()
                .and_then(|asym| rw.c_alias_fn_types.get(asym).copied().map(|ty| (asym, ty)))
            {
                Some((asym, alias_ty)) => {
                    emit_func_symbol_ptr(raw, blk, asym, alias_ty, ptr_ty, null_ptr, loc)
                }
                None => null_ptr,
            };
            let cancel_ptr = cancel_opt.as_ref().map_or(null_ptr, |csym| {
                emit_func_symbol_ptr(raw, blk, csym, cancel_fn_ty, ptr_ty, null_ptr, loc)
            });
            let _ignored = blk.append_operation(func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_register_static_entry"),
                &[name_ptr, name_len, entry_ptr, alias_ptr, cancel_ptr],
                &[],
                loc,
            ));
        }
    }
    let _ignored = blk.append_operation(func::r#return(&[], loc));
    let priv_attr = [(
        Identifier::new(raw, "sym_visibility"),
        StringAttribute::new(raw, "private").into(),
    )];
    let ctor_fn = func::func(
        raw,
        StringAttribute::new(raw, "__coblang_register_tu"),
        TypeAttribute::new(FunctionType::new(raw, &[], &[]).into()),
        region,
        &priv_attr,
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(ctor_fn);
    true
}

/// Collects `(wire_name_with_flags, prog_sym, optional_c_alias_sym, optional_cancel_sym)` tuples for `@__coblang_register_tu`.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
#[must_use]
pub(super) fn collect_tu_registration_specs(rw: &LlvmRewriteState<'_>) -> Vec<TuRegistrationSpec> {
    let mut specs: Vec<TuRegistrationSpec> = Vec::new();
    for (prog_sym, raw_c_alias, has_cancel) in &rw.registered_tu_progs {
        let (encoded, is_alt_entry, cancel_suffix) = if let Some((prog_part, alt_enc)) = prog_sym
            .strip_prefix("__coblang_alt_")
            .and_then(|s| s.split_once("__"))
        {
            (alt_enc, true, format!("alt_{prog_part}__{alt_enc}"))
        } else {
            let enc = prog_sym.strip_prefix("__coblang_prog_").unwrap_or(prog_sym);
            (enc, false, String::from(enc))
        };
        let Some(logical_name) = decode_mangled_cobol_prog_suffix(encoded) else {
            continue;
        };
        if logical_name.starts_with("__OO_M_") || logical_name.starts_with("__UDF_") {
            continue;
        }
        let mut flags_bits = u8::from(rw.nonrec_init_syms.contains(prog_sym))
            | (u8::from(rw.chaining_syms.contains(prog_sym)) << 1);
        if is_alt_entry {
            flags_bits |= 8;
        }
        let alias_opt = (!raw_c_alias.is_empty() && rw.c_alias_fn_types.contains_key(raw_c_alias))
            .then(|| raw_c_alias.clone());
        if alias_opt.is_some() {
            flags_bits |= 16;
        }
        let cancel_opt = has_cancel.then(|| format!("__coblang_cancel_{cancel_suffix}"));
        specs.push((
            format!("{logical_name}\t{flags_bits}"),
            prog_sym.clone(),
            alias_opt.clone(),
            cancel_opt.clone(),
        ));
        if !raw_c_alias.is_empty() && !raw_c_alias.eq_ignore_ascii_case(&logical_name) {
            let alias_flags = flags_bits | 8;
            specs.push((
                format!("{raw_c_alias}\t{alias_flags}"),
                prog_sym.clone(),
                alias_opt,
                cancel_opt,
            ));
        }
    }
    specs
}

/// Emits `@"wizer.initialize"()` calling `@__wasm_call_ctors()` + `@coblang_rt_wasm_preinit()` on
///
/// WebAssembly targets so `-fwasm-preinit` (`--export=wizer.initialize`) snapshots pre-initialized
/// runtime tables while `wasm-ld --gc-sections` dead-strips it to `0` bytes when unexported.
///
/// # Arguments
///
/// * `rw` - Mutable module rewrite state.
pub(super) fn emit_wizer_initialize_func(rw: &mut LlvmRewriteState<'_>) {
    emit_decl_list(rw, &[("__wasm_call_ctors", &[], &[])]);
    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "__wasm_call_ctors"),
        &[],
        &[],
        loc,
    ));
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, "coblang_rt_wasm_preinit"),
        &[],
        &[],
        loc,
    ));
    let _ignored = blk.append_operation(func::r#return(&[], loc));
    let wizer_fn = func::func(
        raw,
        StringAttribute::new(raw, "wizer.initialize"),
        TypeAttribute::new(FunctionType::new(raw, &[], &[]).into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(wizer_fn);
}

/// Builds the MLIR attribute list for `llvm.mlir.global_ctors` compatible with both MLIR 20 and MLIR 23.
///
/// # Arguments
///
/// * `raw` - Raw `melior::Context` reference.
/// * `ctor_sym` - Constructor function symbol name (e.g. `"__coblang_register_tu"`).
/// * `toolchain` - Target [`LlvmToolchainVersion`] (`V20` vs `V23`).
#[must_use]
pub fn build_global_ctors_attrs<'ctx>(
    raw: &'ctx melior::Context,
    ctor_sym: &str,
    toolchain: LlvmToolchainVersion,
) -> Vec<(Identifier<'ctx>, Attribute<'ctx>)> {
    let fb: Attribute<'ctx> = StringAttribute::new(raw, ctor_sym).into();
    let ctors_attr = Attribute::parse(raw, &format!("[@{ctor_sym}]")).unwrap_or(fb);
    let prio_attr = Attribute::parse(raw, "[65535 : i32]").unwrap_or(fb);
    let mut attrs = vec![
        (Identifier::new(raw, "ctors"), ctors_attr),
        (Identifier::new(raw, "priorities"), prio_attr),
    ];
    if toolchain == LlvmToolchainVersion::V23 {
        let data_attr = Attribute::parse(raw, "[#llvm.zero]").unwrap_or(fb);
        attrs.push((Identifier::new(raw, "data"), data_attr));
    }
    attrs
}

/// Appends an `llvm.mlir.global_ctors` operation invoking `@<ctor_sym>` at module initialization time.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `module` - Lowered `llvm`-dialect MLIR [`Module`].
/// * `ctor_sym` - Constructor function symbol name.
/// * `toolchain` - Active [`LlvmToolchainVersion`].
pub(super) fn append_global_ctors_op<'ctx>(
    ctx: &'ctx CobolMlirContext,
    module: &Module<'ctx>,
    ctor_sym: &str,
    toolchain: LlvmToolchainVersion,
) {
    let loc = ctx.unknown_location();
    let attrs = build_global_ctors_attrs(ctx.raw(), ctor_sym, toolchain);
    let op = build_op(
        OperationBuilder::new("llvm.mlir.global_ctors", loc).add_attributes(&attrs),
        loc,
    );
    let _ignored = module.body().append_operation(op);
}
