//! Cohesive `state` submodule for `lower_from_hir`.

use super::driver_ext::register_udf_units_m12;
use super::storage_globals::{
    emit_perform_and_alter_globals, emit_program_or_para_body, scan_stmts_for_alter,
};
use super::{
    BodyExecContext, DeferredBssAction, DeferredBssRoot, EntryValuePool, LoweredPlaceView,
    LoweringUnitKind, ModuleLowerState, ProgramBodySharedEnv, ProgramBodySpec, ProgramLowerCtx,
    ProgramSymbolTables, RESERVED_C_SYMBOLS,
};
use crate::context::CobolMlirContext;
use crate::fast_decimal::FastDecimalLoweringPolicy;
use crate::ops::{CobolStorageOp, StorageKind};
use crate::storage_init::{
    ProgramStoragePlan, RootBackingKind, RootInitStrategy, build_program_storage_plan_with_owners,
    make_runtime_field_spec,
};
use crate::verifier::{VerifiedCobolMlirModule, verify_cobol_module};
use coblang_common::{CoblangError, FeatureTag, ProgramUnitId, Result, SourceSpan};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_dynload::{SymbolMangleStyle, mangle_program_symbol};
use coblang_hir::{HirProgram, HirStmt, HirStorageSection, HirType, ResolvedHirModule};
use coblang_rt_core::desc_codec::encode_field_spec;
use melior::ir::block::BlockLike;
use melior::ir::{Block, Location, Module, Operation, OperationRef, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

impl<'p, 'ctx> ProgramLowerCtx<'p, 'ctx, '_> {
    /// Returns `true` when lowering a `FUNCTION-ID` User-Defined Function body.
    #[must_use]
    pub(crate) const fn is_udf_unit(&self) -> bool {
        matches!(self.unit_kind, LoweringUnitKind::UserDefinedFunction)
    }
    /// Clones a standalone [`ProgramLowerCtx`] bound to `helper_entry_block` for synthesizing an outlined helper `func.func`.
    ///
    /// # Arguments
    ///
    /// * `helper_entry_block` - Entry block of the synthesized helper function.
    /// * `seed_anchor` - Anchor `arith.constant 0 : i32` operation at index 0 of `helper_entry_block`.
    /// * `fallback_val` - Dominated `0 : i32` SSA value produced by `seed_anchor`.
    pub(crate) fn for_outlined_helper<'h>(
        &self,
        helper_entry_block: &'h Block<'ctx>,
        seed_anchor: OperationRef<'ctx, 'h>,
        fallback_val: Value<'ctx, 'h>,
    ) -> ProgramLowerCtx<'p, 'ctx, 'h> {
        let mut init_pool = EntryValuePool::default();
        init_pool.i32_consts.insert(0, fallback_val);
        ProgramLowerCtx {
            prog: self.prog,
            pointer_width: self.pointer_width,
            target_endianness: self.target_endianness,
            rc_slot_sym: self.rc_slot_sym.clone(),
            idx_scratch_sym: self.idx_scratch_sym.clone(),
            return_code_item_id: self.return_code_item_id,
            storage: self.storage,
            cobol2014: self.cobol2014,
            local_children: self.local_children,
            canon_sym: self.canon_sym.clone(),
            body_ctx: self.body_ctx,
            unit_kind: LoweringUnitKind::Program,
            has_ec_tracking: false,
            has_ec_declaratives: false,
            active_proc_label: None,
            alterable_procs: self.alterable_procs,
            entry_block: helper_entry_block,
            seed_anchor,
            fallback_val,
            entry_pool: RefCell::new(init_pool),
            cond_stmt_span: std::cell::Cell::new(None),
            non_aliased_fast_items: BTreeSet::new(),
            hoisted_loop_decimals: RefCell::new(BTreeMap::new()),
        }
    }
}

/// Formats a [`SourceSpan`] as `file:line:col` for error diagnostics.
/// Resolves `span` into a strongly-typed [`coblang_common::SourceLocus`].
///
/// # Arguments
///
/// * `map` - Source map.
/// * `span` - Span to format.
pub(super) fn format_span_loc(map: &SourceMap, span: SourceSpan) -> coblang_common::SourceLocus {
    map.resolve_span(span).map_or_else(
        |_| {
            coblang_common::SourceLocus::new(
                format!("file#{}", span.file_id.as_u32()),
                coblang_common::LineNumber::from_zero_based(span.start.as_u32()),
                coblang_common::ColumnNumber::ONE,
            )
        },
        |loc| coblang_common::SourceLocus::from(&loc),
    )
}

/// Builds a [`CoblangError::UnimplementedFeature`] with resolved source location.
///
/// # Arguments
///
/// * `feature` - Taxonomy [`FeatureTag`] blocking lowering.
/// * `construct` - Human-readable construct description.
/// * `map` - Source map.
/// * `span` - Construct source span.
pub(crate) fn unimpl(
    feature: FeatureTag,
    construct: impl Into<String>,
    map: &SourceMap,
    span: SourceSpan,
) -> CoblangError {
    CoblangError::UnimplementedFeature {
        feature,
        construct: construct.into(),
        location: format_span_loc(map, span),
    }
}

