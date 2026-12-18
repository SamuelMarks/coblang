//! ISO/IEC 1989:2014 semantic analysis (`OCCURS DYNAMIC`, OO overloading, `RAISING`, `FUNCTION-POINTER`).

use std::collections::BTreeSet;

use coblang_common::{
    ByteOffset, DataItemId, DigitCount, LevelNumber, ScaleFactor, ScopeId, SourceSpan, StandardEra,
    SymbolId,
};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, SymbolInterner};
use coblang_hir::{
    BinaryEndianness, DataCategory, ExceptionCheckMask, HirCallArg, HirCallReturning,
    HirConstValue, HirDataItem, HirDecimalSign, HirDynamicTableSpec, HirExpr, HirFigurative,
    HirM12Arg, HirM12Callee, HirM12FunctionCall, HirOoCompartment, HirParagraph, HirPlace,
    HirRaisingSpec, HirRefMod, HirStmt, HirStorageSection, HirType, JustifiedSpec, Signedness,
    TruncationPolicy,
};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_syntax::ast::{
    CallArg, DataRef, DataRefModifier, DynamicOccursSpec, Expr, GlobalVisibility, OccursClause,
    ProcedureHeader, QualifiedName, RaisingTarget, RefModSpec, SubscriptItem, ValueAtom,
};

use crate::intrinsics::UdfUnitSignature;
use crate::layout::SolvedDataLayout;
use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat, resolve_place};
use crate::m20_xml_json_oo::{OoGroupCatalog, OoMethodSig, OoRepoTarget};
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};

/// Resolves or synthesizes the `CAPACITY` item for an `OCCURS DYNAMIC` dimension and records its [`HirDynamicTableSpec`].
///
/// # Arguments
///
/// * `table_dim` - `(table_id, dim_idx)` pair of the `OCCURS DYNAMIC` item.
/// * `occ` - Parsed [`OccursClause`].
/// * `ds` - Parsed [`DynamicOccursSpec`].
/// * `scope` - Active lexical [`ScopeId`].
/// * `out` - Mutable [`SolvedDataLayout`].
/// * `symtab_and_int` - `(symtab, interner)` tuple.
/// * `sink` - Compiler [`DiagnosticSink`].
pub(crate) fn bind_dynamic_capacity_table(
    table_dim: (DataItemId, usize),
    occ: &OccursClause,
    ds: &DynamicOccursSpec,
    scope: ScopeId,
    out: &mut SolvedDataLayout,
    symtab_and_int: (&mut SymbolTable, &mut SymbolInterner),
    sink: &mut DiagnosticSink,
) {
    let (table_id, dim_idx) = table_dim;
    let (symtab, interner) = symtab_and_int;
    if occ.depending_on.is_some() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(occ.span),
            String::from("`OCCURS DYNAMIC` cannot be combined with `DEPENDING ON`"),
        ));
    }
    if let (Some(lo), Some(hi)) = (ds.from, ds.to)
        && lo > hi
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ds.span),
            format!("invalid `OCCURS DYNAMIC` bounds (FROM {lo} TO {hi})"),
        ));
    }
    let min_from = ds.from.unwrap_or(0);
    let max_to = ds.to.unwrap_or(0);
    let cap_id = resolve_or_synthesize_capacity_item(
        table_id,
        ds.capacity_sym,
        min_from,
        ds.span,
        scope,
        out,
        (symtab, interner),
    );
    let elem_byte_len = attach_dynamic_cap_to_hierarchy(table_id, dim_idx, cap_id, &mut out.items);
    let init_prototype_bytes = if ds.initialized {
        build_dynamic_elem_prototype(table_id, elem_byte_len, &out.items, interner)
    } else {
        Vec::new()
    };
    let spec_idx = out.dynamic_tables.len();
    out.dynamic_tables.push(HirDynamicTableSpec {
        table_item: table_id,
        dim_index: dim_idx,
        capacity_item: cap_id,
        elem_byte_len: elem_byte_len.max(1),
        min_from,
        max_to,
        init_prototype_bytes,
        span: ds.span,
    });
    let _ignored = out.dyntbl_by_cap_item.insert(cap_id, table_id);
    let _ignored = out.dyntbl_by_table_item.insert(table_id, spec_idx);
}

