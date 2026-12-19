//! Automatic COBOL `PROGRAM-ID`, `ENTRY`, `FUNCTION-ID`, and `LINKAGE SECTION` to WASI Preview 2
//! WebAssembly Interface Types (`.wit`) generator.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;

use coblang_common::{CoblangError, DataItemId, PointerByteWidth, Result, SymbolId};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    FloatBinaryWidth, HirDataItem, HirFunction, HirProgram, HirStmt, HirType, HirUsingParam,
    ResolvedHirModule, Signedness,
};

/// Configuration options controlling `.wit` package and world header synthesis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WitDocumentOptions {
    /// WIT package namespace and name (`"coblang:generated"` by default).
    pub package_name: String,
    /// Optional semantic version tag (`Some("0.1.0")` by default).
    pub package_version: Option<String>,
    /// Optional explicit WIT `world` identifier override (kebab-sanitized before emission).
    pub world_name_override: Option<String>,
}

impl Default for WitDocumentOptions {
    /// Returns default `package coblang:generated@0.1.0;` WIT options.
    fn default() -> Self {
        Self {
            package_name: String::from("coblang:generated"),
            package_version: Some(String::from("0.1.0")),
            world_name_override: None,
        }
    }
}

/// WIT 1.0 reserved keywords requiring `%` raw-identifier escaping when produced from COBOL names.
const WIT_RESERVED_KEYWORDS: &[&str] = &[
    "as",
    "async",
    "bool",
    "borrow",
    "char",
    "constructor",
    "enum",
    "error-context",
    "export",
    "f32",
    "f64",
    "flags",
    "from",
    "func",
    "future",
    "import",
    "include",
    "interface",
    "list",
    "option",
    "own",
    "package",
    "record",
    "resource",
    "result",
    "s8",
    "s16",
    "s32",
    "s64",
    "static",
    "stream",
    "string",
    "tuple",
    "type",
    "u8",
    "u16",
    "u32",
    "u64",
    "use",
    "variant",
    "with",
    "world",
];

/// Sanitizes a COBOL identifier (e.g. `"CALC-TAX-2026"` or `"RECORD"`) into a valid kebab-case
/// WIT identifier (`"calc-tax-2026"` or `"%record"`).
///
/// # Arguments
///
/// * `raw` - Raw or canonical COBOL program, entry, or data-item identifier.
///
/// # Errors
///
/// Returns [`CoblangError::WitGeneration`] if `raw` contains zero ASCII alphanumeric characters.
pub fn sanitize_cobol_ident_to_wit(raw: &str) -> Result<String> {
    let mut out = String::with_capacity(raw.len());
    let mut pending_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if out.is_empty() && ch.is_ascii_digit() {
                out.push('n');
            } else if pending_dash {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
            pending_dash = false;
        } else if !out.is_empty() {
            pending_dash = true;
        }
    }
    if out.is_empty() {
        return Err(CoblangError::WitGeneration {
            program_id: String::from(raw),
            construct: coblang_common::WitConstructKind::Identifier,
            reason: format!(
                "identifier `{raw}` contains no ASCII letters or digits for WIT kebab-case mapping"
            ),
        });
    }
    if WIT_RESERVED_KEYWORDS.binary_search(&out.as_str()).is_ok() {
        out.insert(0, '%');
    }
    Ok(out)
}

/// Bitmask tracking which auxiliary built-in WIT `record` typedefs (`fixed-decimal`, `int128`, `uint128`) are needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AuxWitRecordsMask(u8);

impl AuxWitRecordsMask {
    /// `record fixed-decimal` is referenced.
    const FIXED_DECIMAL: u8 = 1 << 0;
    /// `record int128` is referenced.
    const INT128: u8 = 1 << 1;
    /// `record uint128` is referenced.
    const UINT128: u8 = 1 << 2;

