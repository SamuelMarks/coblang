//! Cohesive `lower_io_verbs` submodule for `m14_fileio`.

use super::indexed_keys::end_token_span;
use super::lower_sort_merge::{match_indexed_key_slot, match_split_key_alias};
use super::{FileResolveEnv, ResolvedIndexedKeys};
use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat, resolve_place};
use crate::symbols::{ResolvedSymbol, SymbolTable};
use coblang_common::{
    ByteOffset, DataItemId, FileConnectorId, ProcedureId, ProgramUnitId, ScaleFactor, ScopeId,
    SourceSpan, SymbolId,
};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, SymbolInterner, WarningGroup};
use coblang_hir::{
    DataCategory, HirAltKeySpec, HirAltKeySuppression, HirAssignSpec, HirConnectorKind,
    HirConnectorSharing, HirConstValue, HirDataItem, HirDeclRef, HirDeclarativeFileKey,
    HirDeclarativeRule, HirDeclarativeTrigger, HirExpr, HirFileAccessMode, HirFileConnector,
    HirFileDeclSet, HirFileOrganization, HirFileRetrySpec, HirGlobalFlag, HirLinageClause,
    HirLinageParam, HirOpenMode, HirReadMode,
};
use coblang_syntax::ast::{
    AccessMode, AltKeySuppression, DataRef, DeclarativeSection, Expr, FileControlEntry,
    FileOrganization, FileRetryPhrase, GlobalVisibility, LinageSpec, SameAreaKind, UseClause,
};
use std::collections::BTreeMap;

/// Emits `FILE COLLATING SEQUENCE` unfinished and non-alphanumeric key warnings on `INDEXED` keys.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `cs_sym` - File-level collating sequence alphabet [`SymbolId`].
/// * `keys` - Resolved [`ResolvedIndexedKeys`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_file_collating_sequence_keys(
    sel: &FileControlEntry,
    cs_sym: SymbolId,
    keys: &ResolvedIndexedKeys,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let end_sp = end_token_span(sel.span);
    let col_span = sel.syntax_meta.collating_span.unwrap_or(end_sp);
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::Unfinished,
        Some(col_span),
        String::from(
            "handling of FILE COLLATING SEQUENCE is unfinished; implementation is likely to be changed",
        ),
    ));
    let cs_lbl = fenv.interner.resolve_original(cs_sym).unwrap_or("EBCDIC");
    let check_single_keys = sel
        .record_key
        .as_ref()
        .filter(|rk| rk.split_name.is_none())
        .into_iter()
        .flat_map(|_| keys.primary_key_items.iter())
        .chain(
            keys.alternate_keys
                .iter()
                .filter(|ak| ak.split_name.is_none())
                .flat_map(|ak| ak.key_items.iter()),
        );
    for kit in check_single_keys.filter_map(|&kid| fenv.layout.items.get(kid.as_u32() as usize)) {
        let overridden = kit.name.is_some_and(|nm| {
            sel.syntax_meta
                .key_collating_clauses
                .iter()
                .any(|&(k, ..)| k == nm)
        });
        if !overridden
            && !matches!(
                kit.ty.category(),
                DataCategory::Alphanumeric | DataCategory::Alphabetic | DataCategory::Group
            )
        {
            let key_lbl = kit
                .name
                .and_then(|s| fenv.interner.resolve_original(s).ok())
                .unwrap_or("key");
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(kit.span),
                format!(
                    "FILE COLLATING SEQUENCE '{cs_lbl}' is ignored for non-alphanumeric key '{key_lbl}'"
                ),
            ));
        }
    }
}

