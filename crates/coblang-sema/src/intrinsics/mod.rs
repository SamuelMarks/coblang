//! Milestone M12 intrinsic function typechecker, `REPOSITORY` resolver, `ALL` table-slice
//! expander, and User-Defined Function (`FUNCTION-ID`) signature table for `coblang-sema`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Submodule `arg_typecheck` of `intrinsics`.
mod arg_typecheck;
/// Submodule `catalog_and_dialects` of `intrinsics`.
mod catalog_and_dialects;
/// Submodule `repository_and_udf` of `intrinsics`.
mod repository_and_udf;

use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat};
use coblang_common::{SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DialectConfig};
use coblang_hir::{DataCategory, HirConstValue, HirExpr, HirExtIntrinsic, HirFigurative, HirType};
use coblang_intrinsics::IntrinsicId;
use coblang_syntax::ast::{FunctionCallSyntax, RefModSpec, SubscriptItem};
use std::collections::{BTreeMap, BTreeSet};

use self::arg_typecheck::dummy_fn_result;
use self::catalog_and_dialects::{effective_intrinsic_arity, lower_resolved_intrinsic};
pub use self::repository_and_udf::{build_unit_repository_scope, collect_group_udf_signatures};
use self::repository_and_udf::{finish_udf_call, lookup_intrinsic_or_ext, try_resolve_udf_target};

/// Pre-collected signature of a `FUNCTION-ID` unit inside a `CompilationGroup`.
#[derive(Debug, Clone)]
pub struct UdfUnitSignature {
    /// Internal `FUNCTION-ID` name symbol.
    pub internal_name: SymbolId,
    /// External linkage symbol (`AS "ext"` if present, else `internal_name`).
    pub external_name: SymbolId,
    /// Canonical uppercase external key used for cross-unit `REPOSITORY` binding.
    pub external_key: String,
    /// Resolved `RETURNING` [`HirType`].
    pub return_ty: HirType,
    /// Resolved `RETURNING` [`DataCategory`].
    pub return_cat: DataCategory,
    /// Expected formal parameter count (`PROCEDURE DIVISION USING ...`).
    pub param_count: usize,
    /// Per-parameter nominal `STRONG` `TYPEDEF` canonical names (`None` for non-strong parameters).
    pub param_strong_types: Vec<Option<String>>,
    /// Nominal `STRONG` `TYPEDEF` canonical name on `RETURNING`, if any.
    pub return_strong_type: Option<String>,
    /// Source span of the `FUNCTION-ID` header.
    pub span: SourceSpan,
}

/// Active per-unit `REPOSITORY` function resolution table.
#[derive(Debug, Clone, Default)]
pub struct UnitRepositoryScope {
    /// Whether `FUNCTION ALL INTRINSIC` was declared in `REPOSITORY`.
    pub all_intrinsics_bare: bool,
    /// Specific intrinsic canonical names imported without `FUNCTION`.
    pub bare_intrinsics: BTreeSet<String>,
    /// User-defined functions imported in `REPOSITORY`, mapping internal `SymbolId` to `(external_sym, external_key, span)`.
    pub udf_imports: BTreeMap<SymbolId, (SymbolId, String, SourceSpan)>,
    /// Program prototypes imported via `REPOSITORY. PROGRAM name [AS alias]`, mapping internal `SymbolId` to external name.
    pub program_imports: BTreeMap<SymbolId, String>,
    /// Whether `SPECIAL-NAMES. LOCALE` binds an IBM EBCDIC codepage (`ibm1140`, `cp037`, `cp500`, `cp1047`) for `NATIONAL` classification.
    pub national_ebcdic: bool,
}

/// Unit and compilation-group metadata passed to [`build_unit_repository_scope`].
#[derive(Debug, Clone, Copy)]
pub struct RepositoryBuildEnv<'a> {
    /// Owning `PROGRAM-ID` or `FUNCTION-ID` symbol.
    pub current_unit_name: SymbolId,
    /// `true` when validating a `FUNCTION-ID` unit.
    pub is_function_unit: bool,
    /// Unit `SPECIAL-NAMES` paragraph (for locale and alphabet/class name collision checks).
    pub special_names: &'a coblang_syntax::ast::SpecialNamesParagraph,
    /// Pre-collected compilation-group UDF signatures.
    pub udf_sigs: &'a BTreeMap<String, UdfUnitSignature>,
    /// Pre-collected uppercase program external names across the compilation group.
    pub prog_keys: &'a BTreeSet<String>,
    /// Active [`DialectConfig`].
    pub dialect: &'a DialectConfig,
}