    /// Marks `flag` as required.
    ///
    /// # Arguments
    ///
    /// * `flag` - One of [`Self::FIXED_DECIMAL`], [`Self::INT128`], or [`Self::UINT128`].
    const fn insert(&mut self, flag: u8) {
        self.0 |= flag;
    }

    /// Returns `true` when `flag` was marked required.
    ///
    /// # Arguments
    ///
    /// * `flag` - One of [`Self::FIXED_DECIMAL`], [`Self::INT128`], or [`Self::UINT128`].
    #[must_use]
    const fn contains(self, flag: u8) -> bool {
        (self.0 & flag) != 0
    }
}

/// Accumulator tracking auxiliary WIT `record` definitions and exported `func` declarations.
#[derive(Default)]
struct WitWorldBuilder {
    /// Bitmask of required auxiliary built-in WIT `record` definitions.
    aux_records: AuxWitRecordsMask,
    /// Set of group `record` WIT identifiers already emitted to prevent duplicate typedefs.
    emitted_records: BTreeSet<String>,
    /// Ordered custom group `record` definition blocks rendered inside `world`.
    group_records: Vec<String>,
    /// Set of exported WIT function names already registered to deduplicate collisions.
    emitted_exports: BTreeSet<String>,
    /// Ordered `export <name>: func(...) -> ...;` lines rendered inside `world`.
    export_lines: Vec<String>,
}

/// Synthesizes a complete WASI Preview 2 `.wit` interface document from a [`ResolvedHirModule`].
///
/// # Arguments
///
/// * `hir` - Semantic-verified COBOL [`ResolvedHirModule`].
/// * `interner` - [`SymbolInterner`] resolving `PROGRAM-ID`, `ENTRY`, `FUNCTION-ID`, and item symbols.
/// * `opts` - Package, version, and world naming options.
///
/// # Errors
///
/// Returns [`CoblangError::WitGeneration`] if `hir` contains no exportable `PROGRAM-ID`/`FUNCTION-ID`
/// units, if `opts.package_name` is malformed, or if a formal parameter references a missing `DataItemId`.
pub fn generate_wit_for_hir(
    hir: &ResolvedHirModule,
    interner: &SymbolInterner,
    opts: &WitDocumentOptions,
) -> Result<String> {
    validate_package_name(&opts.package_name)?;
    let default_unit_sym = match (hir.0.programs.first(), hir.0.functions.first()) {
        (Some(prog), _) => prog.name,
        (None, Some(func)) => func.external_name,
        (None, None) => {
            return Err(CoblangError::WitGeneration {
                program_id: String::from("<empty>"),
                construct: coblang_common::WitConstructKind::Module,
                reason: String::from(
                    "resolved HIR module contains no PROGRAM-ID or FUNCTION-ID units to export",
                ),
            });
        }
    };
    let world_ident = match &opts.world_name_override {
        Some(explicit) => sanitize_cobol_ident_to_wit(explicit)?,
        None => sanitize_cobol_ident_to_wit(resolve_sym_text(interner, default_unit_sym))?,
    };

    let mut builder = WitWorldBuilder::default();
    let ptr_width = hir.0.pointer_width;

    for prog in &hir.0.programs {
        emit_program_exports(prog, ptr_width, interner, &mut builder)?;
    }
    for func in &hir.0.functions {
        emit_udf_export(func, ptr_width, interner, &mut builder)?;
    }

    Ok(render_wit_document(&world_ident, opts, &builder))
}

/// Validates that `pkg` has a non-empty `<namespace>:<package>` structure.
///
/// # Arguments
///
/// * `pkg` - Candidate WIT package identifier (`"coblang:generated"`).
///
/// # Errors
///
/// Returns [`CoblangError::WitGeneration`] if `pkg` does not contain a non-empty `ns:name` pair.
fn validate_package_name(pkg: &str) -> Result<()> {
    let valid = match pkg.split_once(':') {
        Some((ns, name)) => !ns.trim().is_empty() && !name.trim().is_empty(),
        None => false,
    };
    if !valid {
        return Err(CoblangError::WitGeneration {
            program_id: String::from("<package>"),
            construct: coblang_common::WitConstructKind::Package,
            reason: format!("invalid WIT package name `{pkg}`; expected `<namespace>:<name>`"),
        });
    }
    Ok(())
}