/// Resolves an existing data item or synthesizes an implicit 8-byte binary integer `CAPACITY` item.
///
/// # Arguments
///
/// * `table_id` - Owning dynamic table [`DataItemId`].
/// * `cap_sym_opt` - Optional explicit `CAPACITY [IN] cap-name` symbol.
/// * `min_from` - Initial `FROM` floor capacity.
/// * `span` - Clause [`SourceSpan`].
/// * `scope` - Enclosing [`ScopeId`].
/// * `out` - Mutable [`SolvedDataLayout`].
/// * `symtab_and_int` - `(symtab, interner)` tuple.
fn resolve_or_synthesize_capacity_item(
    table_id: DataItemId,
    cap_sym_opt: Option<SymbolId>,
    min_from: u32,
    span: SourceSpan,
    scope: ScopeId,
    out: &mut SolvedDataLayout,
    symtab_and_int: (&mut SymbolTable, &mut SymbolInterner),
) -> DataItemId {
    let (symtab, interner) = symtab_and_int;
    if let Some(csym) = cap_sym_opt
        && let Some(ResolvedSymbol::DataItem(existing)) =
            symtab.resolve_symbol_silent(scope, csym, &[])
    {
        return existing;
    }
    let raw_sec = out
        .items
        .get(table_id.as_u32() as usize)
        .map_or(HirStorageSection::WorkingStorage, |it| it.section);
    let section = if raw_sec == HirStorageSection::LocalStorage {
        HirStorageSection::LocalStorage
    } else {
        HirStorageSection::WorkingStorage
    };
    let csym = cap_sym_opt.unwrap_or_else(|| {
        interner
            .intern(&format!("__DYN_CAP_{}", table_id.as_u32()))
            .unwrap_or(SymbolId::new(0))
    });
    let init_sym = interner.intern(&min_from.to_string()).ok();
    let new_id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
    let cap_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    out.items.push(HirDataItem {
        id: new_id,
        scope,
        name: Some(csym),
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section,
        ty: cap_ty,
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 8,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: init_sym.map(|text| HirConstValue::Decimal {
            text,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        }),
        span,
    });
    symtab.insert_symbol(
        scope,
        csym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(new_id),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    new_id
}

/// Binds `depending_on = Some(cap_id)` on `table_id` and all subordinate items inheriting `dim_idx`,
/// returning `table_id`'s single-element byte stride.
///
/// # Arguments
///
/// * `table_id` - Dynamic table [`DataItemId`].
/// * `dim_idx` - Zero-based dynamic dimension index.
/// * `cap_id` - Capacity [`DataItemId`].
/// * `items` - Solved [`HirDataItem`] arena.
fn attach_dynamic_cap_to_hierarchy(
    table_id: DataItemId,
    dim_idx: usize,
    cap_id: DataItemId,
    items: &mut [HirDataItem],
) -> u32 {
    let mut subtree = BTreeSet::new();
    let _ignored = subtree.insert(table_id);
    for it in items.iter() {
        if it.parent.is_some_and(|p| subtree.contains(&p)) {
            let _ignored = subtree.insert(it.id);
        }
    }
    let mut elem_stride = 1_u32;
    for it in items.iter_mut() {
        if subtree.contains(&it.id) {
            for d in it.dimensions.iter_mut().skip(dim_idx).take(1) {
                d.depending_on = Some(cap_id);
                if it.id == table_id {
                    elem_stride = d.element_byte_stride.max(1);
                }
            }
        }
    }
    elem_stride
}

/// Builds the 1-element default initializer byte buffer for an `OCCURS DYNAMIC ... INITIALIZED` table.
///
/// # Arguments
///
/// * `table_id` - Dynamic table [`DataItemId`].
/// * `elem_byte_len` - Single-element byte length.
/// * `items` - Solved [`HirDataItem`] arena.
/// * `interner` - Shared [`SymbolInterner`].
fn build_dynamic_elem_prototype(
    table_id: DataItemId,
    elem_byte_len: u32,
    items: &[HirDataItem],
    interner: &SymbolInterner,
) -> Vec<u8> {
    let sz = usize::try_from(elem_byte_len.max(1)).unwrap_or(1);
    let mut buf = vec![b' '; sz];
    let base_off = items
        .get(table_id.as_u32() as usize)
        .map_or(0, |root| root.byte_offset.as_u32());
    let mut subtree = BTreeSet::new();
    let _ignored = subtree.insert(table_id);
    for it in items {
        if it.parent.is_some_and(|p| subtree.contains(&p)) {
            let _ignored = subtree.insert(it.id);
        }
    }
    for it in items {
        if !subtree.contains(&it.id) || matches!(it.ty, HirType::Group { .. }) {
            continue;
        }
        let rel = usize::try_from(it.byte_offset.as_u32().saturating_sub(base_off)).unwrap_or(0);
        let len = usize::try_from(it.ty.static_byte_size().max(1)).unwrap_or(1);
        buf.get_mut(rel..rel.saturating_add(len).min(sz))
            .into_iter()
            .for_each(|dst| {
                fill_elementary_init_slice(dst, &it.ty, it.initial_value.as_ref(), interner);
            });
    }
    buf
}

/// Fills one elementary field slice `dst` inside an `INITIALIZED` dynamic-table element prototype.
///
/// # Arguments
///
/// * `dst` - Target byte slice for the elementary field.
/// * `ty` - Elementary [`HirType`].
/// * `init` - Optional `VALUE` [`HirConstValue`].
/// * `interner` - Shared [`SymbolInterner`].
fn fill_elementary_init_slice(
    dst: &mut [u8],
    ty: &HirType,
    init: Option<&HirConstValue>,
    interner: &SymbolInterner,
) {
    match init {
        Some(HirConstValue::Bytes(b)) => {
            dst.fill(b' ');
            for (d, &s) in dst.iter_mut().zip(b.iter()) {
                *d = s;
            }
        }
        Some(HirConstValue::Decimal { text, .. }) => {
            let raw = interner.resolve_original(*text).unwrap_or("0").trim();
            let digits = raw.trim_start_matches(['+', '-']);
            if matches!(ty, HirType::BinaryInt { .. }) {
                let n = raw.parse::<i64>().unwrap_or(0);
                let le = n.to_ne_bytes();
                for (d, &s) in dst.iter_mut().zip(le.iter()) {
                    *d = s;
                }
            } else {
                dst.fill(b'0');
                let skip = dst.len().saturating_sub(digits.len());
                for (d, s) in dst.iter_mut().skip(skip).zip(digits.bytes()) {
                    *d = s;
                }
            }
        }
        _ => {
            if matches!(
                ty,
                HirType::BinaryInt { .. } | HirType::Pointer | HirType::ProgramPointer
            ) {
                dst.fill(0);
            } else if ty.category() == DataCategory::Numeric {
                dst.fill(b'0');
            } else {
                dst.fill(b' ');
            }
        }
    }
}

/// Marks every receiving [`HirPlace`] referencing an `OCCURS DYNAMIC` table (or subordinate item) with
/// [`ExceptionCheckMask::DYN_TABLE_WRITE`] and prepends [`coblang_hir::HirM20Stmt::DynTableInit`] entries.
///
/// # Arguments
///
/// * `layout` - Solved [`SolvedDataLayout`].
/// * `entry_stmts` - Mutable unit `entry_statements`.
/// * `procedures` - Mutable unit [`HirParagraph`] list.
pub(crate) fn finalize_unit_dynamic_tables(
    layout: &SolvedDataLayout,
    entry_stmts: &mut Vec<HirStmt>,
    procedures: &mut [HirParagraph],
) {
    if layout.dynamic_tables.is_empty() {
        return;
    }
    let mut dyn_members = BTreeSet::new();
    for spec in &layout.dynamic_tables {
        let _ignored = dyn_members.insert(spec.table_item);
    }
    for it in &layout.items {
        if it.parent.is_some_and(|p| dyn_members.contains(&p)) {
            let _ignored = dyn_members.insert(it.id);
        }
    }
    mark_writes_in_stmt_slice(entry_stmts, &dyn_members);
    for para in procedures {
        mark_writes_in_stmt_slice(&mut para.statements, &dyn_members);
    }
    let mut init_stmts = Vec::with_capacity(layout.dynamic_tables.len() + entry_stmts.len());
    for spec in &layout.dynamic_tables {
        init_stmts.push(HirStmt::M20(Box::new(
            coblang_hir::HirM20Stmt::DynTableInit(Box::new(spec.clone())),
        )));
    }
    init_stmts.append(entry_stmts);
    *entry_stmts = init_stmts;
}

/// Prepends [`coblang_hir::HirM20Stmt::UnitRaisingContract`] to `entry_stmts` when `raising_opt` is `Some`.
///
/// # Arguments
///
/// * `raising_opt` - Optional resolved [`HirRaisingSpec`].
/// * `entry_stmts` - Mutable unit `entry_statements`.
pub(crate) fn prepend_optional_raising_contract(
    raising_opt: Option<HirRaisingSpec>,
    entry_stmts: &mut Vec<HirStmt>,
) {
    if let Some(rspec) = raising_opt {
        entry_stmts.insert(
            0,
            HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::UnitRaisingContract(
                Box::new(rspec),
            ))),
        );
    }
}