/// Appends `op` to `block` and returns its first result (or `fallback` if zero results).
///
/// # Arguments
///
/// * `block` - Target MLIR block.
/// * `op` - Newly constructed operation.
/// * `fallback` - Dominated fallback SSA value.
pub(crate) fn append_val<'ctx, 'b>(
    block: &'b Block<'ctx>,
    op: Operation<'ctx>,
    fallback: Value<'ctx, 'b>,
) -> Value<'ctx, 'b> {
    block
        .append_operation(op)
        .result(0)
        .map_or(fallback, Into::into)
}

/// Appends a 2-result `op` to `block` and returns `(res0, res1)`.
///
/// # Arguments
///
/// * `block` - Target MLIR block.
/// * `op` - Two-result operation (`cobol.refmod` or `cobol.trim`).
/// * `fallback` - Dominated fallback SSA value.
pub(crate) fn append_val_pair<'ctx, 'b>(
    block: &'b Block<'ctx>,
    op: Operation<'ctx>,
    fallback: Value<'ctx, 'b>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let op_ref = block.append_operation(op);
    let r0 = op_ref.result(0).map_or(fallback, Into::into);
    let r1 = op_ref.result(1).map_or(fallback, Into::into);
    (r0, r1)
}

/// Lowers a validated [`ResolvedHirModule`] into a [`VerifiedCobolMlirModule`].
///
/// # Arguments
///
/// * `ctx` - Initialized [`CobolMlirContext`].
/// * `hir` - Semantic-checked [`ResolvedHirModule`].
/// * `source_map` - [`SourceMap`] for location attachment.
/// * `interner` - [`SymbolInterner`] for identifier decoding.
///
/// # Errors
///
/// Returns [`CoblangError::UnimplementedFeature`] for constructs scheduled for Milestones M8–M20,
/// [`CoblangError::HirLowering`] if the module has zero programs, or [`CoblangError::MlirVerification`]
/// if dialect verification fails.
pub fn lower_hir_to_cobol_mlir<'ctx>(
    ctx: &'ctx CobolMlirContext,
    hir: &ResolvedHirModule,
    source_map: &SourceMap,
    interner: &SymbolInterner,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    lower_hir_to_cobol_mlir_with_policy(
        ctx,
        hir,
        source_map,
        interner,
        FastDecimalLoweringPolicy::default(),
    )
}