/// Resolves a [`SymbolId`] to its canonical text inside `interner`.
///
/// # Arguments
///
/// * `interner` - Symbol interner.
/// * `sym` - Symbol handle.
fn resolve_sym_text(interner: &SymbolInterner, sym: SymbolId) -> &str {
    interner.resolve_canonical(sym).unwrap_or("unnamed")
}

/// Emits WIT exports for a `PROGRAM-ID` unit and any `ENTRY` statements inside its body.
///
/// # Arguments
///
/// * `prog` - Lowered [`HirProgram`].
/// * `ptr_width` - Active target pointer width.
/// * `interner` - Symbol interner.
/// * `builder` - Mutable [`WitWorldBuilder`].
///
/// # Errors
///
/// Propagates identifier sanitization or unresolved `DataItemId` errors.
fn emit_program_exports(
    prog: &HirProgram,
    ptr_width: PointerByteWidth,
    interner: &SymbolInterner,
    builder: &mut WitWorldBuilder,
) -> Result<()> {
    let prog_raw = resolve_sym_text(interner, prog.name);
    emit_callable_signature(
        prog_raw,
        prog,
        &prog.using_params,
        prog.returning_item,
        ptr_width,
        interner,
        builder,
    )?;

    let mut alt_entries = Vec::new();
    collect_alt_entries_from_slice(&prog.entry_statements, &mut alt_entries);
    for para in &prog.procedures {
        collect_alt_entries_from_slice(&para.statements, &mut alt_entries);
    }
    for (entry_sym, params) in alt_entries {
        let entry_raw = interner.resolve_original(entry_sym).unwrap_or("entry");
        emit_callable_signature(entry_raw, prog, &params, None, ptr_width, interner, builder)?;
    }
    Ok(())
}

/// Emits WIT exports for a top-level `FUNCTION-ID` User-Defined Function.
///
/// # Arguments
///
/// * `func` - Lowered [`HirFunction`].
/// * `ptr_width` - Active target pointer width.
/// * `interner` - Symbol interner.
/// * `builder` - Mutable [`WitWorldBuilder`].
///
/// # Errors
///
/// Propagates identifier sanitization or unresolved `DataItemId` errors.
fn emit_udf_export(
    func: &HirFunction,
    ptr_width: PointerByteWidth,
    interner: &SymbolInterner,
    builder: &mut WitWorldBuilder,
) -> Result<()> {
    let fn_raw = resolve_sym_text(interner, func.external_name);
    emit_callable_signature(
        fn_raw,
        &func.body,
        &func.body.using_params,
        func.body.returning_item,
        ptr_width,
        interner,
        builder,
    )
}

/// Recursively collects `(entry_name_sym, using_params)` pairs from `HirStmt::AltEntry` statements.
///
/// # Arguments
///
/// * `stmts` - Statement slice to inspect.
/// * `out` - Destination list of alternate entry definitions.
fn collect_alt_entries_from_slice(
    stmts: &[HirStmt],
    out: &mut Vec<(SymbolId, Vec<HirUsingParam>)>,
) {
    let mut queue: VecDeque<&[HirStmt]> = VecDeque::new();
    queue.push_back(stmts);
    while let Some(batch) = queue.pop_front() {
        for stmt in batch {
            match stmt {
                HirStmt::AltEntry(spec) => {
                    out.push((spec.entry_name, spec.using_params.clone()));
                }
                HirStmt::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    queue.push_back(then_body);
                    queue.push_back(else_body);
                }
                HirStmt::Loop { body, .. } | HirStmt::Sentence { body, .. } => {
                    queue.push_back(body);
                }
                _ => {}
            }
        }
    }
}