/// Recursively sets [`ExceptionCheckMask::DYN_TABLE_WRITE`] on receiving places inside `stmts`.
///
/// # Arguments
///
/// * `stmts` - Mutable [`HirStmt`] slice.
/// * `dyn_members` - Set of dynamic-table and subordinate [`DataItemId`]s.
fn mark_writes_in_stmt_slice(stmts: &mut [HirStmt], dyn_members: &BTreeSet<DataItemId>) {
    let mark = |pl: &mut HirPlace| {
        if dyn_members.contains(&pl.item) {
            pl.check_mask = pl.check_mask.union(ExceptionCheckMask::DYN_TABLE_WRITE);
        }
    };
    for stmt in stmts {
        match stmt {
            HirStmt::Move { dst, .. } => mark(dst),
            HirStmt::AssignArith {
                targets,
                on_size_error,
                not_on_size_error,
                ..
            } => {
                for (pl, _) in targets {
                    mark(pl);
                }
                mark_writes_in_stmt_slice(on_size_error, dyn_members);
                mark_writes_in_stmt_slice(not_on_size_error, dyn_members);
            }
            HirStmt::DivideRemainder(s) => {
                mark(&mut s.quotient.0);
                mark(&mut s.remainder);
                mark_writes_in_stmt_slice(&mut s.on_size_error, dyn_members);
                mark_writes_in_stmt_slice(&mut s.not_on_size_error, dyn_members);
            }
            HirStmt::If {
                then_body,
                else_body,
                ..
            } => {
                mark_writes_in_stmt_slice(then_body, dyn_members);
                mark_writes_in_stmt_slice(else_body, dyn_members);
            }
            HirStmt::Loop {
                body, cycle_step, ..
            } => {
                mark_writes_in_stmt_slice(body, dyn_members);
                mark_writes_in_stmt_slice(cycle_step, dyn_members);
            }
            HirStmt::Sentence { body, .. } => {
                mark_writes_in_stmt_slice(body, dyn_members);
            }
            other => mark_writes_in_io_or_call_stmt(other, dyn_members),
        }
    }
}

/// Marks receiving places on `CALL`, `READ INTO`, `ACCEPT`, `STRING`, `UNSTRING`, and `JSON PARSE` statements.
///
/// # Arguments
///
/// * `stmt` - Mutable [`HirStmt`].
/// * `dyn_members` - Set of dynamic-table and subordinate [`DataItemId`]s.
fn mark_writes_in_io_or_call_stmt(stmt: &mut HirStmt, dyn_members: &BTreeSet<DataItemId>) {
    let mark = |pl: &mut HirPlace| {
        if dyn_members.contains(&pl.item) {
            pl.check_mask = pl.check_mask.union(ExceptionCheckMask::DYN_TABLE_WRITE);
        }
    };
    match stmt {
        HirStmt::Call(c) => {
            for arg in &mut c.args {
                if let HirCallArg::ByReference(pl) = arg {
                    mark(pl);
                }
            }
            if let HirCallReturning::Place(pl) = &mut c.returning {
                mark(pl);
            }
            mark_writes_in_stmt_slice(&mut c.on_exception, dyn_members);
            mark_writes_in_stmt_slice(&mut c.not_on_exception, dyn_members);
        }
        HirStmt::FileRead(r) => {
            mark_writes_in_stmt_slice(&mut r.into_moves, dyn_members);
            mark_writes_in_stmt_slice(&mut r.on_condition, dyn_members);
            mark_writes_in_stmt_slice(&mut r.not_on_condition, dyn_members);
        }
        HirStmt::Accept(a) => {
            if let coblang_hir::HirAcceptTarget::Place(pl) = &mut a.target {
                mark(pl);
            }
        }
        HirStmt::StringVerb(s) => mark(&mut s.into),
        HirStmt::Unstring(u) => {
            for d in &mut u.targets {
                mark(&mut d.into);
            }
        }
        HirStmt::M20(m) => {
            if let coblang_hir::HirM20Stmt::JsonParse(jp) = m.as_mut() {
                mark(&mut jp.destination);
            }
        }
        _ => {}
    }
}