/// Lowers a resolved HIR compilation group into a verified `cobol` MLIR module using an explicit [`FastDecimalLoweringPolicy`].
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `hir` - Resolved HIR module produced by `coblang-sema`.
/// * `source_map` - Source file map for diagnostic and MLIR debug locations.
/// * `interner` - Symbol interner resolving identifiers and decimal literals.
/// * `decimal_policy` - Policy controlling inline vs. module-outlined wide decimal helpers.
///
/// # Errors
///
/// Returns [`CoblangError::UnimplementedFeature`] for unsupported constructs,
/// [`CoblangError::HirLowering`] if the module has zero programs, or [`CoblangError::MlirVerification`]
/// if dialect verification fails.
pub fn lower_hir_to_cobol_mlir_with_policy<'ctx>(
    ctx: &'ctx CobolMlirContext,
    hir: &ResolvedHirModule,
    source_map: &SourceMap,
    interner: &SymbolInterner,
    decimal_policy: FastDecimalLoweringPolicy,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    if hir.0.programs.is_empty() && hir.0.classes.is_empty() && hir.0.functions.is_empty() {
        return Err(CoblangError::HirLowering {
            construct: coblang_common::HirConstructKind::HirModule,
            location: coblang_common::SourceLocus::synthetic("<module>"),
            message: String::from("compilation group contains zero PROGRAM-ID units"),
        });
    }

    let mut flattened: Vec<(&HirProgram, String)> = Vec::new();
    let mut sym_tables = ProgramSymbolTables {
        in_module_programs: BTreeMap::new(),
        program_symbols: BTreeMap::new(),
        alt_entry_symbols: BTreeMap::new(),
        used_syms: BTreeSet::new(),
    };
    let mut emitted_rc_roots = Vec::new();
    let mut udf_unit_ids = BTreeSet::new();

    for (root_idx, root_prog) in hir.0.programs.iter().enumerate() {
        let rc_sym = format!("__coblang_rc_{root_idx}");
        emitted_rc_roots.push((rc_sym.clone(), root_prog.span));
        collect_program_tree(
            root_prog,
            &rc_sym,
            interner,
            &mut sym_tables,
            &mut flattened,
        );
    }
    for (cls_idx, cls) in hir.0.classes.iter().enumerate() {
        let rc_sym = format!("__coblang_rc_cls_{cls_idx}");
        emitted_rc_roots.push((rc_sym.clone(), cls.span));
        for (meth_idx, meth_prog) in cls.methods.iter().enumerate() {
            let logical = format!("__OO_M_{cls_idx}_{meth_idx}");
            let canon = mangle_program_symbol(&logical, SymbolMangleStyle::CobolCanonical);
            let _ignored = sym_tables.used_syms.insert(canon.clone());
            sym_tables.in_module_programs.insert(logical, canon.clone());
            sym_tables
                .program_symbols
                .insert(meth_prog.id, (canon, String::new()));
            flattened.push((meth_prog, rc_sym.clone()));
        }
    }
    let mut udf_param_types = BTreeMap::new();
    register_udf_units_m12(
        &hir.0.functions,
        interner,
        &mut sym_tables,
        &mut emitted_rc_roots,
        &mut udf_unit_ids,
        &mut udf_param_types,
        &mut flattened,
    );
    let oo_regs =
        crate::lower_m20::prepare_oo_class_registrations(&hir.0.classes, source_map, interner)?;
    let m13_units: BTreeMap<ProgramUnitId, &coblang_hir::HirM13UnitSpec> =
        hir.0.m13_units.iter().map(|u| (u.unit_id, u)).collect();

    let has_oo = !oo_regs.is_empty();
    let mut state = ModuleLowerState {
        ctx,
        pointer_width: hir.0.pointer_width,
        target_endianness: hir.0.target_endianness,
        source_map,
        interner,
        module: Module::new(ctx.unknown_location()),
        in_module_programs: sym_tables.in_module_programs,
        program_symbols: sym_tables.program_symbols,
        alt_entry_symbols: sym_tables.alt_entry_symbols,
        const_pool: BTreeMap::new(),
        const_counter: 0,
        oo_regs,
        m20_scratch_counter: 0,
        m13_units,
        udf_unit_ids,
        udf_param_types,
        last_emitted_stmt_trace: None,
        m11_rules: RefCell::new(crate::lower_m11::ModuleM11UnitRules::default()),
        decimal_policy,
        outlined_decimal_helpers: BTreeSet::new(),
        next_async_task_id: 0,
        pending_async_helpers: Vec::new(),
        deferred_error: RefCell::new(None),
    };
    emit_module_shared_globals(has_oo, emitted_rc_roots, &mut state)?;

    for (prog, rc_sym) in flattened {
        lower_single_program(prog, &rc_sym, &mut state)?;
    }

    verify_cobol_module(state.module)
}

/// Emits module-wide OO startup guard, index scratch, and `RETURN-CODE` storage ops.
///
/// # Arguments
///
/// * `has_oo` - Whether the compilation group defines any `CLASS-ID` units.
/// * `emitted_rc_roots` - Root `(rc_sym, span)` list requiring 4-byte `RETURN-CODE` slots.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`CoblangError`] if emitting any module-level `cobol.storage` op fails.
pub(super) fn emit_module_shared_globals(
    has_oo: bool,
    emitted_rc_roots: Vec<(String, SourceSpan)>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    if has_oo {
        let tmp = std::mem::take(&mut state.oo_regs);
        let res = crate::lower_m20::emit_oo_guard_global(&tmp, state);
        state.oo_regs = tmp;
        keep_unit(res, state);
    }
    let idx_scratch_op = crate::ops::unwrap_built_op(
        CobolStorageOp {
            sym_name: "__coblang_idx_scratch",
            storage_kind: StorageKind::Working,
            byte_size: 8,
            alignment: 8,
            init_bytes: &[0; 8],
        }
        .build(state.ctx, state.ctx.unknown_location()),
        state.ctx.unknown_location(),
    );
    let _ignored = state.module.body().append_operation(idx_scratch_op);

    for (rc_sym, span) in emitted_rc_roots {
        let loc = state.loc(span)?;
        let rc_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &rc_sym,
                storage_kind: StorageKind::Working,
                byte_size: 4,
                alignment: 4,
                init_bytes: &[0, 0, 0, 0],
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = state.module.body().append_operation(rc_op);
    }
    finish_ok((), state)
}