/// Emits per-key `COLLATING SEQUENCE OF <key>` unfinished and non-alphanumeric key warnings.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `keys` - Resolved [`ResolvedIndexedKeys`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_per_key_collating_clauses(
    sel: &FileControlEntry,
    keys: &ResolvedIndexedKeys,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    for &(key_sym, alpha_sym, kcol_sp) in &sel.syntax_meta.key_collating_clauses {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(kcol_sp),
            String::from(
                "handling of KEY COLLATING SEQUENCE is unfinished; implementation is likely to be changed",
            ),
        ));
        let is_split = sel
            .record_key
            .as_ref()
            .is_some_and(|rk| rk.split_name == Some(key_sym))
            || keys
                .alternate_keys
                .iter()
                .any(|ak| ak.split_name == Some(key_sym));
        if !is_split
            && let Some(kit) = keys
                .primary_key_items
                .iter()
                .chain(
                    keys.alternate_keys
                        .iter()
                        .flat_map(|ak| ak.key_items.iter()),
                )
                .filter_map(|&kid| fenv.layout.items.get(kid.as_u32() as usize))
                .find(|it| it.name == Some(key_sym))
            && !matches!(
                kit.ty.category(),
                DataCategory::Alphanumeric | DataCategory::Alphabetic | DataCategory::Group
            )
        {
            let alpha_lbl = fenv
                .interner
                .resolve_original(alpha_sym)
                .unwrap_or("EBCDIC");
            let key_lbl = fenv.interner.resolve_original(key_sym).unwrap_or("key");
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(kcol_sp),
                format!(
                    "KEY COLLATING SEQUENCE '{alpha_lbl}' is ignored for non-alphanumeric key '{key_lbl}'"
                ),
            ));
        }
    }
}

/// Resolves `SUPPRESS WHEN [ALL] lit` into [`HirAltKeySuppression`].
///
/// # Arguments
///
/// * `sup` - AST suppression clause.
/// * `key_len` - Total byte length of the alternate key.
/// * `interner` - Symbol interner.
pub(super) fn resolve_suppression(
    sup: AltKeySuppression,
    key_len: u32,
    interner: &SymbolInterner,
) -> HirAltKeySuppression {
    match sup {
        AltKeySuppression::WhenAll(sym) => {
            let b = resolve_single_figurative_or_char(sym, interner);
            HirAltKeySuppression::WhenAllByte(b)
        }
        AltKeySuppression::WhenLiteral(sym) => {
            let canon = interner.resolve_canonical(sym).unwrap_or("");
            figurative_fill_byte(canon).map_or_else(
                || {
                    let raw = interner.resolve_original(sym).unwrap_or("");
                    let prefix: Vec<u8> = raw
                        .as_bytes()
                        .iter()
                        .copied()
                        .take(key_len as usize)
                        .collect();
                    HirAltKeySuppression::WhenExactBytes(prefix)
                },
                HirAltKeySuppression::WhenAllByte,
            )
        }
    }
}

/// Resolves `LINAGE` AST parameters and attaches the per-FD `LINAGE-COUNTER` register.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `lin` - AST [`LinageSpec`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_linage_clause(
    fc_id: FileConnectorId,
    lin: &LinageSpec,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<HirLinageClause> {
    let counter_item = fenv
        .layout
        .fd_linage_counters
        .iter()
        .find_map(|&(fid, cid)| (fid == fc_id).then_some(cid))?;
    let body = resolve_linage_param(&lin.body_lines, lin.span, fenv, sink)
        .unwrap_or(HirLinageParam::Static(60));
    let footing = lin
        .footing_at
        .as_ref()
        .and_then(|p| resolve_linage_param(p, lin.span, fenv, sink));
    let top = lin
        .lines_at_top
        .as_ref()
        .and_then(|p| resolve_linage_param(p, lin.span, fenv, sink));
    let bottom = lin
        .lines_at_bottom
        .as_ref()
        .and_then(|p| resolve_linage_param(p, lin.span, fenv, sink));
    Some(HirLinageClause {
        body,
        footing,
        top,
        bottom,
        counter_item,
    })
}

/// Resolves a `LINAGE` parameter (`Vec<SymbolId>`) as an integer literal or `DataItemId`.
///
/// # Arguments
///
/// * `syms` - Parsed integer token or qualified data-item path.
/// * `span` - Clause span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_linage_param(
    syms: &[SymbolId],
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<HirLinageParam> {
    let &first = syms.first()?;
    if syms.len() == 1
        && let Some(n) = fenv
            .interner
            .resolve_original(first)
            .ok()
            .and_then(|raw| raw.parse::<u32>().ok())
    {
        return Some(HirLinageParam::Static(n));
    }
    resolve_path_item(syms, span, fenv, sink).map(HirLinageParam::Dynamic)
}