/// Validates and lowers `SET fp TO [ENTRY | FUNCTION | ADDRESS OF FUNCTION] target` for a `USAGE FUNCTION-POINTER` item.
///
/// # Arguments
///
/// * `fp_id` - Target `FUNCTION-POINTER` [`DataItemId`].
/// * `entry` - Right-hand function/entry AST [`Expr`].
/// * `span` - Enclosing `SET` statement span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn resolve_and_validate_set_fn_ptr_entry(
    fp_id: DataItemId,
    entry: &Expr,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirExpr {
    let mut target_canon = None;
    let bare_fn_sym = match entry {
        Expr::Data(dref) if dref.name.qualifiers.is_empty() && dref.subscripts.is_empty() => {
            Some((dref.name.base, dref.span))
        }
        Expr::FunctionCall {
            name,
            args,
            refmod: None,
            span: fsp,
            ..
        } if args.is_empty() => Some((*name, *fsp)),
        _ => None,
    };
    if let Some((base_sym, sym_sp)) = bare_fn_sym {
        if ctx.repo_scope.program_imports.contains_key(&base_sym) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(sym_sp),
                String::from("cannot bind `USAGE FUNCTION-POINTER` to a `PROGRAM` prototype"),
            ));
        } else if let Some((_, ext_key, _)) = ctx.repo_scope.udf_imports.get(&base_sym) {
            target_canon = Some(ext_key.to_ascii_uppercase());
        } else {
            let c = ctx.interner.resolve_canonical(base_sym).unwrap_or("");
            if ctx.udf_sigs.contains_key(c) {
                target_canon = Some(c.to_owned());
            }
        }
    } else if let Expr::Literal {
        atom: ValueAtom::String { bytes, .. },
        ..
    } = entry
    {
        target_canon = Some(String::from_utf8_lossy(bytes).trim().to_ascii_uppercase());
    }

    if let Some(&proto_sym) = ctx.layout.fn_ptr_prototypes.get(&fp_id) {
        validate_fn_ptr_target_against_proto(proto_sym, target_canon.as_deref(), span, ctx);
    }

    if let Some(ext_upper) = target_canon {
        return HirExpr::Const {
            value: HirConstValue::Bytes(ext_upper.into_bytes()),
            span,
        };
    }
    lower_expr_with_cat(entry, ctx).0
}

/// Resolves a `USAGE FUNCTION-POINTER` prototype [`SymbolId`] to its uppercase external UDF lookup key.
///
/// # Arguments
///
/// * `proto_sym` - Declared prototype [`SymbolId`].
/// * `ctx` - Shared [`UnitLowerCtx`].
fn resolve_fn_proto_lookup_key(proto_sym: SymbolId, ctx: &UnitLowerCtx<'_>) -> String {
    ctx.repo_scope.udf_imports.get(&proto_sym).map_or_else(
        || {
            ctx.interner
                .resolve_canonical(proto_sym)
                .unwrap_or("")
                .to_owned()
        },
        |(_, k, _)| k.to_ascii_uppercase(),
    )
}

/// Checks compatibility between a `FUNCTION-POINTER`'s declared prototype `proto_sym` and target function `target_canon`.
///
/// # Arguments
///
/// * `proto_sym` - Declared prototype [`SymbolId`].
/// * `target_canon` - Optional resolved uppercase target UDF key.
/// * `span` - `SET` statement span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_fn_ptr_target_against_proto(
    proto_sym: SymbolId,
    target_canon: Option<&str>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let proto_orig = ctx
        .interner
        .resolve_original(proto_sym)
        .unwrap_or("prototype");
    let proto_key = resolve_fn_proto_lookup_key(proto_sym, ctx);
    let Some(proto_sig) = ctx.udf_sigs.get(&proto_key) else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(span),
            format!("unknown function prototype '{proto_orig}' on `USAGE FUNCTION-POINTER`"),
        ));
        return;
    };
    let Some(tkey) = target_canon else {
        return;
    };
    let Some(target_sig) = ctx.udf_sigs.get(tkey) else {
        return;
    };
    if !udf_signatures_compatible(proto_sig, target_sig) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "function '{tkey}' signature does not match `FUNCTION-POINTER` prototype '{proto_orig}'"
            ),
        ));
    }
}

/// Returns `true` when two [`UdfUnitSignature`]s have compatible parameter arities, `STRONG` types, and return types.
///
/// # Arguments
///
/// * `lhs` - Expected prototype [`UdfUnitSignature`].
/// * `rhs` - Candidate function [`UdfUnitSignature`].
fn udf_signatures_compatible(lhs: &UdfUnitSignature, rhs: &UdfUnitSignature) -> bool {
    lhs.param_count == rhs.param_count
        && lhs.param_strong_types == rhs.param_strong_types
        && lhs.return_strong_type == rhs.return_strong_type
        && lhs.return_cat == rhs.return_cat
}