/// Extracts a leading [`coblang_hir::HirAltEntrySpec`] from `para` if `para` begins with `ENTRY`.
///
/// # Arguments
///
/// * `para` - Paragraph to inspect.
#[must_use]
pub(super) fn find_para_alt_entry(
    para: &coblang_hir::HirParagraph,
) -> Option<&coblang_hir::HirAltEntrySpec> {
    for st in &para.statements {
        match st {
            HirStmt::AltEntry(spec) => return Some(spec.as_ref()),
            HirStmt::Sentence { body, .. } => {
                for inner in body {
                    if let HirStmt::AltEntry(spec) = inner {
                        return Some(spec.as_ref());
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Recursively collects `prog` and its nested subprograms with unique symbols and shared root `rc_slot_sym`.
///
/// # Arguments
///
/// * `prog` - Program node to visit.
/// * `rc_sym` - Root `RETURN-CODE` storage symbol inherited by contained programs.
/// * `interner` - Symbol interner.
/// * `tables` - Mutable [`ProgramSymbolTables`] tracking allocated symbols.
/// * `out` - Flattened `(program, rc_sym)` list.
pub(super) fn collect_program_tree<'a>(
    prog: &'a HirProgram,
    rc_sym: &str,
    interner: &SymbolInterner,
    tables: &mut ProgramSymbolTables,
    out: &mut Vec<(&'a HirProgram, String)>,
) {
    let orig = interner.resolve_original(prog.name).unwrap_or("PROG");
    let base_canon = mangle_program_symbol(orig, SymbolMangleStyle::CobolCanonical);
    let canon = if tables.used_syms.insert(base_canon.clone()) {
        base_canon
    } else {
        let unique = format!("{base_canon}_u{}", prog.id.as_u32());
        let _ignored = tables.used_syms.insert(unique.clone());
        unique
    };
    let candidate_alias = compute_raw_c_alias(orig);
    let raw_alias =
        if !candidate_alias.is_empty() && tables.used_syms.insert(candidate_alias.clone()) {
            candidate_alias
        } else {
            String::new()
        };

    let prog_enc = canon
        .strip_prefix("__coblang_prog_")
        .unwrap_or(&canon)
        .to_owned();
    tables
        .in_module_programs
        .entry(orig.trim().to_ascii_uppercase())
        .or_insert_with(|| canon.clone());
    tables.program_symbols.insert(prog.id, (canon, raw_alias));

    for para in &prog.procedures {
        if let Some(alt) = find_para_alt_entry(para) {
            let alt_orig = interner.resolve_original(alt.entry_name).unwrap_or("ENTRY");
            let alt_prog_mangled =
                mangle_program_symbol(alt_orig, SymbolMangleStyle::CobolCanonical);
            let alt_enc = alt_prog_mangled
                .strip_prefix("__coblang_prog_")
                .unwrap_or(&alt_prog_mangled);
            let alt_base = format!("__coblang_alt_{prog_enc}__{alt_enc}");
            let alt_canon = if tables.used_syms.insert(alt_base.clone()) {
                alt_base
            } else {
                let unique = format!(
                    "__coblang_alt_{prog_enc}_e{}_{}__{alt_enc}",
                    prog.id.as_u32(),
                    para.id.as_u32()
                );
                let _ignored = tables.used_syms.insert(unique.clone());
                unique
            };
            let alt_cand = compute_raw_c_alias(alt_orig);
            let alt_raw = if !alt_cand.is_empty() && tables.used_syms.insert(alt_cand.clone()) {
                alt_cand
            } else {
                String::new()
            };
            tables
                .in_module_programs
                .entry(alt_orig.trim().to_ascii_uppercase())
                .or_insert_with(|| alt_canon.clone());
            tables
                .alt_entry_symbols
                .insert((prog.id, para.id.as_u32()), (alt_canon, alt_raw));
        }
    }
    out.push((prog, String::from(rc_sym)));
    for child in &prog.nested {
        collect_program_tree(child, rc_sym, interner, tables, out);
    }
}

impl<'ctx> ModuleLowerState<'_, 'ctx> {
    /// Resolves `span` to an MLIR [`Location`].
    ///
    /// # Arguments
    ///
    /// * `span` - Source span.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `span` cannot be resolved in `source_map`.
    pub(crate) fn loc(&self, span: SourceSpan) -> Result<Location<'ctx>> {
        self.ctx.span_to_location(self.source_map, span)
    }

    /// Resolves `span` to an MLIR [`Location`], falling back to `unknown_location` when unmapped.
    ///
    /// # Arguments
    ///
    /// * `span` - Source span.
    #[must_use]
    pub(crate) fn loc_or_unknown(&self, span: SourceSpan) -> Location<'ctx> {
        let fallback = self.ctx.unknown_location();
        self.ctx
            .span_to_location(self.source_map, span)
            .unwrap_or(fallback)
    }

    /// Deduplicates and emits a read-only `cobol.storage` constant byte buffer, returning `(sym_name, actual_byte_len)`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Payload bytes (`""` allocates a 1-byte placeholder with returned len `0`).
    /// * `loc` - MLIR source location.
    pub(super) fn intern_const_bytes(
        &mut self,
        bytes: &[u8],
        loc: Location<'ctx>,
    ) -> (String, u32) {
        if let Some(existing) = self.const_pool.get(bytes) {
            return existing.clone();
        }
        let id = self.const_counter;
        self.const_counter = self.const_counter.saturating_add(1);
        let sym = format!("__coblang_const_{id}");
        let actual_len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let backing: &[u8] = if bytes.is_empty() { &[0] } else { bytes };
        let backing_len = u32::try_from(backing.len()).unwrap_or(1);
        let op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &sym,
                storage_kind: StorageKind::StaticConst,
                byte_size: backing_len,
                alignment: 1,
                init_bytes: backing,
            }
            .build(self.ctx, loc),
            loc,
        );
        let _ignored = self.module.body().append_operation(op);
        self.const_pool
            .insert(bytes.to_vec(), (sym.clone(), actual_len));
        (sym, actual_len)
    }

    /// Serializes and deduplicates `spec` into a `StaticConst` global, returning `(sym_name, byte_len)`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Runtime field specification.
    /// * `loc` - MLIR source location.
    pub(super) fn intern_field_spec(
        &mut self,
        spec: &coblang_rt_core::desc_codec::RuntimeFieldSpec,
        loc: Location<'ctx>,
    ) -> (String, u32) {
        let encoded = encode_field_spec(spec);
        self.intern_const_bytes(&encoded, loc)
    }

    /// Allocates a writable `Working` global slot of `byte_size` bytes for M20 inline returns/scratch.
    ///
    /// # Arguments
    ///
    /// * `byte_size` - Requested byte capacity for the scratch global.
    /// * `loc` - MLIR source location for the `cobol.storage` op.
    pub(crate) fn alloc_m20_scratch_global(
        &mut self,
        byte_size: u32,
        loc: Location<'ctx>,
    ) -> String {
        let id = self.m20_scratch_counter;
        self.m20_scratch_counter = self.m20_scratch_counter.saturating_add(1);
        let sym = format!("__coblang_m20_scratch_{id}");
        let sz = byte_size.max(8);
        let zeros = vec![0_u8; usize::try_from(sz).unwrap_or(8)];
        let op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &sym,
                storage_kind: StorageKind::Working,
                byte_size: sz,
                alignment: 8,
                init_bytes: &zeros,
            }
            .build(self.ctx, loc),
            loc,
        );
        let _ignored = self.module.body().append_operation(op);
        sym
    }
}