/// Links `01` records of files sharing a `SAME RECORD AREA` clause onto the canonical group root,
/// rebasing their `byte_offset`s onto `r0.byte_offset` so all member records occupy identical bytes.
///
/// # Arguments
///
/// * `same_areas` - AST `SAME [RECORD] AREA` clauses.
/// * `connectors` - Resolved unit [`HirFileConnector`]s.
/// * `items_mut` - Mutable program data-item arena.
pub(super) fn apply_same_record_areas(
    same_areas: &[coblang_syntax::ast::SameAreaClause],
    connectors: &mut [HirFileConnector],
    items_mut: &mut [HirDataItem],
) {
    for clause in same_areas {
        if clause.kind != SameAreaKind::RecordArea {
            continue;
        }
        let mut member_ids = Vec::new();
        for &fsym in &clause.files {
            if let Some(fid) = connectors.iter().find(|fc| fc.name == fsym).map(|fc| fc.id) {
                member_ids.push(fid);
            }
        }
        let Some(&canon_id) = member_ids.iter().min() else {
            continue;
        };
        let canon_rec0 = connectors
            .iter()
            .find(|fc| fc.id == canon_id)
            .and_then(|fc| fc.records.first().copied());
        let target_base = canon_rec0
            .and_then(|r0| items_mut.get(r0.as_u32() as usize))
            .map_or(0, |it| it.byte_offset.as_u32());
        for fc in connectors.iter_mut() {
            if member_ids.contains(&fc.id) {
                fc.record_area_group = canon_id;
                if let Some(r0) = canon_rec0 {
                    for &rid in &fc.records {
                        if rid != r0 {
                            rebase_record_subtree(rid, r0, target_base, items_mut);
                        }
                    }
                }
            }
        }
    }
}

/// Sets `rid.redefines = Some(r0)` and shifts `rid` plus all descendant items to start at `target_base`.
///
/// # Arguments
///
/// * `rid` - Aliased `01` record [`DataItemId`].
/// * `r0` - Canonical `01` record [`DataItemId`].
/// * `target_base` - Byte offset of `r0`.
/// * `items_mut` - Mutable program data-item arena.
pub(super) fn rebase_record_subtree(
    rid: DataItemId,
    r0: DataItemId,
    target_base: u32,
    items_mut: &mut [HirDataItem],
) {
    let Some(old_base) = items_mut.get_mut(rid.as_u32() as usize).map(|rit| {
        let ob = rit.byte_offset.as_u32();
        rit.redefines = Some(r0);
        ob
    }) else {
        return;
    };
    let mut stack = vec![rid];
    while let Some(cid) = stack.pop() {
        items_mut
            .get_mut(cid.as_u32() as usize)
            .into_iter()
            .for_each(|it| {
                let rel = it.byte_offset.as_u32().saturating_sub(old_base);
                it.byte_offset = ByteOffset::new(target_base.saturating_add(rel));
                stack.extend_from_slice(&it.children);
            });
    }
}