/// Validates `SET fp_dst TO ptr_src` pointer-to-pointer copying when either side is a `USAGE FUNCTION-POINTER`.
///
/// # Arguments
///
/// * `dst_id` - Destination pointer [`DataItemId`].
/// * `src_id` - Source pointer [`DataItemId`].
/// * `span` - `SET` statement span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn validate_fn_ptr_to_fn_ptr_copy(
    dst_id: DataItemId,
    src_id: DataItemId,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let dst_is_fp = ctx.layout.fn_ptr_items.contains(&dst_id);
    let src_is_fp = ctx.layout.fn_ptr_items.contains(&src_id);
    let has_proto = ctx.layout.fn_ptr_prototypes.contains_key(&dst_id)
        || ctx.layout.fn_ptr_prototypes.contains_key(&src_id);
    if dst_is_fp != src_is_fp && (has_proto || ctx.dialect.is_strict_standard_cobol()) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from(
                "cannot mix `USAGE FUNCTION-POINTER` with `POINTER` or `PROGRAM-POINTER` in `SET`",
            ),
        ));
        return;
    }
    if let Some(&dst_proto) = ctx.layout.fn_ptr_prototypes.get(&dst_id) {
        let Some(&src_proto) = ctx.layout.fn_ptr_prototypes.get(&src_id) else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from(
                    "cannot assign untyped `FUNCTION-POINTER` to prototyped `FUNCTION-POINTER`",
                ),
            ));
            return;
        };
        let dk = resolve_fn_proto_lookup_key(dst_proto, ctx);
        let sk = resolve_fn_proto_lookup_key(src_proto, ctx);
        if dk != sk
            && let (Some(dsig), Some(ssig)) = (ctx.udf_sigs.get(&dk), ctx.udf_sigs.get(&sk))
            && !udf_signatures_compatible(dsig, ssig)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("incompatible `FUNCTION-POINTER` prototypes in `SET`"),
            ));
        }
    }
}

/// Attempts to lower `FUNCTION fp(args...)` when `name` resolves to a `USAGE FUNCTION-POINTER` data item.
///
/// # Arguments
///
/// * `name` - Invoked function/pointer [`SymbolId`].
/// * `raw_args` - AST call argument list.
/// * `refmod` - Optional reference modification [`RefModSpec`].
/// * `span` - Call expression [`SourceSpan`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn try_lower_fn_ptr_invocation(
    name: SymbolId,
    raw_args: &[SubscriptItem],
    refmod: Option<&RefModSpec>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(HirExpr, DataCategory)> {
    let ResolvedSymbol::DataItem(fp_id) = ctx.symtab.resolve_symbol_silent(ctx.scope, name, &[])?
    else {
        return None;
    };
    if !ctx.layout.fn_ptr_items.contains(&fp_id) {
        return None;
    }
    let fp_dref = DataRef {
        modifier: DataRefModifier::Plain,
        name: QualifiedName {
            base: name,
            qualifiers: Vec::new(),
            span,
        },
        subscripts: Vec::new(),
        refmod: None,
        span,
    };
    let orig_name = ctx
        .interner
        .resolve_original(name)
        .unwrap_or("function-pointer")
        .to_owned();
    let proto_sig = ctx.layout.fn_ptr_prototypes.get(&fp_id).and_then(|&psym| {
        ctx.udf_sigs
            .get(&resolve_fn_proto_lookup_key(psym, ctx))
            .cloned()
    });
    let (return_ty, return_cat, param_count, param_strong, proto_external) = proto_sig.map_or_else(
        || {
            (
                HirType::Alphanumeric {
                    byte_len: 64,
                    justified: JustifiedSpec::Left,
                },
                DataCategory::Alphanumeric,
                usize::MAX,
                Vec::new(),
                None,
            )
        },
        |sig| {
            (
                sig.return_ty,
                sig.return_cat,
                sig.param_count,
                sig.param_strong_types,
                Some(sig.external_name),
            )
        },
    );
    if param_count != usize::MAX && raw_args.len() > param_count {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "FUNCTION-POINTER '{orig_name}' expects at most {param_count} arguments, found {}",
                raw_args.len()
            ),
        ));
    }
    let hir_args = lower_fn_ptr_args(raw_args, &param_strong, ctx);
    let hir_rm = refmod.map(|rm| HirRefMod {
        offset: Box::new(lower_expr_with_cat(&rm.offset, ctx).0),
        length: rm
            .length
            .as_ref()
            .map(|l| Box::new(lower_expr_with_cat(l, ctx).0)),
    });
    let location_sym = ctx.current_location_prefix_sym();
    resolve_place(&fp_dref, ctx).map(|fp_place| {
        (
            HirExpr::M12Call(Box::new(HirM12FunctionCall {
                callee: HirM12Callee::FunctionPointer {
                    ptr_place: Box::new(fp_place),
                    proto_external,
                },
                args: hir_args,
                return_ty,
                refmod: hir_rm,
                location_sym,
                span,
            })),
            return_cat,
        )
    })
}

/// Lowers and `STRONG`-typechecks arguments passed to an indirect `FUNCTION-POINTER` invocation.
///
/// # Arguments
///
/// * `raw_args` - AST [`SubscriptItem`] slice.
/// * `param_strong` - Expected nominal `STRONG` types from the bound prototype.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn lower_fn_ptr_args(
    raw_args: &[SubscriptItem],
    param_strong: &[Option<String>],
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirM12Arg> {
    let mut out = Vec::with_capacity(raw_args.len());
    for (idx, item) in raw_args.iter().enumerate() {
        let formal_strong = param_strong.get(idx).and_then(Option::as_deref);
        match item {
            SubscriptItem::AllWildcard(sp) => {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(*sp),
                    String::from("ALL subscript is not permitted as a function-pointer argument"),
                ));
            }
            SubscriptItem::Expr(expr) => {
                if let Expr::Data(dref) = expr
                    && dref.name.qualifiers.is_empty()
                    && dref.subscripts.is_empty()
                    && ctx.interner.resolve_canonical(dref.name.base).unwrap_or("") == "OMITTED"
                {
                    out.push(HirM12Arg::Omitted);
                } else {
                    let arg_hir = lower_expr_with_cat(expr, ctx).0;
                    let actual_strong = crate::typecheck::resolve_hir_expr_strong_type(
                        &arg_hir,
                        &ctx.layout.items,
                        ctx.udf_sigs,
                        ctx.interner,
                    );
                    crate::typecheck::validate_strong_typedef_pair(
                        actual_strong.as_deref(),
                        formal_strong,
                        "FUNCTION-POINTER",
                        expr.span(),
                        ctx.sink,
                    );
                    out.push(HirM12Arg::Expr(arg_hir));
                }
            }
        }
    }
    out
}