/// Unwraps `res` into `T`, recording the first error in `state.deferred_error` and returning `fallback`.
///
/// # Arguments
///
/// * `res` - Fallible lowering result.
/// * `fallback` - Dummy fallback value returned after deferring an error.
/// * `state` - Module lowering state recording the first [`CoblangError`].
pub(crate) fn keep_ok<T>(res: Result<T>, fallback: T, state: &ModuleLowerState<'_, '_>) -> T {
    match res {
        Ok(val) => val,
        Err(err) => {
            let _ignored: &mut CoblangError = state.deferred_error.borrow_mut().get_or_insert(err);
            fallback
        }
    }
}

/// Unwraps `res`, deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `res` - Fallible unit lowering result.
/// * `state` - Module lowering state recording the first [`CoblangError`].
pub(crate) fn keep_unit(res: Result<()>, state: &ModuleLowerState<'_, '_>) {
    keep_ok(res, (), state);
}

/// Returns `Ok(val)` unless `state.deferred_error` holds a deferred [`CoblangError`].
///
/// # Arguments
///
/// * `val` - Value produced by the lowering step.
/// * `state` - Module lowering state inspected for deferred errors.
///
/// # Errors
///
/// Returns the first deferred [`CoblangError`] recorded in `state.deferred_error`, if any.
pub(crate) fn finish_ok<T>(val: T, state: &ModuleLowerState<'_, '_>) -> Result<T> {
    state
        .deferred_error
        .borrow_mut()
        .take()
        .map_or(Ok(val), Err)
}

/// Builds a dummy [`LoweredPlaceView`] backed by `prog_ctx.fallback_val` for deferred-error paths.
///
/// # Arguments
///
/// * `prog_ctx` - Active program lowering context.
#[must_use]
pub(crate) const fn dummy_place_view<'ctx, 'b, 'e: 'b>(
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
) -> LoweredPlaceView<'ctx, 'b> {
    LoweredPlaceView {
        ptr: prog_ctx.fallback_val,
        len_i64: prog_ctx.fallback_val,
        spec: make_runtime_field_spec(HirType::Index, prog_ctx.prog.formatting),
        root_id: None,
    }
}

/// Resolves `span` to `(file_path, 1_based_line)`, defaulting to `("", 0)` when unmapped.
///
/// # Arguments
///
/// * `span` - Source span to resolve.
/// * `source_map` - Compilation source map.
#[must_use]
pub(crate) fn resolve_span_or_unknown(span: SourceSpan, source_map: &SourceMap) -> (String, u32) {
    source_map
        .resolve_span(span)
        .map_or_default(|r| (r.file_path, r.line.get()))
}

/// Computes a non-colliding raw C alias for `orig_name` (or `""` if reserved/invalid).
///
/// # Arguments
///
/// * `orig_name` - Original `PROGRAM-ID` spelling.
pub(super) fn compute_raw_c_alias(orig_name: &str) -> String {
    let alias = mangle_program_symbol(orig_name, SymbolMangleStyle::RawC);
    if RESERVED_C_SYMBOLS
        .iter()
        .any(|&reserved| reserved.eq_ignore_ascii_case(&alias))
    {
        String::new()
    } else {
        alias
    }
}

