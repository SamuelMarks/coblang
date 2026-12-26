//! Cohesive `entry_and_globals` submodule for `lower_to_llvm`.

use super::block_rewriter::{emit_c_alias_wrapper, marshal_c_alias_param};
use super::runtime_decls::build_op;
use super::{
    BlockTermination, FnCursor, GlobalMutability, LlvmRewriteState, MainEntryMode, append_res0,
    emit_addressof, read_i64_attr, read_str_attr, rewrite_cobol_block,
};
use crate::ops::{decode_hex_bytes, llvm_ptr_type};
use coblang_common::{OptimizationLevel, StorageLinkageScope};
use melior::dialect::llvm::attributes::{Linkage, linkage};
use melior::dialect::llvm::{AllocaOptions, LoadStoreOptions};
use melior::dialect::{arith, cf, func, llvm};
use melior::ir::attribute::{
    DenseElementsAttribute, FlatSymbolRefAttribute, IntegerAttribute, StringAttribute,
    TypeAttribute,
};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::{FunctionType, IntegerType, RankedTensorType};
use melior::ir::{
    Attribute, Block, BlockRef, Identifier, Location, OperationRef, Region, RegionLike, Type, Value,
};

/// Emits Milestone M10 `STRING` / `UNSTRING` / `INSPECT` / `ACCEPT` / `DISPLAY UPON ENVIRONMENT-*` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
pub(super) fn emit_m10_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        ("coblang_rt_disp_flush_env", &[i32_ty], &[i32_ty]),
        (
            "coblang_rt_accept",
            &[i32_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_str_begin", &[], &[]),
        (
            "coblang_rt_str_set_delim",
            &[i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_str_push_src",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_str_exec",
            &[ptr_ty, usize_ty, i64_ty],
            &[i32_ty],
        ),
        ("coblang_rt_str_last_ptr", &[], &[i64_ty]),
        (
            "coblang_rt_unstr_begin",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, i64_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_unstr_push_delim",
            &[i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_unstr_set_delim_spec",
            &[ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_unstr_step",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i64_ty],
        ),
        ("coblang_rt_unstr_finish", &[], &[i32_ty]),
        ("coblang_rt_unstr_tally_delta", &[], &[i64_ty]),
        (
            "coblang_rt_unstring_byte_fast",
            &[ptr_ty, usize_ty, i32_ty, ptr_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_insp_begin", &[i64_ty], &[]),
        ("coblang_rt_insp_clear_win", &[], &[]),
        (
            "coblang_rt_insp_set_win",
            &[i32_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_insp_set_op",
            &[i32_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_insp_push_tally", &[i64_ty, i32_ty], &[]),
        ("coblang_rt_insp_push_replace", &[i32_ty], &[]),
        (
            "coblang_rt_insp_exec",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_insp_get_delta", &[i64_ty], &[i64_ty]),
        (
            "coblang_rt_insp_convert",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_str_set_dst_spec",
            &[ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_utf8_refmod_off",
            &[ptr_ty, usize_ty, i64_ty],
            &[i64_ty],
        ),
        (
            "coblang_rt_utf8_refmod_len",
            &[ptr_ty, usize_ty, i64_ty, i64_ty],
            &[i64_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Part 5 runtime descriptor/decimal/initialize/display `func.func private` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i8, i32, i64, usize_ty, !llvm.ptr)` MLIR types.
pub(super) fn emit_part5_runtime_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i8_ty, i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    emit_part5_move_disp_dec_declarations(rw, (i32_ty, i64_ty, usize_ty, ptr_ty));
    emit_part5_cmp_init_declarations(rw, (i8_ty, i32_ty, usize_ty, ptr_ty));
    emit_part5_check_and_comm_declarations(rw, (i32_ty, i64_ty, usize_ty, ptr_ty));
}

/// Emits Part 5 move, fast numeric-edit, staged `DISPLAY`, and `DecimalEvalStack` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
pub(super) fn emit_part5_move_disp_dec_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_move_desc",
            &[
                i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, ptr_ty, usize_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_edit_i128_fast",
            &[i64_ty, i64_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_disp_begin", &[], &[]),
        ("coblang_rt_disp_push_raw", &[ptr_ty, usize_ty], &[i32_ty]),
        (
            "coblang_rt_disp_push_field",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_disp_push_hex", &[ptr_ty, usize_ty], &[i32_ty]),
        ("coblang_rt_disp_flush", &[i32_ty, i32_ty], &[i32_ty]),
        ("coblang_rt_dec_begin", &[], &[]),
        (
            "coblang_rt_dec_push_field",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        ("coblang_rt_dec_push_ascii", &[ptr_ty, usize_ty], &[i32_ty]),
        ("coblang_rt_dec_neg", &[], &[]),
        ("coblang_rt_dec_binop", &[i32_ty], &[i32_ty]),
        (
            "coblang_rt_dec_store",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, i32_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_dec_div_rem",
            &[
                ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty,
                i32_ty,
            ],
            &[i32_ty],
        ),
        ("coblang_rt_dec_cmp", &[i32_ty], &[i32_ty]),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Part 5 alphanumeric comparison, class-condition, switch, and `INITIALIZE` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i8, i32, usize_ty, !llvm.ptr)` MLIR types.
pub(super) fn emit_part5_cmp_init_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i8_ty, i32_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_cmp_alpha",
            &[i32_ty, ptr_ty, usize_ty, i32_ty, ptr_ty, usize_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_cmp_alpha_ex",
            &[
                i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty, ptr_ty, usize_ty, ptr_ty,
                usize_ty, i32_ty, ptr_ty, usize_ty,
            ],
            &[i32_ty],
        ),
        (
            "coblang_rt_class_check",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_class_custom",
            &[ptr_ty, usize_ty, ptr_ty],
            &[i32_ty],
        ),
        ("coblang_rt_get_switch", &[i32_ty], &[i32_ty]),
        ("coblang_rt_set_switch", &[i32_ty, i32_ty], &[i32_ty]),
        ("coblang_rt_init_begin", &[], &[]),
        (
            "coblang_rt_init_push_rep",
            &[i8_ty, i32_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_init_exec",
            &[ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Emits Part 5 runtime bounds-check, table `SORT`, and `COMMUNICATION SECTION` declarations.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `tys` - `(i32, i64, usize_ty, !llvm.ptr)` MLIR types.
pub(super) fn emit_part5_check_and_comm_declarations<'c>(
    rw: &mut LlvmRewriteState<'c>,
    tys: (Type<'c>, Type<'c>, Type<'c>, Type<'c>),
) {
    let (i32_ty, i64_ty, usize_ty, ptr_ty) = tys;
    let decls: &[(&str, &[Type<'c>], &[Type<'c>])] = &[
        (
            "coblang_rt_check_odo",
            &[i64_ty, i64_ty, i64_ty, i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_check_sub",
            &[i64_ty, i64_ty, i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_check_refmod",
            &[i64_ty, i64_ty, i32_ty, i64_ty, i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_sort_table",
            &[ptr_ty, usize_ty, i64_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_toggle",
            &[i64_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_send",
            &[i64_ty, ptr_ty, usize_ty, ptr_ty, usize_ty, i32_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_receive",
            &[i64_ty, ptr_ty, usize_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_purge",
            &[i64_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
        (
            "coblang_rt_comm_count",
            &[i32_ty, ptr_ty, usize_ty],
            &[i32_ty],
        ),
    ];
    emit_decl_list(rw, decls);
}

/// Records runtime ABI signatures in `rw.rt_fn_sigs` and `rw.rt_fn_decls` for on-demand declaration emission.
///
/// # Arguments
///
/// * `rw` - Mutable rewrite state.
/// * `decls` - `(symbol_name, param_types, result_types)` slice.
pub(super) fn emit_decl_list<'c>(
    rw: &mut LlvmRewriteState<'c>,
    decls: &[(&str, &[Type<'c>], &[Type<'c>])],
) {
    for &(name, inputs, results) in decls {
        let _ignored = rw.rt_fn_sigs.insert(name.to_owned(), inputs.to_vec());
        rw.rt_fn_decls
            .push((name.to_owned(), inputs.to_vec(), results.to_vec()));
    }
}

/// Recursively collects every `@<sym>` callee referenced by `func.call` or `func.constant` inside `block`.
///
/// # Arguments
///
/// * `block` - MLIR block to scan.
/// * `used` - Output set of referenced external/internal function symbol names.
pub(super) fn collect_referenced_func_symbols(
    block: BlockRef<'_, '_>,
    used: &mut std::collections::BTreeSet<String>,
) {
    let mut cur = block.first_operation();
    while let Some(op) = cur {
        let name_id = op.name();
        let op_name = name_id.as_string_ref().as_str().unwrap_or("");
        let attr_key = if op_name == "func.call" {
            Some("callee")
        } else if op_name == "func.constant" {
            Some("value")
        } else {
            None
        };
        if let Some(sym) = attr_key
            .and_then(|k| op.attribute(k).ok())
            .map(|attr| {
                attr.to_string()
                    .trim()
                    .trim_start_matches('@')
                    .trim_matches('"')
                    .to_owned()
            })
            .filter(|s| !s.is_empty())
        {
            let _ignored = used.insert(sym);
        }
        for reg in (0..op.region_count()).filter_map(|i| op.region(i).ok()) {
            let mut b_cur = reg.first_block();
            while let Some(child_blk) = b_cur {
                collect_referenced_func_symbols(child_blk, used);
                b_cur = child_blk.next_in_region();
            }
        }
        cur = op.next_in_block();
    }
}

/// Emits `func.func private` external declarations into `rw.out_module` (emitting all registered
/// declarations at `-O0` for full ABI verification and pruning unreferenced declarations at `-O1`..`-Oz`).
///
/// # Arguments
///
/// * `rw` - Rewrite state holding `out_module` and `rt_fn_decls`.
/// * `opt_level` - Active optimization level (`O0` keeps full table; `O1`..`Oz` prunes to referenced symbols).
pub(super) fn materialize_referenced_runtime_declarations(
    rw: &LlvmRewriteState<'_>,
    opt_level: OptimizationLevel,
) {
    let mut used = std::collections::BTreeSet::new();
    if opt_level != OptimizationLevel::O0 {
        collect_referenced_func_symbols(rw.out_module.body(), &mut used);
    }
    let raw = rw.ctx.raw();
    let loc = rw.ctx.unknown_location();
    let priv_attr = [(
        Identifier::new(raw, "sym_visibility"),
        StringAttribute::new(raw, "private").into(),
    )];
    for (name, inputs, results) in &rw.rt_fn_decls {
        if opt_level == OptimizationLevel::O0 || used.contains(name) {
            let fn_ty = FunctionType::new(raw, inputs, results);
            let op = func::func(
                raw,
                StringAttribute::new(raw, name),
                TypeAttribute::new(fn_ty.into()),
                Region::new(),
                &priv_attr,
                loc,
            );
            let _ignored = rw.out_module.body().append_operation(op);
        }
    }
}

/// Classifies the whole-module visibility scope for a `cobol.storage` symbol.
///
/// # Arguments
///
/// * `storage_kind` - `cobol.storage` `"storage_kind"` attribute (`"working"`, `"local"`, `"external"`, or `"static_const"`).
/// * `main_mode` - Whether `@main` is emitted (`EmitMain` for standalone `-x` images).
/// * `program_count` - Number of top-level non-helper COBOL programs in the module.
#[must_use]
pub fn classify_storage_linkage_scope(
    storage_kind: &str,
    main_mode: MainEntryMode,
    program_count: usize,
) -> StorageLinkageScope {
    if main_mode == MainEntryMode::EmitMain && program_count <= 1 && storage_kind != "external" {
        StorageLinkageScope::ModuleInternalSingleImage
    } else {
        StorageLinkageScope::ExternallyVisibleShared
    }
}

/// Lowers a `cobol.storage` operation into an `llvm.mlir.global` byte array.
///
/// # Arguments
///
/// * `op` - Verified `cobol.storage` operation.
/// * `rw` - Rewrite state.
pub(super) fn lower_storage_global(op: OperationRef<'_, '_>, rw: &LlvmRewriteState<'_>) {
    let sym_name = read_str_attr(op, "sym_name");
    let storage_kind = read_str_attr(op, "storage_kind");
    let _scope = classify_storage_linkage_scope(storage_kind.as_str(), MainEntryMode::EmitMain, 1);
    let alignment = read_i64_attr(op, "alignment").max(1);
    let declared_size = u32::try_from(read_i64_attr(op, "byte_size").max(1)).unwrap_or(1);
    let init_hex = read_str_attr(op, "init_hex");
    let bytes = decode_hex_bytes(&init_hex).unwrap_or_default();
    let mutability = if storage_kind == "static_const" {
        GlobalMutability::ReadOnly
    } else {
        GlobalMutability::Mutable
    };
    emit_raw_byte_global(
        rw,
        &sym_name,
        &bytes,
        declared_size,
        alignment,
        mutability,
        op.location(),
    );
}

/// Emits an internal `llvm.mlir.global` `[N x i8]` initialized with `bytes` (or `zeroinitializer` when all-zero / `.bss`).
///
/// # Arguments
///
/// * `rw` - Rewrite state.
/// * `sym_name` - Global symbol name.
/// * `bytes` - Initializer bytes (`len >= 1`).
/// * `declared_size` - Declared byte size (`> bytes.len()` for `.bss` tables).
/// * `alignment` - Byte alignment.
/// * `mutability` - [`GlobalMutability`] (`Mutable` vs `ReadOnly`).
/// * `loc` - Source location.
pub(super) fn emit_raw_byte_global<'c>(
    rw: &LlvmRewriteState<'c>,
    sym_name: &str,
    bytes: &[u8],
    declared_size: u32,
    alignment: i64,
    mutability: GlobalMutability,
    loc: Location<'c>,
) {
    let raw = rw.ctx.raw();
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'_> = IntegerType::new(raw, 64).into();

    let count_u32 = u32::try_from(bytes.len())
        .unwrap_or(1)
        .max(declared_size)
        .max(1);
    let arr_ty = llvm::r#type::array(i8_ty, count_u32);
    let is_all_zero = (count_u32 as usize) > bytes.len() || bytes.iter().all(|&b| b == 0);

    let mut attrs = vec![
        (
            Identifier::new(raw, "sym_name"),
            StringAttribute::new(raw, sym_name).into(),
        ),
        (
            Identifier::new(raw, "global_type"),
            TypeAttribute::new(arr_ty).into(),
        ),
        (
            Identifier::new(raw, "linkage"),
            linkage(raw, Linkage::Internal),
        ),
        (
            Identifier::new(raw, "addr_space"),
            IntegerAttribute::new(i32_ty, 0).into(),
        ),
        (
            Identifier::new(raw, "alignment"),
            IntegerAttribute::new(i64_ty, alignment).into(),
        ),
    ];

    let init_reg = Region::new();
    if is_all_zero {
        let blk = init_reg.append_block(Block::new(&[]));
        let z_op = blk.append_operation(llvm::zero(arr_ty, loc));
        let z_val: Option<Value<'_, '_>> = z_op.result(0).ok().map(Into::into);
        let _ignored = blk.append_operation(llvm::r#return(z_val, loc));
    } else {
        let tensor_ty = RankedTensorType::new(&[u64::from(count_u32)], i8_ty, None);
        let elem_attrs: Vec<Attribute<'_>> = bytes
            .iter()
            .map(|&b| IntegerAttribute::new(i8_ty, i64::from(b.cast_signed())).into())
            .collect();
        attrs.extend(
            DenseElementsAttribute::new(tensor_ty.into(), &elem_attrs)
                .ok()
                .map(|dense| (Identifier::new(raw, "value"), dense.into())),
        );
    }
    if mutability == GlobalMutability::ReadOnly {
        attrs.push((Identifier::new(raw, "constant"), Attribute::unit(raw)));
    }

    let global_op = build_op(
        OperationBuilder::new("llvm.mlir.global", loc)
            .add_attributes(&attrs)
            .add_regions([init_reg]),
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(global_op);
}

/// Lowers a `cobol.program` operation into `func.func @<sym>() -> i32` (plus optional C alias) and returns `sym_name`.
///
/// # Arguments
///
/// * `prog_op` - Verified `cobol.program` operation.
/// * `rw` - Rewrite state.
pub(super) fn lower_program_func<'ctx>(
    prog_op: OperationRef<'ctx, '_>,
    rw: &mut LlvmRewriteState<'ctx>,
) -> String {
    let raw = rw.ctx.raw();
    let loc = prog_op.location();
    let sym_name = read_str_attr(prog_op, "sym_name");
    let raw_c_alias = read_str_attr(prog_op, "raw_c_alias");
    let c_abi_params = read_str_attr(prog_op, "c_abi_params");
    let rc_slot_sym = read_str_attr(prog_op, "rc_slot_sym");
    let is_recursive = read_str_attr(prog_op, "recursivity") == "recursive";

    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let fn_ty = FunctionType::new(raw, &[], &[i32_ty]);

    let fn_region = Region::new();
    let entry_block = fn_region.append_block(Block::new(&[]));
    let exit_block = fn_region.append_block(Block::new(&[]));

    let zero_op = arith::constant(raw, IntegerAttribute::new(i32_ty, 0).into(), loc);
    let appended_zero = entry_block.append_operation(zero_op);
    let seed_vals: Vec<Value<'ctx, '_>> = (0..appended_zero.result_count())
        .filter_map(|z_idx| appended_zero.result(z_idx).ok().map(Into::into))
        .collect();
    for zero_i32 in seed_vals {
        let null_ptr = append_res0(entry_block, llvm::zero(ptr_ty, loc), zero_i32);
        let prog_base_sym = sym_name.strip_prefix("__cobol_proc_").map_or_else(
            || {
                if let Some((prog_part, _)) = sym_name
                    .strip_prefix("__coblang_alt_")
                    .and_then(|s| s.split_once("__"))
                {
                    let owner_enc = prog_part.split_once("_e").map_or(prog_part, |(p, _)| p);
                    format!("__coblang_prog_{owner_enc}")
                } else {
                    sym_name.clone()
                }
            },
            |rest| String::from(rest.rsplit_once('_').map_or(rest, |(b, _)| b)),
        );

        let para_goback_slot = setup_program_exit_block(
            rw,
            (entry_block, exit_block),
            (&sym_name, &rc_slot_sym, is_recursive),
            (zero_i32, null_ptr),
            loc,
        );

        let mut fn_cursor = FnCursor {
            region: &fn_region,
            entry_block,
            last_entry_insert: appended_zero,
            exit_block,
            current_block: entry_block,
            termination: BlockTermination::Open,
            rc_slot_sym: rc_slot_sym.clone(),
            ssa_values: std::collections::HashMap::new(),
            reusable_allocas: std::collections::BTreeMap::new(),
            entry_constants: std::collections::BTreeSet::new(),
            zero_i32,
            null_ptr,
            prog_base_sym,
            para_goback_slot,
            perform_break_block: None,
            perform_cycle_block: None,
            sentence_exit_block: None,
            pending_scf_yield: Vec::new(),
        };

        for src_region in (0..prog_op.region_count()).filter_map(|i| prog_op.region(i).ok()) {
            let mut b_cur = src_region.first_block();
            while let Some(src_entry) = b_cur {
                rewrite_cobol_block(src_entry, &mut fn_cursor, rw);
                b_cur = src_entry.next_in_region();
            }
        }

        if fn_cursor.termination == BlockTermination::Open {
            let _ignored =
                fn_cursor
                    .current_block
                    .append_operation(cf::br(&fn_cursor.exit_block, &[], loc));
        }
    }

    let fn_attrs = build_program_func_attrs(raw, &sym_name, prog_op);
    let fn_op = func::func(
        raw,
        StringAttribute::new(raw, &sym_name),
        TypeAttribute::new(fn_ty.into()),
        fn_region,
        &fn_attrs,
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(fn_op);

    emit_program_aliases_and_cancel_hooks(
        rw,
        (&sym_name, &raw_c_alias, &c_abi_params),
        fn_ty,
        i32_ty,
        loc,
    );

    sym_name
}

/// Emits C-ABI alias wrappers, `CANCEL` reset hooks, and deduplicated `ENTRY` public wrappers.
///
/// # Arguments
///
/// * `rw` - Mutable LLVM rewrite state.
/// * `names` - Tuple `(sym_name, raw_c_alias, c_abi_params)`.
/// * `fn_ty` - Zero-argument `() -> i32` program function type.
/// * `i32_ty` - MLIR `i32` integer type.
/// * `loc` - Source location for synthesized wrapper ops.
pub(super) fn emit_program_aliases_and_cancel_hooks<'ctx>(
    rw: &mut LlvmRewriteState<'ctx>,
    names: (&str, &str, &str),
    fn_ty: FunctionType<'ctx>,
    i32_ty: Type<'ctx>,
    loc: Location<'ctx>,
) {
    let (sym_name, raw_c_alias, c_abi_params) = names;
    if !raw_c_alias.is_empty() {
        let alias_ty = emit_c_alias_wrapper(
            rw,
            (sym_name, raw_c_alias, c_abi_params),
            fn_ty,
            i32_ty,
            loc,
        );
        let _ignored = rw.c_alias_fn_types.insert(raw_c_alias.to_owned(), alias_ty);
    }
    if let Some(encoded) = sym_name.strip_prefix("__coblang_prog_") {
        emit_cancel_reset_hook(rw, sym_name, encoded, loc);
    } else if let Some((prog_part, alt_enc)) = sym_name
        .strip_prefix("__coblang_alt_")
        .and_then(|s| s.split_once("__"))
    {
        let owner_enc = prog_part.split_once("_e").map_or(prog_part, |(p, _)| p);
        let owner_prog_sym = format!("__coblang_prog_{owner_enc}");
        let alt_cancel_suffix = format!("alt_{prog_part}__{alt_enc}");
        emit_cancel_reset_hook(rw, &owner_prog_sym, &alt_cancel_suffix, loc);
        let pub_prog_sym = format!("__coblang_prog_{alt_enc}");
        if rw.defined_prog_wrappers.insert(pub_prog_sym.clone()) {
            emit_zero_arg_c_alias(rw, sym_name, &pub_prog_sym, fn_ty, i32_ty, loc);
            emit_void_cancel_forward_alias(
                rw,
                &format!("__coblang_cancel_{alt_cancel_suffix}"),
                &format!("__coblang_cancel_{alt_enc}"),
                loc,
            );
        }
    }
}

/// Builds `func.func` visibility and LLVM passthrough attributes for a lowered `cobol.program`.
///
/// # Arguments
///
/// * `raw` - Raw `melior::Context` reference.
/// * `sym_name` - Mangled function symbol name.
/// * `prog_op` - Source `cobol.program` operation.
pub(super) fn build_program_func_attrs<'ctx>(
    raw: &'ctx melior::Context,
    sym_name: &str,
    prog_op: OperationRef<'ctx, '_>,
) -> Vec<(Identifier<'ctx>, Attribute<'ctx>)> {
    let mut fn_attrs = Vec::new();
    if sym_name.starts_with("__cobol_proc_") {
        fn_attrs.push((
            Identifier::new(raw, "sym_visibility"),
            StringAttribute::new(raw, "private").into(),
        ));
    }
    if read_str_attr(prog_op, "leaf_willreturn") == "true" {
        let fallback_attr: Attribute<'ctx> = StringAttribute::new(raw, "willreturn").into();
        let passthrough_arr = Attribute::parse(raw, "[\"willreturn\"]").unwrap_or(fallback_attr);
        let passthrough_key = melior::active_llvm_toolchain_version().func_passthrough_attr_key();
        fn_attrs.push((Identifier::new(raw, passthrough_key), passthrough_arr));
    }
    fn_attrs
}

/// Emits `@__coblang_cancel_<encoded>()` marking `@__cobol_cancel_pending_<sym_name> = 1` (and
/// resetting `@__cobol_bss_guard_<sym_name> = 0` when present) so the next `CALL` reinitializes Working-Storage.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `sym_name` - Canonical program symbol (`__coblang_prog_<encoded>`).
/// * `encoded` - Encoded suffix after `__coblang_prog_`.
/// * `loc` - Source location.
pub(super) fn emit_cancel_reset_hook<'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    sym_name: &str,
    encoded: &str,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i8_ty: Type<'_> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let cancel_sym = format!("__coblang_cancel_{encoded}");
    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    let one_op = blk.append_operation(arith::constant(
        raw,
        IntegerAttribute::new(i8_ty, 1).into(),
        loc,
    ));
    for one_i8 in (0..1).filter_map(|i| one_op.result(i).ok().map(Into::into)) {
        let pend_sym = format!("__cobol_cancel_pending_{sym_name}");
        if rw.defined_globals.contains(&pend_sym) {
            let p_ptr = append_res0(
                blk,
                build_op(
                    OperationBuilder::new("llvm.mlir.addressof", loc)
                        .add_attributes(&[(
                            Identifier::new(raw, "global_name"),
                            FlatSymbolRefAttribute::new(raw, &pend_sym).into(),
                        )])
                        .add_results(&[ptr_ty]),
                    loc,
                ),
                one_i8,
            );
            let _ignored = blk.append_operation(llvm::store(
                raw,
                one_i8,
                p_ptr,
                loc,
                LoadStoreOptions::new(),
            ));
        }
        let bss_sym = format!("__cobol_bss_guard_{sym_name}");
        if rw.defined_globals.contains(&bss_sym) {
            let z_i8 = append_res0(
                blk,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
                one_i8,
            );
            let b_ptr = append_res0(
                blk,
                build_op(
                    OperationBuilder::new("llvm.mlir.addressof", loc)
                        .add_attributes(&[(
                            Identifier::new(raw, "global_name"),
                            FlatSymbolRefAttribute::new(raw, &bss_sym).into(),
                        )])
                        .add_results(&[ptr_ty]),
                    loc,
                ),
                one_i8,
            );
            let _ignored =
                blk.append_operation(llvm::store(raw, z_i8, b_ptr, loc, LoadStoreOptions::new()));
        }
    }
    let _ignored = blk.append_operation(func::r#return(&[], loc));
    let cancel_fn = func::func(
        raw,
        StringAttribute::new(raw, &cancel_sym),
        TypeAttribute::new(FunctionType::new(raw, &[], &[]).into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(cancel_fn);
}

/// Populates `exit_block` for either a `__cobol_proc_*` paragraph helper or a main/subprogram entry.
///
/// # Arguments
///
/// * `rw` - Module rewrite state.
/// * `blocks` - `(entry_block, exit_block)` pair.
/// * `syms` - `(sym_name, rc_slot_sym)` pair.
/// * `seeds` - `(zero_i32, null_ptr)` dominated fallback values.
/// * `loc` - Source location.
pub(super) fn setup_program_exit_block<'a, 'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    blocks: (BlockRef<'ctx, 'a>, BlockRef<'ctx, 'a>),
    syms: (&str, &str, bool),
    seeds: (Value<'ctx, 'a>, Value<'ctx, 'a>),
    loc: Location<'ctx>,
) -> Option<Value<'ctx, 'a>> {
    let raw = rw.ctx.raw();
    let i32_ty: Type<'_> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(rw.ctx);
    let (entry_block, exit_block) = blocks;
    let (sym_name, rc_slot_sym, is_recursive) = syms;
    let (zero_i32, null_ptr) = seeds;

    if sym_name.starts_with("__cobol_proc_") {
        let one_64 = append_res0(
            entry_block,
            arith::constant(
                raw,
                IntegerAttribute::new(IntegerType::new(raw, 64).into(), 1).into(),
                loc,
            ),
            zero_i32,
        );
        let slot = append_res0(
            entry_block,
            llvm::alloca(
                raw,
                one_64,
                ptr_ty,
                loc,
                AllocaOptions::new().elem_type(Some(TypeAttribute::new(i32_ty))),
            ),
            null_ptr,
        );
        let _ignored = entry_block.append_operation(llvm::store(
            raw,
            zero_i32,
            slot,
            loc,
            LoadStoreOptions::new(),
        ));
        let exit_flag = append_res0(
            exit_block,
            llvm::load(raw, slot, i32_ty, loc, LoadStoreOptions::new()),
            zero_i32,
        );
        let _ignored = exit_block.append_operation(func::r#return(&[exit_flag], loc));
        Some(slot)
    } else {
        if is_recursive {
            let _ignored = exit_block.append_operation(func::call(
                raw,
                FlatSymbolRefAttribute::new(raw, "coblang_rt_m13_rec_frame_restore"),
                &[],
                &[i32_ty],
                loc,
            ));
        }
        let _ignored = exit_block.append_operation(func::call(
            raw,
            FlatSymbolRefAttribute::new(raw, "coblang_rt_m12_leave_module"),
            &[],
            &[i32_ty],
            loc,
        ));
        let rc_exit_ptr = emit_addressof(rw.ctx, exit_block, rc_slot_sym, null_ptr, loc);
        let exit_rc = append_res0(
            exit_block,
            llvm::load(raw, rc_exit_ptr, i32_ty, loc, LoadStoreOptions::new()),
            zero_i32,
        );
        let _ignored = exit_block.append_operation(func::r#return(&[exit_rc], loc));
        None
    }
}

/// Emits a zero-parameter C-ABI alias function forwarding directly to `sym_name`.
///
/// # Arguments
///
/// * `rw` - Rewrite state.
/// * `sym_name` - Internal canonical MLIR symbol name.
/// * `raw_c_alias` - Unprefixed C-ABI symbol name.
/// * `fn_ty` - `() -> i32` function type.
/// * `i32_ty` - `i32` MLIR type.
/// * `loc` - Source location.
pub(super) fn emit_zero_arg_c_alias<'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    sym_name: &str,
    raw_c_alias: &str,
    fn_ty: FunctionType<'ctx>,
    i32_ty: Type<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let alias_region = Region::new();
    let alias_blk = alias_region.append_block(Block::new(&[]));
    let call_op = func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, sym_name),
        &[],
        &[i32_ty],
        loc,
    );
    let appended = alias_blk.append_operation(call_op);
    let ret_vals: Vec<Value<'ctx, '_>> = (0..appended.result_count())
        .filter_map(|idx| appended.result(idx).ok().map(Into::into))
        .collect();
    let _ignored = alias_blk.append_operation(func::r#return(&ret_vals, loc));
    let alias_fn = func::func(
        raw,
        StringAttribute::new(raw, raw_c_alias),
        TypeAttribute::new(fn_ty.into()),
        alias_region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(alias_fn);
}

/// Emits a zero-parameter `() -> ()` cancel-hook alias forwarding directly to `target_cancel_sym`.
///
/// # Arguments
///
/// * `rw` - Rewrite state.
/// * `target_cancel_sym` - Owning cancel reset function symbol.
/// * `alias_cancel_sym` - Public `__coblang_cancel_<ENC>` forwarding symbol.
/// * `loc` - Source location.
pub(super) fn emit_void_cancel_forward_alias<'ctx>(
    rw: &LlvmRewriteState<'ctx>,
    target_cancel_sym: &str,
    alias_cancel_sym: &str,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    let _ignored = blk.append_operation(func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, target_cancel_sym),
        &[],
        &[],
        loc,
    ));
    let _ignored = blk.append_operation(func::r#return(&[], loc));
    let void_fn_ty = FunctionType::new(raw, &[], &[]);
    let alias_fn = func::func(
        raw,
        StringAttribute::new(raw, alias_cancel_sym),
        TypeAttribute::new(void_fn_ty.into()),
        region,
        &[],
        loc,
    );
    let _ignored = rw.out_module.body().append_operation(alias_fn);
}

/// Marshals all incoming C-ABI arguments of `alias_blk` into the `(ptr_word, meta_word)` array `arr_ptr`.
///
/// # Arguments
///
/// * `alias_blk` - Alias function entry block.
/// * `raw` - MLIR context reference.
/// * `tys` - `(i32_ty, i64_ty, ptr_ty)` MLIR types.
/// * `specs` - Parameter ABI kind strings.
/// * `arr_ptr` - Allocated `2 * argc` `i64` slot array.
/// * `fb32` - Fallback `i32` SSA value.
/// * `loc` - Source location.
pub(super) fn populate_c_alias_param_slots<'ctx, 'b>(
    alias_blk: BlockRef<'ctx, 'b>,
    raw: &melior::Context,
    tys: (Type<'ctx>, Type<'ctx>, Type<'ctx>),
    specs: &[&str],
    arr_ptr: Value<'ctx, 'b>,
    fb32: Value<'ctx, 'b>,
    loc: Location<'ctx>,
) {
    let (_, i64_ty, ptr_ty) = tys;
    for (idx, (&spec, arg_val)) in specs
        .iter()
        .zip((0..specs.len()).filter_map(|i| alias_blk.argument(i).ok().map(Into::into)))
        .enumerate()
    {
        let (pw, mw) = marshal_c_alias_param(alias_blk, raw, tys, spec, arg_val, fb32, loc);
        let base_slot = i64::try_from(idx * 2).unwrap_or(0);
        let idx0 = append_res0(
            alias_blk,
            arith::constant(raw, IntegerAttribute::new(i64_ty, base_slot).into(), loc),
            fb32,
        );
        let idx1 = append_res0(
            alias_blk,
            arith::constant(
                raw,
                IntegerAttribute::new(i64_ty, base_slot + 1).into(),
                loc,
            ),
            fb32,
        );
        let p0 = append_res0(
            alias_blk,
            llvm::get_element_ptr_dynamic(raw, arr_ptr, &[idx0], i64_ty, ptr_ty, loc),
            fb32,
        );
        let p1 = append_res0(
            alias_blk,
            llvm::get_element_ptr_dynamic(raw, arr_ptr, &[idx1], i64_ty, ptr_ty, loc),
            fb32,
        );
        let _ignored =
            alias_blk.append_operation(llvm::store(raw, pw, p0, loc, LoadStoreOptions::new()));
        let _ignored =
            alias_blk.append_operation(llvm::store(raw, mw, p1, loc, LoadStoreOptions::new()));
    }
}

/// Maps comma-separated C-ABI parameter kind tags into MLIR [`Type`]s.
///
/// # Arguments
///
/// * `raw` - MLIR context reference.
/// * `specs` - Parameter ABI kind strings.
/// * `i32_ty` - `i32` MLIR type.
/// * `i64_ty` - `i64` MLIR type.
/// * `ptr_ty` - `!llvm.ptr` MLIR type.
pub(super) fn resolve_c_alias_param_types<'ctx>(
    raw: &'ctx melior::Context,
    specs: &[&str],
    i32_ty: Type<'ctx>,
    i64_ty: Type<'ctx>,
    ptr_ty: Type<'ctx>,
) -> Vec<Type<'ctx>> {
    let f32_ty: Type<'ctx> = Type::float32(raw);
    let f64_ty: Type<'ctx> = Type::float64(raw);
    let i128_ty: Type<'ctx> = IntegerType::new(raw, 128).into();
    specs
        .iter()
        .map(|s| match *s {
            "val_i32" | "val_u32" => i32_ty,
            "val_i64" | "val_dec64" => i64_ty,
            "val_dec128" => i128_ty,
            "val_f32" => f32_ty,
            "val_f64" => f64_ty,
            _ => ptr_ty,
        })
        .collect()
}