/// Resolves and validates an ISO-2014 `PROCEDURE DIVISION ... RAISING ...` header into a [`HirRaisingSpec`].
///
/// # Arguments
///
/// * `header` - Parsed [`ProcedureHeader`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn resolve_unit_raising_spec(
    header: &ProcedureHeader,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirRaisingSpec> {
    let r_span = header.raising_span?;
    let mut ec_codes = Vec::new();
    let mut oo_classes = Vec::new();
    for target in &header.raising {
        match target {
            RaisingTarget::Last(_) => {
                if !ec_codes.contains(&0) {
                    ec_codes.push(0);
                }
            }
            RaisingTarget::Condition { ec_sym, span } => {
                let canon = ctx.interner.resolve_canonical(*ec_sym).unwrap_or("");
                if canon == "EC-ALL" {
                    if !ec_codes.contains(&0) {
                        ec_codes.push(0);
                    }
                } else if let Ok(ec) = ExceptionCode::from_cobol_name(canon) {
                    let id = ec.to_abi_id();
                    if !ec_codes.contains(&id) {
                        ec_codes.push(id);
                    }
                } else {
                    let orig = ctx.interner.resolve_original(*ec_sym).unwrap_or(canon);
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0004UndefinedSymbol,
                        Some(*span),
                        format!("unknown exception condition '{orig}' in `RAISING` clause"),
                    ));
                }
            }
            RaisingTarget::ExceptionObject {
                class_sym, span, ..
            } => {
                let canon = ctx.interner.resolve_canonical(*class_sym).unwrap_or("");
                let resolved = match ctx.oo_repo.by_internal.get(canon) {
                    Some(OoRepoTarget::Class(ext) | OoRepoTarget::Interface(ext)) => {
                        Some(ext.to_ascii_uppercase())
                    }
                    _ => ctx
                        .oo_catalog
                        .classes_by_ext
                        .get(canon)
                        .or_else(|| ctx.oo_catalog.interfaces_by_ext.get(canon))
                        .map(|info| info.external_name.to_ascii_uppercase()),
                };
                if let Some(ext_cls) = resolved {
                    if !oo_classes.contains(&ext_cls) {
                        oo_classes.push(ext_cls);
                    }
                } else {
                    let orig = ctx.interner.resolve_original(*class_sym).unwrap_or(canon);
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0004UndefinedSymbol,
                        Some(*span),
                        format!(
                            "unknown exception CLASS or INTERFACE '{orig}' in `RAISING` clause"
                        ),
                    ));
                }
            }
        }
    }
    Some(HirRaisingSpec {
        ec_codes,
        oo_classes,
        span: r_span,
    })
}

/// Encodes a deterministic overload-disambiguation tag from an [`OoMethodSig`]'s formal parameters.
///
/// # Arguments
///
/// * `sig` - Extracted [`OoMethodSig`].
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
pub(crate) fn encode_oo_param_sig_tag(sig: &OoMethodSig, interner: &SymbolInterner) -> String {
    if sig.param_types.is_empty() {
        return String::from("0");
    }
    let mut parts = Vec::with_capacity(sig.param_types.len());
    for idx in 0..sig.param_types.len() {
        if let Some(Some(strong)) = sig.param_strong_types.get(idx) {
            parts.push(format!("STR:{strong}"));
            continue;
        }
        if let Some(Some((opt_csym, mods))) = sig.param_oo_refs.get(idx) {
            let cname = opt_csym
                .and_then(|s| interner.resolve_canonical(s).ok())
                .unwrap_or("*");
            let ftag = match mods.compartment {
                coblang_syntax::ast::ObjectRefTargetCompartment::Object => "OBJ",
                coblang_syntax::ast::ObjectRefTargetCompartment::FactoryOf => "FAC",
            };
            parts.push(format!("{ftag}:{cname}"));
            continue;
        }
        let cat_tag = sig
            .param_types
            .get(idx)
            .map_or("ANY", |ty| match ty.category() {
                DataCategory::Numeric => "NUM",
                DataCategory::Alphanumeric | DataCategory::Alphabetic => "ALPHA",
                DataCategory::National => "NAT",
                DataCategory::BooleanBit => "BIT",
                DataCategory::ObjectReference => "OBJ:*",
                DataCategory::Pointer => "PTR",
                _ => "OTHER",
            });
        parts.push(String::from(cat_tag));
    }
    parts.join("|")
}

/// Checks ISO-2002 vs ISO-2014 method-overloading legality when inserting an overload into a class/interface.
///
/// # Arguments
///
/// * `overloads` - Existing `(dispatch_name, OoMethodSig)` list for `(compartment, method_name)`.
/// * `base_name` - Uppercase canonical method name.
/// * `sig_tag` - Encoded parameter signature tag from [`encode_oo_param_sig_tag`].
/// * `sig` - Extracted [`OoMethodSig`].
/// * `span` - `METHOD-ID` source span.
/// * `dialect_and_sink` - `(is_pre_2014_std, sink)` tuple.
pub(crate) fn validate_and_record_oo_overload(
    overloads: &mut Vec<(String, OoMethodSig)>,
    base_name: &str,
    sig_tag: &str,
    sig: OoMethodSig,
    span: SourceSpan,
    dialect_and_sink: (bool, &mut DiagnosticSink),
) {
    let (is_pre_2014_std, sink) = dialect_and_sink;
    let dispatch_name = format!("{base_name}__OVL__{sig_tag}");
    if !overloads.is_empty() {
        if is_pre_2014_std {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!("overloading METHOD-ID '{base_name}' does not conform to active dialect"),
            ));
        } else if overloads.iter().any(|(d, _)| d == &dispatch_name) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("duplicate overloaded METHOD-ID '{base_name}' with identical parameter signature"),
            ));
        }
    }
    overloads.push((dispatch_name, sig));
}