/// Synthesizes primary (and optional `-decimal-text`) WIT `export` declarations for one callable entrypoint.
///
/// # Arguments
///
/// * `callable_raw_name` - Raw COBOL `PROGRAM-ID`, `ENTRY`, or `FUNCTION-ID` name.
/// * `prog` - Enclosing [`HirProgram`] owning `data_items`.
/// * `using_params` - Formal `USING` / `CHAINING` parameters.
/// * `returning_item` - Optional `RETURNING` [`DataItemId`].
/// * `ptr_width` - Active target pointer width.
/// * `interner` - Symbol interner.
/// * `builder` - Mutable [`WitWorldBuilder`].
///
/// # Errors
///
/// Returns [`CoblangError::WitGeneration`] if a referenced `DataItemId` is absent from `prog.data_items`.
fn emit_callable_signature(
    callable_raw_name: &str,
    prog: &HirProgram,
    using_params: &[HirUsingParam],
    returning_item: Option<DataItemId>,
    ptr_width: PointerByteWidth,
    interner: &SymbolInterner,
    builder: &mut WitWorldBuilder,
) -> Result<()> {
    let base_wit_name = sanitize_cobol_ident_to_wit(callable_raw_name)?;
    let fn_wit_name = deduplicate_ident(&base_wit_name, &mut builder.emitted_exports);

    let mut used_param_names = BTreeSet::new();
    let mut primary_params = Vec::with_capacity(using_params.len());
    let mut text_params = Vec::with_capacity(using_params.len());
    let mut has_fixed_decimal = false;

    for (idx, param) in using_params.iter().enumerate() {
        let item = lookup_data_item(
            prog,
            param.item,
            callable_raw_name,
            coblang_common::WitConstructKind::ProcedureUsing,
        )?;
        let raw_param = item.name.map_or_else(
            || format!("arg-{}", idx + 1),
            |sym| resolve_sym_text(interner, sym).to_owned(),
        );
        let clean_param = sanitize_cobol_ident_to_wit(&raw_param)?;
        let unique_param = deduplicate_ident(&clean_param, &mut used_param_names);
        let mapped = map_data_item_to_wit_type(
            item,
            0,
            prog,
            ptr_width,
            callable_raw_name,
            interner,
            builder,
        )?;
        if mapped.uses_fixed_decimal {
            has_fixed_decimal = true;
        }
        primary_params.push(format!("{unique_param}: {}", mapped.primary_wit_ty));
        text_params.push(format!("{unique_param}: {}", mapped.decimal_text_wit_ty));
    }

    let (primary_ret, text_ret) = if let Some(ret_id) = returning_item {
        let ret_item = lookup_data_item(
            prog,
            ret_id,
            callable_raw_name,
            coblang_common::WitConstructKind::ProcedureReturning,
        )?;
        let mapped = map_data_item_to_wit_type(
            ret_item,
            0,
            prog,
            ptr_width,
            callable_raw_name,
            interner,
            builder,
        )?;
        if mapped.uses_fixed_decimal {
            has_fixed_decimal = true;
        }
        (mapped.primary_wit_ty, mapped.decimal_text_wit_ty)
    } else {
        (String::from("s32"), String::from("s32"))
    };

    builder.export_lines.push(format!(
        "  export {fn_wit_name}: func({}) -> {primary_ret};",
        primary_params.join(", ")
    ));

    if has_fixed_decimal {
        let clean_text_name = format!("{}-decimal-text", fn_wit_name.trim_start_matches('%'));
        let unique_text_name = deduplicate_ident(&clean_text_name, &mut builder.emitted_exports);
        builder.export_lines.push(format!(
            "  export {unique_text_name}: func({}) -> {text_ret};",
            text_params.join(", ")
        ));
    }
    Ok(())
}