/// Scratch collision tables populated while validating a `REPOSITORY.` paragraph.
#[derive(Default)]
struct RepositoryNameTables {
    /// `SPECIAL-NAMES` alphabet, class, and symbolic-character symbols.
    special_syms: BTreeSet<SymbolId>,
    /// Declared `PROGRAM` symbols mapped to their uppercase external linkage names.
    seen_programs: BTreeMap<SymbolId, String>,
    /// Uppercase external repository names mapped to their owning internal [`SymbolId`].
    seen_ext_names: BTreeMap<String, SymbolId>,
}

/// Returns `true` when `sym` is imported via `REPOSITORY.` as either a User-Defined Function or a
/// zero-argument intrinsic (`PI`, `E`, `CURRENT-DATE`, `EXCEPTION-*`, `MODULE-*`, `RANDOM`, etc.).
///
/// # Arguments
///
/// * `sym` - Candidate bare identifier symbol.
/// * `ctx` - Active unit lowering context.
#[must_use]
pub(crate) fn is_bare_repository_function(sym: SymbolId, ctx: &UnitLowerCtx<'_>) -> bool {
    if ctx.repo_scope.udf_imports.contains_key(&sym) {
        return true;
    }
    let canon = ctx.interner.resolve_canonical(sym).unwrap_or("");
    if !(ctx.repo_scope.all_intrinsics_bare | ctx.repo_scope.bare_intrinsics.contains(canon)) {
        return false;
    }
    let Some(kind) = lookup_intrinsic_or_ext(canon) else {
        return false;
    };
    effective_intrinsic_arity(kind).0 == 0
}

/// Classification of an intrinsic as standard (`IntrinsicId`) vs `GnuCOBOL` extension (`HirExtIntrinsic`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResolvedIntrinsicKind {
    /// Standard `coblang_intrinsics::IntrinsicId`.
    Core(IntrinsicId),
    /// `GnuCOBOL` locale/pointer extension intrinsic.
    Ext(HirExtIntrinsic),
}

/// Lowers an AST `Expr::FunctionCall` (`FUNCTION name(...)` or bare `REPOSITORY` call) into `(HirExpr, DataCategory)`.
///
/// # Arguments
///
/// * `name` - Function symbol ID.
/// * `syntax` - `ExplicitKeyword` vs `BareRepository`.
/// * `raw_args` - AST [`SubscriptItem`] argument list.
/// * `refmod` - Optional AST [`RefModSpec`].
/// * `span` - Full call expression [`SourceSpan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(crate) fn lower_m12_function_call(
    name: SymbolId,
    syntax: FunctionCallSyntax,
    raw_args: &[SubscriptItem],
    refmod: Option<&RefModSpec>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    let Ok(canon_ref) = ctx.interner.resolve_canonical(name) else {
        let fallback_args = raw_args
            .iter()
            .map(|a| match a {
                SubscriptItem::Expr(e) => lower_expr_with_cat(e, ctx).0,
                SubscriptItem::AllWildcard(sp) => HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Zero),
                    span: *sp,
                },
            })
            .collect();
        return (
            HirExpr::CallFunction {
                name,
                args: fallback_args,
                span,
            },
            DataCategory::Numeric,
        );
    };
    let canon = canon_ref.to_owned();
    let orig = ctx
        .interner
        .resolve_original(name)
        .unwrap_or(&canon)
        .to_owned();

    if let Some(udf_res) = try_resolve_udf_target(name, &canon, syntax, ctx) {
        return finish_udf_call(udf_res, &orig, raw_args, refmod, span, ctx);
    }

    if let Some(fp_res) =
        crate::cobol2014::try_lower_fn_ptr_invocation(name, raw_args, refmod, span, ctx)
    {
        return fp_res;
    }

    let Some(intr_kind) = lookup_intrinsic_or_ext(&canon) else {
        let msg = if ctx.repo_scope.udf_imports.contains_key(&name) {
            format!("no definition/prototype seen for FUNCTION '{orig}'")
        } else {
            format!("FUNCTION '{orig}' unknown")
        };
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(span),
            msg,
        ));
        return dummy_fn_result(span);
    };

    if !ctx.dialect.is_intrinsic_enabled(&canon) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(span),
            format!("FUNCTION '{orig}' unknown"),
        ));
        return dummy_fn_result(span);
    }

    if (syntax == FunctionCallSyntax::BareRepository)
        && !ctx.repo_scope.all_intrinsics_bare
        && !ctx.repo_scope.bare_intrinsics.contains(&canon)
        && !ctx.dialect.is_bare_intrinsic_imported(&canon)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(span),
            format!("'{orig}' is not defined"),
        ));
        return dummy_fn_result(span);
    }

    lower_resolved_intrinsic(intr_kind, &orig, raw_args, refmod, span, ctx)
}