/// Returns `true` when strict standard COBOL prior to `COBOL-2014` is active.
///
/// # Arguments
///
/// * `dialect` - Active [`coblang_diag::DialectConfig`].
#[must_use]
pub(crate) fn is_pre_cobol2014_standard(dialect: &coblang_diag::DialectConfig) -> bool {
    dialect.is_strict_standard_cobol()
        && dialect
            .base_dialect
            .standard_era()
            .is_some_and(|e| e < StandardEra::Cobol2014)
}

/// Resolves the best-matching overloaded OO method `(dispatch_name, OoMethodSig)` for an `INVOKE` or inline `::` call.
///
/// # Arguments
///
/// * `cls_and_meth` - `(cls_ext, method_canon)` pair.
/// * `pref_comp` - Preferred [`HirOoCompartment`].
/// * `ast_args` - AST [`CallArg`] slice.
/// * `hir_args` - Lowered [`HirCallArg`] slice.
/// * `span` - Invocation span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn resolve_best_oo_method_overload<'a>(
    cls_and_meth: (&str, &str),
    pref_comp: Option<HirOoCompartment>,
    ast_args: &[CallArg],
    hir_args: &[HirCallArg],
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'a>,
) -> Option<(String, &'a OoMethodSig)> {
    let (cls_ext, m_canon) = cls_and_meth;
    let candidates = collect_inherited_overloads(cls_ext, m_canon, pref_comp, ctx.oo_catalog);
    if candidates.is_empty() {
        return ctx
            .oo_catalog
            .lookup_method(cls_ext, m_canon, pref_comp)
            .map(|s| (m_canon.to_owned(), s));
    }
    if let [(dname, sig)] = candidates.as_slice() {
        return Some((dname.clone(), *sig));
    }
    let mut best_score = -1_i32;
    let mut best: Option<(String, &'a OoMethodSig)> = None;
    let mut ambiguous = false;
    for (dname, sig) in candidates {
        if let Some(score) = score_oo_overload_candidate(sig, ast_args, hir_args, ctx) {
            if score > best_score {
                best_score = score;
                best = Some((dname, sig));
                ambiguous = false;
            } else if score == best_score {
                ambiguous = true;
            }
        }
    }
    if ambiguous {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("ambiguous call to overloaded method '{m_canon}' on '{cls_ext}'"),
        ));
    } else if best.is_none() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("no matching overload for method '{m_canon}' on '{cls_ext}'"),
        ));
    }
    best
}

/// Collects all visible `(dispatch_name, &OoMethodSig)` overloads of `m_canon` across `cls_ext` and its ancestors.
///
/// # Arguments
///
/// * `cls_ext` - External class or interface name.
/// * `m_canon` - Canonical uppercase method name.
/// * `pref_comp` - Preferred compartment.
/// * `catalog` - Group [`OoGroupCatalog`].
fn collect_inherited_overloads<'a>(
    cls_ext: &str,
    m_canon: &str,
    pref_comp: Option<HirOoCompartment>,
    catalog: &'a OoGroupCatalog,
) -> Vec<(String, &'a OoMethodSig)> {
    let mut out = Vec::new();
    let mut seen_dispatch = BTreeSet::new();
    let mut visited_cls = BTreeSet::new();
    collect_overloads_rec(
        cls_ext,
        m_canon,
        pref_comp,
        catalog,
        &mut visited_cls,
        &mut seen_dispatch,
        &mut out,
    );
    out
}

/// Recursive helper walking `INHERITS` ancestors while letting derived overrides shadow identical `dispatch_name`s.
///
/// # Arguments
///
/// * `cls_ext` - Current class/interface external name.
/// * `m_canon` - Canonical uppercase method name.
/// * `pref_comp` - Preferred compartment.
/// * `catalog` - Group [`OoGroupCatalog`].
/// * `visited_cls` - Cycle-guard set.
/// * `seen_dispatch` - Already-collected `dispatch_name`s.
/// * `out` - Output candidate list.
fn collect_overloads_rec<'a>(
    cls_ext: &str,
    m_canon: &str,
    pref_comp: Option<HirOoCompartment>,
    catalog: &'a OoGroupCatalog,
    visited_cls: &mut BTreeSet<String>,
    seen_dispatch: &mut BTreeSet<String>,
    out: &mut Vec<(String, &'a OoMethodSig)>,
) {
    let key = cls_ext.to_ascii_uppercase();
    if !visited_cls.insert(key.clone()) {
        return;
    }
    let Some(info) = catalog
        .classes_by_ext
        .get(&key)
        .or_else(|| catalog.interfaces_by_ext.get(&key))
    else {
        return;
    };
    let comps: &[HirOoCompartment] = match pref_comp {
        Some(HirOoCompartment::Factory) => &[HirOoCompartment::Factory],
        Some(HirOoCompartment::Object) => &[HirOoCompartment::Object],
        None => &[HirOoCompartment::Object, HirOoCompartment::Factory],
    };
    for &c in comps {
        if let Some(list) = info.method_overloads.get(&(c, m_canon.to_owned())) {
            for (dname, sig) in list {
                if seen_dispatch.insert(dname.clone()) {
                    out.push((dname.clone(), sig));
                }
            }
        }
    }
    for parent in &info.parent_names {
        collect_overloads_rec(
            parent,
            m_canon,
            pref_comp,
            catalog,
            visited_cls,
            seen_dispatch,
            out,
        );
    }
}