/// Emits `CobolStorageOp` globals for `storage` and returns `(optional_guard_sym, deferred_roots)`.
///
/// # Arguments
///
/// * `storage` - Solved program Working-Storage plan.
/// * `canon_sym` - Mangled program symbol name.
/// * `prog_loc` - Program MLIR location.
/// * `state` - Module-wide lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if emitting any `cobol.storage` global fails.
pub(super) fn emit_program_storage_globals(
    storage: &ProgramStoragePlan,
    canon_sym: &str,
    prog_loc: Location<'_>,
    state: &ModuleLowerState<'_, '_>,
) -> Result<(Option<String>, Vec<DeferredBssRoot>)> {
    let mut deferred_roots: Vec<DeferredBssRoot> = Vec::new();
    for root in &storage.roots {
        if root.backing == RootBackingKind::InheritedGlobalBuffer {
            continue;
        }
        if root.backing == RootBackingKind::IndirectBasePointer {
            let op = crate::ops::unwrap_built_op(
                CobolStorageOp {
                    sym_name: &root.sym_name,
                    storage_kind: StorageKind::Working,
                    byte_size: 48,
                    alignment: 8,
                    init_bytes: &[0; 48],
                }
                .build(state.ctx, prog_loc),
                prog_loc,
            );
            let _ignored = state.module.body().append_operation(op);
            continue;
        }
        if root.backing == RootBackingKind::ExternalPointer {
            let op = crate::ops::unwrap_built_op(
                CobolStorageOp {
                    sym_name: &root.sym_name,
                    storage_kind: StorageKind::Working,
                    byte_size: 8,
                    alignment: 8,
                    init_bytes: &[0; 8],
                }
                .build(state.ctx, prog_loc),
                prog_loc,
            );
            let _ignored = state.module.body().append_operation(op);
            continue;
        }
        let init_slice: &[u8] = match &root.init {
            RootInitStrategy::StaticImage(bytes) => bytes.as_slice(),
            RootInitStrategy::UniformFillBss {
                byte_size,
                fill_byte,
            } => {
                if *fill_byte != 0 {
                    deferred_roots.push(DeferredBssRoot {
                        sym_name: root.sym_name.clone(),
                        byte_size: *byte_size,
                        action: DeferredBssAction::UniformMemset(*fill_byte),
                    });
                }
                &[0]
            }
            RootInitStrategy::DeferredBss {
                byte_size,
                plan_bytes,
            } => {
                deferred_roots.push(DeferredBssRoot {
                    sym_name: root.sym_name.clone(),
                    byte_size: *byte_size,
                    action: DeferredBssAction::InitPlan(plan_bytes.clone()),
                });
                &[0]
            }
        };
        let op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &root.sym_name,
                storage_kind: StorageKind::Working,
                byte_size: root.byte_size.max(1),
                alignment: root.alignment,
                init_bytes: init_slice,
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(op);
    }

    let bss_guard_sym = if deferred_roots.is_empty() {
        None
    } else {
        let gsym = format!("__cobol_bss_guard_{canon_sym}");
        let g_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &gsym,
                storage_kind: StorageKind::Working,
                byte_size: 1,
                alignment: 1,
                init_bytes: &[0],
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(g_op);
        Some(gsym)
    };
    finish_ok((bss_guard_sym, deferred_roots), state)
}