/// Pair of WIT type expressions produced for a [`HirDataItem`] (binary `fixed-decimal` vs `string` convenience).
struct MappedWitType {
    /// Primary WIT type expression (`s32`, `fixed-decimal`, `list<my-rec>`, etc.).
    primary_wit_ty: String,
    /// Convenience decimal-text WIT type expression (`fixed-decimal` replaced with `string`).
    decimal_text_wit_ty: String,
    /// `true` when `primary_wit_ty` directly uses `fixed-decimal` (or `list<fixed-decimal>`).
    uses_fixed_decimal: bool,
}

/// Maps a [`HirDataItem`] (including `OCCURS` table dimensions and `01`/nested `Group` records) to WIT types.
///
/// # Arguments
///
/// * `item` - Resolved [`HirDataItem`].
/// * `parent_dims` - Number of outer `OCCURS` dimensions already accounted for by an enclosing group.
/// * `prog` - Enclosing [`HirProgram`].
/// * `ptr_width` - Active target pointer width.
/// * `program_label` - Human-readable program label for error reporting.
/// * `interner` - Symbol interner.
/// * `builder` - Mutable [`WitWorldBuilder`].
///
/// # Errors
///
/// Returns [`CoblangError::WitGeneration`] if a group child `DataItemId` cannot be resolved.
fn map_data_item_to_wit_type(
    item: &HirDataItem,
    parent_dims: usize,
    prog: &HirProgram,
    ptr_width: PointerByteWidth,
    program_label: &str,
    interner: &SymbolInterner,
    builder: &mut WitWorldBuilder,
) -> Result<MappedWitType> {
    let own_dims = item.dimensions.len().saturating_sub(parent_dims);
    let mut mapped = match &item.ty {
        HirType::Group { .. } => {
            let rec_name =
                synthesize_group_record(item, prog, ptr_width, program_label, interner, builder)?;
            MappedWitType::scalar(&rec_name)
        }
        HirType::BinaryInt {
            byte_width, sign, ..
        } => MappedWitType::scalar(map_binary_int_wit_kw(*byte_width, *sign, builder)),
        HirType::FloatBinary { width } => MappedWitType::scalar(match width {
            FloatBinaryWidth::Bits32 => "f32",
            FloatBinaryWidth::Bits64 | FloatBinaryWidth::Bits128 => "f64",
        }),
        HirType::FloatDecimal { .. } => MappedWitType::scalar("f64"),
        HirType::PackedDecimal { .. } | HirType::ZonedDecimal { .. } => {
            builder.aux_records.insert(AuxWitRecordsMask::FIXED_DECIMAL);
            MappedWitType {
                primary_wit_ty: String::from("fixed-decimal"),
                decimal_text_wit_ty: String::from("string"),
                uses_fixed_decimal: true,
            }
        }
        HirType::Bit { .. } => MappedWitType::scalar("list<u8>"),
        HirType::Pointer | HirType::ProgramPointer | HirType::Index | HirType::ObjectRef { .. } => {
            MappedWitType::scalar(match ptr_width {
                PointerByteWidth::Bytes4 => "u32",
                PointerByteWidth::Bytes8 => "u64",
            })
        }
        HirType::Alphabetic { .. }
        | HirType::Alphanumeric { .. }
        | HirType::AlphanumericEdited { .. }
        | HirType::NumericEdited { .. }
        | HirType::National { .. }
        | HirType::NationalEdited { .. }
        | HirType::Utf8 { .. }
        | HirType::Utf8Chars { .. } => MappedWitType::scalar("string"),
    };

    for _ in 0..own_dims {
        mapped.primary_wit_ty = format!("list<{}>", mapped.primary_wit_ty);
        mapped.decimal_text_wit_ty = format!("list<{}>", mapped.decimal_text_wit_ty);
    }
    Ok(mapped)
}