/// Resolves a `Vec<SymbolId>` qualified path to a [`DataItemId`].
///
/// # Arguments
///
/// * `path` - Leaf + ancestor qualifier symbols.
/// * `span` - Diagnostic span.
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_path_item(
    path: &[SymbolId],
    span: SourceSpan,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<DataItemId> {
    let (&base, quals) = path.split_first()?;
    match fenv
        .symtab
        .resolve_symbol(fenv.scope, base, quals, span, fenv.interner, sink)?
    {
        ResolvedSymbol::DataItem(id) => Some(id),
        _ => None,
    }
}

/// Resolves a file or `SD` `COLLATING SEQUENCE` symbol to a `HirProgram::alphabets` index
///
/// (falling back to `prog_collating_seq` only for `SD` connectors, or `-fdefault-file-colseq=EBCDIC`
/// for `INDEXED` files using `usize::MAX - 1` as a sentinel for built-in `EBCDIC`).
///
/// # Arguments
///
/// * `col_sym` - Optional explicit alphabet symbol.
/// * `kind` - Connector kind (`Fd` vs `Sd`).
/// * `organization` - Resolved [`HirFileOrganization`].
/// * `fenv` - Shared file resolution context.
pub(super) fn resolve_collation_index(
    col_sym: Option<SymbolId>,
    kind: HirConnectorKind,
    organization: HirFileOrganization,
    fenv: &FileResolveEnv<'_>,
) -> Option<usize> {
    if let Some(sym) = col_sym {
        if let Some(idx) = fenv.alphabets.iter().position(|a| a.name == sym) {
            return Some(idx);
        }
        return if fenv.interner.resolve_canonical(sym).unwrap_or("") == "EBCDIC" {
            Some(usize::MAX - 1)
        } else {
            None
        };
    }
    if kind == HirConnectorKind::Sd {
        fenv.prog_collating_seq
    } else if organization == HirFileOrganization::Indexed
        && fenv.dialect.default_file_colseq == coblang_diag::DefaultColSeqMode::Ebcdic
    {
        Some(usize::MAX - 1)
    } else {
        None
    }
}

/// Resolves `PADDING CHARACTER IS ...` to a single fill byte (`b' '` by default).
///
/// # Arguments
///
/// * `pad_sym` - Optional padding literal/figurative symbol.
/// * `interner` - Symbol interner.
pub(super) fn resolve_padding_byte(pad_sym: Option<SymbolId>, interner: &SymbolInterner) -> u8 {
    pad_sym.map_or(b' ', |sym| resolve_single_figurative_or_char(sym, interner))
}

/// Resolves a figurative constant or 1-char literal symbol to its single ASCII byte.
///
/// # Arguments
///
/// * `sym` - Literal or figurative symbol.
/// * `interner` - Symbol interner.
pub(super) fn resolve_single_figurative_or_char(sym: SymbolId, interner: &SymbolInterner) -> u8 {
    let canon = interner.resolve_canonical(sym).unwrap_or("");
    if let Some(b) = figurative_fill_byte(canon) {
        return b;
    }
    interner
        .resolve_original(sym)
        .ok()
        .and_then(|s| s.bytes().next())
        .unwrap_or(b' ')
}

/// Maps COBOL figurative constant canonical names to their single-byte ASCII value.
///
/// # Arguments
///
/// * `canon` - Uppercase canonical symbol string.
pub(super) fn figurative_fill_byte(canon: &str) -> Option<u8> {
    match canon {
        "SPACE" | "SPACES" => Some(b' '),
        "ZERO" | "ZEROS" | "ZEROES" => Some(b'0'),
        "LOW-VALUE" | "LOW-VALUES" => Some(0x00),
        "HIGH-VALUE" | "HIGH-VALUES" => Some(0xFF),
        "QUOTE" | "QUOTES" => Some(b'"'),
        _ => None,
    }
}

/// Maps AST [`FileOrganization`] to [`HirFileOrganization`].
///
/// # Arguments
///
/// * `org` - AST organization.
pub(super) const fn map_organization(org: FileOrganization) -> HirFileOrganization {
    match org {
        FileOrganization::Sequential => HirFileOrganization::Sequential,
        FileOrganization::LineSequential => HirFileOrganization::LineSequential,
        FileOrganization::Relative => HirFileOrganization::Relative,
        FileOrganization::Indexed => HirFileOrganization::Indexed,
    }
}

/// Maps AST [`AccessMode`] to [`HirFileAccessMode`].
///
/// # Arguments
///
/// * `acc` - AST access mode.
pub(super) const fn map_access_mode(acc: AccessMode) -> HirFileAccessMode {
    match acc {
        AccessMode::Sequential => HirFileAccessMode::Sequential,
        AccessMode::Random => HirFileAccessMode::Random,
        AccessMode::Dynamic => HirFileAccessMode::Dynamic,
    }
}

/// Builds active [`HirDeclarativeRule`]s for a unit (local rules followed by inherited `GLOBAL` rules).
///
/// # Arguments
///
/// * `declaratives` - AST `DECLARATIVES` sections of the unit.
/// * `first_decl_pid` - Starting `ProcedureId` of the first declarative section.
/// * `inherited_rules` - `USE GLOBAL` rules inherited from enclosing programs.
/// * `files` - Resolved unit [`HirFileConnector`]s.
/// * `env_args` - `(unit_id, scope, symtab, interner, sink)`.
pub fn build_unit_declarative_rules(
    declaratives: &[DeclarativeSection],
    first_decl_pid: u32,
    inherited_rules: &[HirDeclarativeRule],
    files: &[HirFileConnector],
    env_args: (
        ProgramUnitId,
        ScopeId,
        &SymbolTable,
        &SymbolInterner,
        &mut DiagnosticSink,
    ),
) -> Vec<HirDeclarativeRule> {
    let (unit_id, scope, symtab, interner, sink) = env_args;
    let mut rules = Vec::new();
    let mut pid = first_decl_pid;

    for decl in declaratives {
        let para_cnt = u32::try_from(decl.paragraphs.len()).unwrap_or(0);
        let target = HirDeclRef {
            owner_unit: unit_id,
            proc_start: ProcedureId::new(pid),
            proc_end: ProcedureId::new(pid.saturating_add(para_cnt)),
        };
        pid = pid.saturating_add(1).saturating_add(para_cnt);

        let UseClause::AfterException { global, targets } = &decl.use_clause else {
            continue;
        };
        let visibility = match global {
            GlobalVisibility::Local => HirGlobalFlag::Local,
            GlobalVisibility::Global => HirGlobalFlag::Global,
        };
        if let [tsym] = targets.as_slice()
            && let Some(mode) =
                parse_open_mode_word(interner.resolve_canonical(*tsym).unwrap_or(""))
        {
            rules.push(HirDeclarativeRule {
                target,
                visibility,
                trigger: HirDeclarativeTrigger::OpenMode(mode),
            });
            continue;
        }

        let mut fkeys = Vec::new();
        for &tsym in targets {
            let canon = interner.resolve_canonical(tsym).unwrap_or("");
            if parse_open_mode_word(canon).is_some()
                || canon.starts_with("EC-")
                || canon.starts_with("__OO_EXC_OBJ__:")
            {
                continue;
            }
            if let Some(fc) = symtab
                .resolve_symbol(scope, tsym, &[], decl.span, interner, sink)
                .and_then(|rs| match rs {
                    ResolvedSymbol::File(fid) => files.get(fid.as_u32() as usize),
                    _ => None,
                })
            {
                fkeys.push(connector_to_decl_key(fc));
            }
        }
        if !fkeys.is_empty() {
            rules.push(HirDeclarativeRule {
                target,
                visibility,
                trigger: HirDeclarativeTrigger::Files(fkeys),
            });
        }
    }

    for inh in inherited_rules {
        if inh.visibility == HirGlobalFlag::Global {
            rules.push(inh.clone());
        }
    }
    rules
}

/// Maps `"INPUT"`, `"OUTPUT"`, `"I-O"`, `"EXTEND"` to [`HirOpenMode`].
///
/// # Arguments
///
/// * `word` - Uppercase canonical word.
pub(super) fn parse_open_mode_word(word: &str) -> Option<HirOpenMode> {
    match word {
        "INPUT" => Some(HirOpenMode::Input),
        "OUTPUT" => Some(HirOpenMode::Output),
        "I-O" => Some(HirOpenMode::Io),
        "EXTEND" => Some(HirOpenMode::Extend),
        _ => None,
    }
}

/// Converts a [`HirFileConnector`]'s sharing identity into [`HirDeclarativeFileKey`].
///
/// # Arguments
///
/// * `fc` - Target file connector.
pub(super) fn connector_to_decl_key(fc: &HirFileConnector) -> HirDeclarativeFileKey {
    match &fc.sharing {
        HirConnectorSharing::UnitOwned {
            owner_unit,
            owner_fc,
        } => HirDeclarativeFileKey::UnitOwned(*owner_unit, *owner_fc),
        HirConnectorSharing::External { external_name } => {
            HirDeclarativeFileKey::External(external_name.clone())
        }
    }
}

/// Looks up a [`HirFileConnector`] by its [`FileConnectorId`].
///
/// # Arguments
///
/// * `files` - Unit file connector slice.
/// * `fc_id` - Target [`FileConnectorId`].
#[must_use]
pub(super) fn find_connector(
    files: &[HirFileConnector],
    fc_id: FileConnectorId,
) -> Option<&HirFileConnector> {
    files.iter().find(|fc| fc.id == fc_id)
}

/// Looks up a mutable [`HirFileConnector`] by its [`FileConnectorId`].
///
/// # Arguments
///
/// * `files` - Mutable unit file connector slice.
/// * `fc_id` - Target [`FileConnectorId`].
pub(super) fn find_connector_mut(
    files: &mut [HirFileConnector],
    fc_id: FileConnectorId,
) -> Option<&mut HirFileConnector> {
    files.iter_mut().find(|fc| fc.id == fc_id)
}

/// Computes the 5-slot [`HirFileDeclSet`] matching `fc_id` from explicit connector and declarative slices.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `files` - Unit [`HirFileConnector`] slice.
/// * `declaratives` - Unit [`HirDeclarativeRule`] slice.
pub(super) fn resolve_decl_set_from_slices(
    fc_id: FileConnectorId,
    files: &[HirFileConnector],
    declaratives: &[HirDeclarativeRule],
) -> HirFileDeclSet {
    let mut set = HirFileDeclSet::default();
    let Some(fc) = find_connector(files, fc_id) else {
        return set;
    };
    let fkey = connector_to_decl_key(fc);
    for rule in declaratives {
        match &rule.trigger {
            HirDeclarativeTrigger::Files(keys) => {
                if set.on_file.is_none() && keys.contains(&fkey) {
                    set.on_file = Some(rule.target);
                }
            }
            HirDeclarativeTrigger::OpenMode(HirOpenMode::Input) => {
                if set.on_input.is_none() {
                    set.on_input = Some(rule.target);
                }
            }
            HirDeclarativeTrigger::OpenMode(HirOpenMode::Output) => {
                if set.on_output.is_none() {
                    set.on_output = Some(rule.target);
                }
            }
            HirDeclarativeTrigger::OpenMode(HirOpenMode::Io) => {
                if set.on_io.is_none() {
                    set.on_io = Some(rule.target);
                }
            }
            HirDeclarativeTrigger::OpenMode(HirOpenMode::Extend) => {
                if set.on_extend.is_none() {
                    set.on_extend = Some(rule.target);
                }
            }
        }
    }
    set
}

/// Collects all `DataItemId`s referenced by a `GLOBAL` [`HirFileConnector`] so nested programs inherit their storage.
///
/// # Arguments
///
/// * `fc` - Parent `GLOBAL` [`HirFileConnector`].
#[must_use]
pub fn collect_connector_referenced_items(fc: &HirFileConnector) -> Vec<DataItemId> {
    let mut ids = fc.records.clone();
    if let HirAssignSpec::DynamicItem(id) = fc.assign {
        ids.push(id);
    }
    if let Some(id) = fc.depending_on_item {
        ids.push(id);
    }
    if let Some(id) = fc.status_item {
        ids.push(id);
    }
    if let Some(id) = fc.secondary_status_item {
        ids.push(id);
    }
    if let Some(id) = fc.relative_key_item {
        ids.push(id);
    }
    ids.extend_from_slice(&fc.primary_key_items);
    for ak in &fc.alternate_keys {
        ids.extend_from_slice(&ak.key_items);
    }
    if let Some(lin) = &fc.linage {
        ids.push(lin.counter_item);
        for param in [Some(lin.body), lin.footing, lin.top, lin.bottom]
            .into_iter()
            .flatten()
        {
            if let HirLinageParam::Dynamic(id) = param {
                ids.push(id);
            }
        }
    }
    ids
}

/// Remaps all `DataItemId`s inside a parent `GLOBAL` [`HirFileConnector`] for a nested child program.
///
/// # Arguments
///
/// * `fc` - Parent `GLOBAL` [`HirFileConnector`].
/// * `new_id` - Child [`FileConnectorId`].
/// * `id_map` - Parent-to-child [`DataItemId`] mapping.
#[must_use]
pub fn remap_inherited_file_connector(
    fc: &HirFileConnector,
    new_id: FileConnectorId,
    id_map: &BTreeMap<DataItemId, DataItemId>,
) -> HirFileConnector {
    let map_opt = |opt: Option<DataItemId>| opt.and_then(|d| id_map.get(&d).copied());
    let map_lin = |p: HirLinageParam| match p {
        HirLinageParam::Static(n) => HirLinageParam::Static(n),
        HirLinageParam::Dynamic(d) => id_map
            .get(&d)
            .copied()
            .map_or(HirLinageParam::Static(1), HirLinageParam::Dynamic),
    };
    HirFileConnector {
        id: new_id,
        name: fc.name,
        kind: fc.kind,
        sharing: fc.sharing.clone(),
        record_area_group: new_id,
        organization: fc.organization,
        access_mode: fc.access_mode,
        optionality: fc.optionality,
        assign: match &fc.assign {
            HirAssignSpec::DynamicItem(d) => id_map.get(d).copied().map_or(
                HirAssignSpec::Literal(String::new()),
                HirAssignSpec::DynamicItem,
            ),
            other => other.clone(),
        },
        record_format: fc.record_format,
        min_record_bytes: fc.min_record_bytes,
        max_record_bytes: fc.max_record_bytes,
        depending_on_item: map_opt(fc.depending_on_item),
        records: fc
            .records
            .iter()
            .filter_map(|r| id_map.get(r).copied())
            .collect(),
        status_item: map_opt(fc.status_item),
        secondary_status_item: map_opt(fc.secondary_status_item),
        relative_key_item: map_opt(fc.relative_key_item),
        primary_split_name: fc
            .primary_split_name
            .filter(|_| fc.primary_key_items.iter().all(|k| id_map.contains_key(k))),
        primary_key_items: fc
            .primary_key_items
            .iter()
            .filter_map(|k| id_map.get(k).copied())
            .collect(),
        primary_key_segments: fc.primary_key_segments.clone(),
        alternate_keys: fc
            .alternate_keys
            .iter()
            .map(|ak| HirAltKeySpec {
                split_name: ak
                    .split_name
                    .filter(|_| ak.key_items.iter().all(|k| id_map.contains_key(k))),
                key_items: ak
                    .key_items
                    .iter()
                    .filter_map(|k| id_map.get(k).copied())
                    .collect(),
                segments: ak.segments.clone(),
                duplicates: ak.duplicates,
                suppression: ak.suppression.clone(),
                collating_override: ak.collating_override,
            })
            .collect(),
        lock_mode: fc.lock_mode,
        lock_batch_hint: fc.lock_batch_hint,
        sharing_mode: fc.sharing_mode,
        padding_byte: fc.padding_byte,
        print_mode: fc.print_mode,
        linage: fc.linage.and_then(|l| {
            let cnt = id_map.get(&l.counter_item).copied()?;
            Some(HirLinageClause {
                body: map_lin(l.body),
                footing: l.footing.map(map_lin),
                top: l.top.map(map_lin),
                bottom: l.bottom.map(map_lin),
                counter_item: cnt,
            })
        }),
        collating_alphabet: fc.collating_alphabet,
        primary_collating_override: fc.primary_collating_override,
        file_format_override: fc.file_format_override,
        span: fc.span,
    }
}

/// Evaluates an AST [`FileRetryPhrase`] into a [`HirFileRetrySpec`].
///
/// # Arguments
///
/// * `phrase` - Optional AST [`FileRetryPhrase`].
/// * `ctx` - Unit lowering context.
pub(super) fn lower_file_retry_phrase(
    phrase: Option<&FileRetryPhrase>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirFileRetrySpec {
    let Some(ph) = phrase else {
        return HirFileRetrySpec::None;
    };
    let eval_u16 = |expr: &Expr, c: &mut UnitLowerCtx<'_>| -> u16 {
        let (h, _) = lower_expr_with_cat(expr, c);
        if let HirExpr::Const {
            value: HirConstValue::Decimal { text, scale, .. },
            ..
        } = h
            && scale == ScaleFactor::ZERO
            && let Some(n) = c
                .interner
                .resolve_original(text)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
        {
            return u16::try_from(n.min(u32::from(u16::MAX))).unwrap_or(u16::MAX);
        }
        1
    };
    match ph {
        FileRetryPhrase::None => HirFileRetrySpec::None,
        FileRetryPhrase::Forever => HirFileRetrySpec::Forever,
        FileRetryPhrase::Seconds(e) => HirFileRetrySpec::Seconds(eval_u16(e, ctx)),
        FileRetryPhrase::Times(e) => HirFileRetrySpec::Times(eval_u16(e, ctx)),
    }
}

/// Resolves `KEY IS ...` (or default primary/relative key `0`) for a random `READ`.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `key_ref` - Optional `KEY IS` data reference.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_random_read_key(
    fc_id: FileConnectorId,
    key_ref: Option<&DataRef>,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirReadMode {
    let Some(kref) = key_ref else {
        return HirReadMode::Random {
            key_index: 0,
            key_place: None,
        };
    };
    if let Some(split_slot) = match_split_key_alias(fc_id, kref, ctx) {
        return HirReadMode::Random {
            key_index: split_slot,
            key_place: None,
        };
    }
    let kplace = resolve_place(kref, ctx);
    let key_index = kplace
        .as_ref()
        .map_or(0, |pl| match_indexed_key_slot(fc_id, pl, ctx));
    HirReadMode::Random {
        key_index,
        key_place: kplace,
    }
}