/// Lowers one `HirProgram` (storage globals, main entry body, and paragraph helper ops).
///
/// # Arguments
///
/// * `prog` - Resolved HIR program.
/// * `rc_slot_sym` - Owning `RETURN-CODE` storage symbol.
/// * `state` - Module-wide lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if storage planning, global emission, or body lowering fails.
pub(super) fn lower_single_program(
    prog: &HirProgram,
    rc_slot_sym: &str,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    let (canon_sym, raw_alias) = state
        .program_symbols
        .get(&prog.id)
        .cloned()
        .unwrap_or_default();

    let storage = build_program_storage_plan_with_owners(
        prog,
        &canon_sym,
        &state.program_symbols,
        state.source_map,
        state.interner,
    )?;
    let prog_loc = state.loc(prog.span)?;
    let (bss_guard_sym, deferred_roots) = keep_ok(
        emit_program_storage_globals(&storage, &canon_sym, prog_loc, state),
        (None, Vec::new()),
        state,
    );

    let return_code_item_id = prog.data_items.iter().find_map(|item| {
        if item.section == HirStorageSection::SpecialRegister
            && item
                .name
                .and_then(|s| state.interner.resolve_canonical(s).ok())
                == Some("RETURN-CODE")
        {
            Some(item.id)
        } else {
            None
        }
    });

    let mut local_children = BTreeMap::new();
    for child in &prog.nested {
        let child_orig = state
            .interner
            .resolve_original(child.name)
            .unwrap_or("PROG");
        let (c_sym, _) = state
            .program_symbols
            .get(&child.id)
            .cloned()
            .unwrap_or_default();
        local_children.insert(child_orig.trim().to_ascii_uppercase(), c_sym);
    }

    let alterable_procs = collect_alterable_procs(prog);
    keep_unit(
        emit_perform_and_alter_globals(prog, &canon_sym, &alterable_procs, prog_loc, state),
        state,
    );
    let cobol2014_plan = crate::lower_cobol2014::UnitCobol2014Plan::from_program(prog);
    keep_unit(
        crate::lower_cobol2014::emit_unit_dyntbl_globals(
            &cobol2014_plan,
            &canon_sym,
            prog_loc,
            state,
        ),
        state,
    );

    let body_env = ProgramBodySharedEnv {
        prog,
        canon_sym: &canon_sym,
        return_code_item_id,
        storage: &storage,
        cobol2014: &cobol2014_plan,
        local_children: &local_children,
        alterable_procs: &alterable_procs,
    };

    emit_program_entry_and_paragraphs(
        (&canon_sym, &raw_alias, rc_slot_sym),
        bss_guard_sym
            .as_deref()
            .map(|g| (g, deferred_roots.as_slice())),
        &body_env,
        state,
    )
}

/// Emits the main program entry `CobolProgramOp`, optional `__cobol_proc_<sym>_entry`, and all paragraph helpers.
///
/// # Arguments
///
/// * `syms` - `(canon_sym, raw_alias, rc_slot_sym)` tuple.
/// * `bss_startup` - Optional `(guard_sym, deferred_roots)` for `.bss` tables `> 64 KiB`.
/// * `body_env` - Shared [`ProgramBodySharedEnv`].
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if entry, alternate entry, or paragraph lowering fails.
pub(super) fn emit_program_entry_and_paragraphs(
    syms: (&str, &str, &str),
    bss_startup: Option<(&str, &[DeferredBssRoot])>,
    body_env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    let (canon_sym, raw_alias, rc_slot_sym) = syms;
    let prog = body_env.prog;

    let normal_proc_limit = prog.fallthrough_limit_pid.map_or_else(
        || u32::try_from(prog.procedures.len()).unwrap_or(u32::MAX),
        coblang_common::ProcedureId::as_u32,
    );

    if normal_proc_limit == 0 {
        emit_program_or_para_body(
            &ProgramBodySpec {
                syms: (canon_sym, raw_alias, rc_slot_sym),
                stmts: &prog.entry_statements,
                trailing_range: None,
                body_ctx: BodyExecContext::ProgramEntry,
                bss_startup,
                span: prog.span,
            },
            body_env,
            state,
        )?;
    } else if prog.entry_statements.is_empty() {
        let end_bound = if prog.fallthrough_limit_pid.is_some() {
            normal_proc_limit - 1
        } else {
            u32::MAX
        };
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (canon_sym, raw_alias, rc_slot_sym),
                    stmts: &[],
                    trailing_range: Some((0, end_bound)),
                    body_ctx: BodyExecContext::ProgramEntry,
                    bss_startup,
                    span: prog.span,
                },
                body_env,
                state,
            ),
            state,
        );
    } else {
        let last_pid = normal_proc_limit - 1;
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (canon_sym, raw_alias, rc_slot_sym),
                    stmts: &[],
                    trailing_range: Some((u32::MAX, last_pid)),
                    body_ctx: BodyExecContext::ProgramEntry,
                    bss_startup,
                    span: prog.span,
                },
                body_env,
                state,
            ),
            state,
        );
        let entry_helper_sym = format!("__cobol_proc_{canon_sym}_entry");
        emit_program_or_para_body(
            &ProgramBodySpec {
                syms: (&entry_helper_sym, "", rc_slot_sym),
                stmts: &prog.entry_statements,
                trailing_range: None,
                body_ctx: BodyExecContext::EntryHelper,
                bss_startup: None,
                span: prog.span,
            },
            body_env,
            state,
        )?;
    }

    emit_all_paragraph_bodies(
        canon_sym,
        normal_proc_limit,
        rc_slot_sym,
        bss_startup,
        body_env,
        state,
    );
    emit_pending_async_helpers(rc_slot_sym, body_env, state)
}