impl MappedWitType {
    /// Constructs a [`MappedWitType`] whose primary and decimal-text WIT spellings are identical.
    ///
    /// # Arguments
    ///
    /// * `wit_kw` - WIT type expression (`"s32"`, `"string"`, `"f64"`, etc.).
    fn scalar(wit_kw: &str) -> Self {
        Self {
            primary_wit_ty: String::from(wit_kw),
            decimal_text_wit_ty: String::from(wit_kw),
            uses_fixed_decimal: false,
        }
    }
}

/// Maps a COBOL `BinaryInt` `(byte_width, sign)` pair to its WIT integer or `int128`/`uint128` keyword.
///
/// # Arguments
///
/// * `byte_width` - Storage width in bytes (`1..=16`).
/// * `sign` - Signed vs unsigned.
/// * `builder` - Mutable [`WitWorldBuilder`] tracking `int128`/`uint128` helper records.
const fn map_binary_int_wit_kw(
    byte_width: u8,
    sign: Signedness,
    builder: &mut WitWorldBuilder,
) -> &'static str {
    match (byte_width, sign) {
        (0 | 1, Signedness::Signed) => "s8",
        (0 | 1, Signedness::Unsigned) => "u8",
        (2, Signedness::Signed) => "s16",
        (2, Signedness::Unsigned) => "u16",
        (3 | 4, Signedness::Signed) => "s32",
        (3 | 4, Signedness::Unsigned) => "u32",
        (5..=8, Signedness::Signed) => "s64",
        (5..=8, Signedness::Unsigned) => "u64",
        (_, Signedness::Signed) => {
            builder.aux_records.insert(AuxWitRecordsMask::INT128);
            "int128"
        }
        (_, Signedness::Unsigned) => {
            builder.aux_records.insert(AuxWitRecordsMask::UINT128);
            "uint128"
        }
    }
}

/// Emits a WIT `record` definition for a `Group` [`HirDataItem`] and returns its WIT type identifier.
///
/// # Arguments
///
/// * `group_item` - Group [`HirDataItem`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `ptr_width` - Active target pointer width.
/// * `program_label` - Human-readable program label for error reporting.
/// * `interner` - Symbol interner.
/// * `builder` - Mutable [`WitWorldBuilder`].
///
/// # Errors
///
/// Returns [`CoblangError::WitGeneration`] if any child `DataItemId` cannot be resolved.
fn synthesize_group_record(
    group_item: &HirDataItem,
    prog: &HirProgram,
    ptr_width: PointerByteWidth,
    program_label: &str,
    interner: &SymbolInterner,
    builder: &mut WitWorldBuilder,
) -> Result<String> {
    let raw_rec = group_item.name.map_or_else(
        || format!("group-rec-{}", group_item.id.as_u32()),
        |sym| resolve_sym_text(interner, sym).to_owned(),
    );
    let base_rec = sanitize_cobol_ident_to_wit(&raw_rec)?;
    let rec_name = deduplicate_ident(&base_rec, &mut builder.emitted_records);

    let mut used_fields = BTreeSet::new();
    let mut field_lines = Vec::new();
    let parent_dims = group_item.dimensions.len();

    for (idx, &child_id) in group_item.children.iter().enumerate() {
        let child = lookup_data_item(
            prog,
            child_id,
            program_label,
            coblang_common::WitConstructKind::GroupRecord,
        )?;
        if child.redefines.is_some() {
            continue;
        }
        let raw_field = child.name.map_or_else(
            || format!("filler-{}", idx + 1),
            |sym| resolve_sym_text(interner, sym).to_owned(),
        );
        let clean_field = sanitize_cobol_ident_to_wit(&raw_field)?;
        let unique_field = deduplicate_ident(&clean_field, &mut used_fields);
        let child_ty = map_data_item_to_wit_type(
            child,
            parent_dims,
            prog,
            ptr_width,
            program_label,
            interner,
            builder,
        )?;
        field_lines.push(format!("    {unique_field}: {},", child_ty.primary_wit_ty));
    }

    if field_lines.is_empty() {
        field_lines.push(String::from("    raw-bytes: list<u8>,"));
    }

    let mut block = format!("  record {rec_name} {{\n");
    for line in field_lines {
        let _ignored = writeln!(block, "{line}");
    }
    block.push_str("  }");
    builder.group_records.push(block);
    Ok(rec_name)
}