/// Scores an [`OoMethodSig`] candidate against actual `INVOKE` arguments (`None` if incompatible).
///
/// # Arguments
///
/// * `sig` - Candidate [`OoMethodSig`].
/// * `ast_args` - AST [`CallArg`] slice.
/// * `hir_args` - Lowered [`HirCallArg`] slice.
/// * `ctx` - Shared [`UnitLowerCtx`].
fn score_oo_overload_candidate(
    sig: &OoMethodSig,
    ast_args: &[CallArg],
    hir_args: &[HirCallArg],
    ctx: &UnitLowerCtx<'_>,
) -> Option<i32> {
    if ast_args.len() > sig.param_optional.len() {
        return None;
    }
    for (idx, &is_opt) in sig.param_optional.iter().enumerate() {
        if !is_opt && matches!(ast_args.get(idx), None | Some(CallArg::Omitted(_))) {
            return None;
        }
    }
    let mut score = 10_i32;
    for (idx, hir_a) in hir_args.iter().enumerate() {
        let arg_expr = match hir_a {
            HirCallArg::Omitted => {
                score += 1;
                continue;
            }
            HirCallArg::ByReference(pl) => HirExpr::Place(pl.clone()),
            HirCallArg::ByContent(e) | HirCallArg::ByValue(e) => e.clone(),
        };
        let formal_strong = sig.param_strong_types.get(idx).and_then(Option::as_deref);
        let actual_strong = crate::typecheck::resolve_hir_expr_strong_type(
            &arg_expr,
            &ctx.layout.items,
            ctx.udf_sigs,
            ctx.interner,
        );
        if formal_strong != actual_strong.as_deref() {
            return None;
        }
        if formal_strong.is_some() {
            score += 5;
            continue;
        }
        score += score_single_non_strong_param(sig, idx, &arg_expr, ctx)?;
    }
    Some(score)
}

/// Scores compatibility of a single non-`STRONG` actual argument `arg_expr` against formal parameter `idx` of `sig`.
///
/// # Arguments
///
/// * `sig` - Candidate [`OoMethodSig`].
/// * `idx` - Zero-based parameter index.
/// * `arg_expr` - Actual lowered [`HirExpr`].
/// * `ctx` - Shared [`UnitLowerCtx`].
fn score_single_non_strong_param(
    sig: &OoMethodSig,
    idx: usize,
    arg_expr: &HirExpr,
    ctx: &UnitLowerCtx<'_>,
) -> Option<i32> {
    if let Some(Some((opt_csym, mods))) = sig.param_oo_refs.get(idx) {
        let actual_oo = crate::oo_iso2002::infer_hir_expr_oo_ref_type(arg_expr, ctx)?;
        if actual_oo.is_null {
            return Some(1);
        }
        if actual_oo.modifiers.compartment != mods.compartment {
            return None;
        }
        let formal_cls = opt_csym.and_then(|s| crate::oo_iso2002::resolve_class_sym_ext(s, ctx));
        return match (formal_cls, actual_oo.class_ext) {
            (None, _) => Some(1),
            (Some(fc), Some(ac)) if fc == ac => Some(4),
            (Some(fc), Some(ac))
                if mods.polymorphism == coblang_syntax::ast::ObjectRefPolymorphism::Polymorphic
                    && crate::oo_iso2002::is_oo_subtype(
                        &ac,
                        &fc,
                        mods.compartment,
                        ctx.oo_catalog,
                    ) =>
            {
                Some(2)
            }
            _ => None,
        };
    }
    let formal_cat = sig
        .param_types
        .get(idx)
        .map_or(DataCategory::Alphanumeric, HirType::category);
    let actual_cat = infer_approx_hir_expr_cat(arg_expr);
    if formal_cat == actual_cat {
        Some(3)
    } else if matches!(
        (formal_cat, actual_cat),
        (
            DataCategory::Alphanumeric | DataCategory::Alphabetic,
            DataCategory::Alphanumeric | DataCategory::Alphabetic
        )
    ) {
        Some(2)
    } else {
        None
    }
}

/// Infers the [`DataCategory`] of a lowered [`HirExpr`] for ISO-2014 method overload resolution.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
const fn infer_approx_hir_expr_cat(expr: &HirExpr) -> DataCategory {
    match expr {
        HirExpr::Place(pl) => pl.effective_ty.category(),
        HirExpr::Const { value, .. } => match value {
            HirConstValue::Bytes(_) => DataCategory::Alphanumeric,
            HirConstValue::NationalBytes(_) => DataCategory::National,
            HirConstValue::Utf8Bytes(_) => DataCategory::Utf8,
            HirConstValue::Decimal { .. } | HirConstValue::Float(_) => DataCategory::Numeric,
            HirConstValue::Figurative(fig) => match fig {
                HirFigurative::Zero => DataCategory::Numeric,
                HirFigurative::Null => DataCategory::ObjectReference,
                _ => DataCategory::Alphanumeric,
            },
        },
        HirExpr::M12Call(c) => c.return_ty.category(),
        HirExpr::M20(m) => match &**m {
            coblang_hir::HirM20Expr::OoSelf { .. } => DataCategory::ObjectReference,
            coblang_hir::HirM20Expr::OoInlineInvoke(inv) => inv.return_ty.category(),
            coblang_hir::HirM20Expr::Bit(_) => DataCategory::BooleanBit,
        },
        HirExpr::AddressOf(_) => DataCategory::Pointer,
        HirExpr::Neg(_)
        | HirExpr::Binary { .. }
        | HirExpr::LengthOf(_)
        | HirExpr::CallFunction { .. } => DataCategory::Numeric,
    }
}