/// Emits alternate `ENTRY` wrappers and `__cobol_proc_<sym>_<pid>` paragraph helpers for `body_env.prog`.
///
/// # Arguments
///
/// * `canon_sym` - Canonical owning program symbol.
/// * `normal_proc_limit` - First procedure ID excluded from normal fallthrough.
/// * `rc_slot_sym` - Owning `RETURN-CODE` storage symbol.
/// * `bss_startup` - Optional `(guard_sym, deferred_roots)` for `.bss` tables `> 64 KiB`.
/// * `body_env` - Shared [`ProgramBodySharedEnv`].
/// * `state` - Module lowering state.
pub(super) fn emit_all_paragraph_bodies(
    canon_sym: &str,
    normal_proc_limit: u32,
    rc_slot_sym: &str,
    bss_startup: Option<(&str, &[DeferredBssRoot])>,
    body_env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) {
    for para in &body_env.prog.procedures {
        keep_unit(
            emit_alt_entry_if_present(
                para,
                normal_proc_limit,
                rc_slot_sym,
                bss_startup,
                body_env,
                state,
            ),
            state,
        );
        let helper_sym = format!("__cobol_proc_{canon_sym}_{}", para.id.as_u32());
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (&helper_sym, "", rc_slot_sym),
                    stmts: &para.statements,
                    trailing_range: None,
                    body_ctx: BodyExecContext::Paragraph {
                        pid: para.id.as_u32(),
                        section_end: para.section_end.as_u32(),
                    },
                    bss_startup: None,
                    span: para.span,
                },
                body_env,
                state,
            ),
            state,
        );
    }
}

/// Drains `state.pending_async_helpers` queued by `CALL ... ASYNC` / `PERFORM ... ASYNC` into `() -> i32` helper functions.
///
/// # Arguments
///
/// * `rc_slot_sym` - Owning `RETURN-CODE` storage symbol.
/// * `body_env` - Shared program body environment.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering any queued async helper body fails.
pub(super) fn emit_pending_async_helpers(
    rc_slot_sym: &str,
    body_env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    while let Some((async_sym, async_stmts, async_sp)) = state.pending_async_helpers.pop() {
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (&async_sym, "", rc_slot_sym),
                    stmts: &async_stmts,
                    trailing_range: None,
                    body_ctx: BodyExecContext::EntryHelper,
                    bss_startup: None,
                    span: async_sp,
                },
                body_env,
                state,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Emits a callable `CobolProgramOp` when `para` begins with a [`coblang_hir::HirAltEntrySpec`].
///
/// # Arguments
///
/// * `para` - Paragraph being lowered.
/// * `normal_proc_limit` - Count of non-declarative paragraphs in `body_env.prog`.
/// * `rc_slot_sym` - Owning `RETURN-CODE` storage symbol.
/// * `bss_startup` - Optional `.bss` deferred initialization roots.
/// * `body_env` - Shared program body environment.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering the alternate entry body fails.
pub(super) fn emit_alt_entry_if_present(
    para: &coblang_hir::HirParagraph,
    normal_proc_limit: u32,
    rc_slot_sym: &str,
    bss_startup: Option<(&str, &[DeferredBssRoot])>,
    body_env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    let prog = body_env.prog;
    if let Some(alt) = find_para_alt_entry(para) {
        let (alt_canon, alt_raw) = state
            .alt_entry_symbols
            .get(&(prog.id, para.id.as_u32()))
            .cloned()
            .unwrap_or_default();
        let mut alt_prog = prog.clone();
        alt_prog.using_params.clone_from(&alt.using_params);
        let alt_env = ProgramBodySharedEnv {
            prog: &alt_prog,
            ..*body_env
        };
        let end_bound = if prog.fallthrough_limit_pid.is_some() {
            normal_proc_limit.saturating_sub(1)
        } else {
            u32::MAX
        };
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (&alt_canon, &alt_raw, rc_slot_sym),
                    stmts: &[],
                    trailing_range: Some((para.id.as_u32(), end_bound)),
                    body_ctx: BodyExecContext::ProgramEntry,
                    bss_startup,
                    span: alt.span,
                },
                &alt_env,
                state,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Scans `prog` for paragraphs modified by `ALTER` or containing a bare `GO TO.` statement.
///
/// # Arguments
///
/// * `prog` - Resolved HIR program.
pub(super) fn collect_alterable_procs(prog: &HirProgram) -> BTreeMap<u32, i32> {
    let mut alter_targets = BTreeSet::new();
    scan_stmts_for_alter(&prog.entry_statements, &mut alter_targets);
    for para in &prog.procedures {
        scan_stmts_for_alter(&para.statements, &mut alter_targets);
    }

    let mut map = BTreeMap::new();
    for para in &prog.procedures {
        let pid = para.id.as_u32();
        let has_bare_goto = para.statements.iter().any(|s| {
            matches!(
                s,
                HirStmt::Jump {
                    targets,
                    depending_on: None,
                    ..
                } if targets.is_empty()
            )
        });
        if alter_targets.contains(&pid) || has_bare_goto {
            let init_target = para
                .statements
                .iter()
                .find_map(|s| match s {
                    HirStmt::Jump {
                        targets,
                        depending_on: None,
                        ..
                    } => targets.first().and_then(|t| i32::try_from(t.as_u32()).ok()),
                    _ => None,
                })
                .unwrap_or(-1);
            map.insert(pid, init_target);
        }
    }
    map
}