/// Finds a [`HirDataItem`] by [`DataItemId`] inside `prog.data_items`.
///
/// # Arguments
///
/// * `prog` - Enclosing [`HirProgram`].
/// * `id` - Target [`DataItemId`].
/// * `program_label` - Human-readable program name for diagnostics.
/// * `construct` - Construct label (`"PROCEDURE USING"`, `"GROUP RECORD"`, etc.).
///
/// # Errors
///
/// Returns [`CoblangError::WitGeneration`] if `id` is missing from `prog.data_items`.
fn lookup_data_item<'a>(
    prog: &'a HirProgram,
    id: DataItemId,
    program_label: &str,
    construct: coblang_common::WitConstructKind,
) -> Result<&'a HirDataItem> {
    prog.data_items
        .iter()
        .find(|item| item.id == id)
        .ok_or_else(|| CoblangError::WitGeneration {
            program_id: String::from(program_label),
            construct,
            reason: format!("unresolved DataItemId({}) in WIT synthesis", id.as_u32()),
        })
}

/// Inserts `candidate` into `seen`, appending `-2`, `-3`, ... if already present.
///
/// # Arguments
///
/// * `candidate` - Sanitized WIT identifier.
/// * `seen` - Set of identifiers already claimed in the current WIT scope.
fn deduplicate_ident(candidate: &str, seen: &mut BTreeSet<String>) -> String {
    if seen.insert(String::from(candidate)) {
        return String::from(candidate);
    }
    let stem = candidate.trim_start_matches('%');
    let mut suffix = 2_u32;
    loop {
        let next = format!("{stem}-{suffix}");
        if seen.insert(next.clone()) {
            return next;
        }
        suffix = suffix.saturating_add(1);
    }
}

/// Renders the final `.wit` document string from `world_ident`, `opts`, and `builder`.
///
/// # Arguments
///
/// * `world_ident` - Sanitized WIT `world` name.
/// * `opts` - Package and version options.
/// * `builder` - Populated [`WitWorldBuilder`].
fn render_wit_document(
    world_ident: &str,
    opts: &WitDocumentOptions,
    builder: &WitWorldBuilder,
) -> String {
    let mut doc = String::new();
    match &opts.package_version {
        Some(ver) => {
            let _ignored = writeln!(doc, "package {}@{ver};\n", opts.package_name);
        }
        None => {
            let _ignored = writeln!(doc, "package {};\n", opts.package_name);
        }
    }
    let _ignored = writeln!(doc, "world {world_ident} {{");
    if builder
        .aux_records
        .contains(AuxWitRecordsMask::FIXED_DECIMAL)
    {
        doc.push_str(
            "  record fixed-decimal {\n    unscaled-lo: u64,\n    unscaled-hi: s64,\n    scale: s16,\n  }\n\n",
        );
    }
    if builder.aux_records.contains(AuxWitRecordsMask::INT128) {
        doc.push_str("  record int128 {\n    lo: u64,\n    hi: s64,\n  }\n\n");
    }
    if builder.aux_records.contains(AuxWitRecordsMask::UINT128) {
        doc.push_str("  record uint128 {\n    lo: u64,\n    hi: u64,\n  }\n\n");
    }
    for rec in &builder.group_records {
        let _ignored = writeln!(doc, "{rec}\n");
    }
    for exp in &builder.export_lines {
        let _ignored = writeln!(doc, "{exp}");
    }
    doc.push_str("}\n");
    doc
}
