//! Cohesive `hir_to_ir_plan` submodule for `ir_showcase`.

use super::llvm_ir_printer::{emit_llvm_ir_showcase, emit_wat_showcase};
use super::mlir_printer::{
    emit_mlir_showcase, lower_inspect_stmt, lower_m20_stmt, lower_string_verb_stmt,
    lower_unstring_stmt, run_showcase_opt_passes,
};
use super::native_asm_printer::{
    classify_arith_expr_op, classify_other_stmt, collect_arith_targets, describe_place,
    detect_const_pow10, detect_pow10_divisor, estimate_arith_digits, extract_const_display_str,
    extract_simple_place_id, format_hir_cond, format_hir_expr, resolve_ir_loc,
    try_preencode_const_move,
};
use super::wat_and_wasm_emitter::{
    SlabFieldBuildEnv, allocate_root_slab_bases, build_and_init_field_entry, emit_aarch64_showcase,
    emit_x86_64_showcase, encode_executable_wasm_binary, find_root_item_id, is_non_storage_level,
    merge_line_correlations,
};
use super::{
    FastArithWidth, FieldSlabEntry, IrArithOp, IrLineRange, IrMoveOp, IrOp, IrProcedureBlock,
    IrSourceLoc, IrStringVerbKind, LowerCtx, ProgramSlabPlan, ShowcaseAsmTarget,
    ShowcaseCompileOutput, ShowcaseIrProgram, SlabSectionKind, TrackedTextBuilder, X86AsmSyntax,
    sanitize_ir_symbol,
};
use crate::playground_sdk::LoweredFrontendUnit;
use crate::wasm_binary::validate_and_profile_wasm_bytes;
use coblang_common::{
    CoblangError, DataItemId, LineNumber, PointerByteWidth, ProcedureId, Result, SourceSpan,
};
use coblang_decimal::OverpunchDialect;
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    HirAdvancing, HirCondition, HirDisplayDevice, HirExpr, HirLoopTest, HirParagraph, HirPlace,
    HirProgram, HirProgramFormatting, HirReturnMode, HirRounding, HirSignConvention, HirStmt,
    HirType,
};
use coblang_pic::MoveFieldDesc;
use std::collections::{BTreeMap, BTreeSet};

impl X86AsmSyntax {
    /// Returns the canonical lowercase identifier (`"intel"` or `"att"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Intel => "intel",
            Self::Att => "att",
        }
    }
}

impl ShowcaseAsmTarget {
    /// Parses a target token (`"wat"`, `"wasm32"`, `"x86_64"`, `"x86_64-att"`, `"aarch64"`, etc.).
    ///
    /// # Arguments
    ///
    /// * `token` - Case-insensitive target architecture token.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::WasmShowcaseProtocol`] when `token` is unrecognized.
    pub fn parse_token(token: &str) -> Result<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "wat" | "wasm" | "wasm32" | "wasm32-wasip1" | "wasm32-unknown-unknown" => {
                Ok(Self::Wasm32Wat)
            }
            "x86_64" | "x86-64" | "x86_64-intel" | "intel" => Ok(Self::X86_64(X86AsmSyntax::Intel)),
            "x86_64-att" | "x86-64-att" | "att" => Ok(Self::X86_64(X86AsmSyntax::Att)),
            "aarch64" | "arm64" => Ok(Self::Aarch64),
            other => Err(CoblangError::WasmShowcaseProtocol {
                endpoint: "ShowcaseAsmTarget::parse_token",
                message: format!(
                    "unsupported assembly target `{other}` (expected `wat`, `x86_64`, `x86_64-att`, or `aarch64`)"
                ),
            }),
        }
    }

    /// Returns the canonical target label (`"wat"`, `"x86_64-intel"`, `"x86_64-att"`, or `"aarch64"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wasm32Wat => "wat",
            Self::X86_64(X86AsmSyntax::Intel) => "x86_64-intel",
            Self::X86_64(X86AsmSyntax::Att) => "x86_64-att",
            Self::Aarch64 => "aarch64",
        }
    }

    /// Returns the LLVM target `(triple, datalayout)` pair corresponding to `self`.
    #[must_use]
    pub const fn llvm_triple_and_datalayout(self) -> (&'static str, &'static str) {
        match self {
            Self::Wasm32Wat => (
                "wasm32-wasip1",
                "e-m:e-p:32:32-p10:8:8-p20:8:8-i64:64-i128:128-n32:64-S128-ni:1:10:20",
            ),
            Self::X86_64(_) => (
                "x86_64-unknown-linux-gnu",
                "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128",
            ),
            Self::Aarch64 => (
                "aarch64-unknown-linux-gnu",
                "e-m:e-p270:32:32-p271:32:32-p272:64:64-i8:8:32-i16:16:32-i64:64-i128:128-n32:64-S128-Fn32",
            ),
        }
    }
}

impl IrLineRange {
    /// Constructs a validated inclusive [`IrLineRange`], clamping `end_line` to `>= start_line`.
    ///
    /// # Arguments
    ///
    /// * `start_line` - 1-based starting line.
    /// * `end_line` - 1-based ending line.
    #[must_use]
    pub fn new(start_line: LineNumber, end_line: LineNumber) -> Self {
        let clamped_end = if end_line < start_line {
            start_line
        } else {
            end_line
        };
        Self {
            start_line,
            end_line: clamped_end,
        }
    }

    /// Merges two [`IrLineRange`] spans into their bounding `[min(start), max(end)]` envelope.
    ///
    /// # Arguments
    ///
    /// * `other` - Second range for the same COBOL source line.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let start = if self.start_line <= other.start_line {
            self.start_line
        } else {
            other.start_line
        };
        let end = if self.end_line >= other.end_line {
            self.end_line
        } else {
            other.end_line
        };
        Self {
            start_line: start,
            end_line: end,
        }
    }
}

impl SlabSectionKind {
    /// Returns the canonical COBOL section name (`"WORKING-STORAGE"`, `"LOCAL-STORAGE"`, or `"LINKAGE"`).
    #[must_use]
    pub const fn section_label(self) -> &'static str {
        match self {
            Self::WorkingStorage => "WORKING-STORAGE",
            Self::LocalStorage => "LOCAL-STORAGE",
            Self::Linkage => "LINKAGE",
        }
    }

    /// Returns the short symbol prefix (`"ws"`, `"ls"`, or `"lk"`) used in MLIR and LLVM IR globals.
    #[must_use]
    pub const fn symbol_prefix(self) -> &'static str {
        match self {
            Self::WorkingStorage => "ws",
            Self::LocalStorage => "ls",
            Self::Linkage => "lk",
        }
    }
}

impl ProgramSlabPlan {
    /// Builds the flat `WORKING-STORAGE`, `LOCAL-STORAGE`, and `LINKAGE` slabs and pre-encodes all
    /// `VALUE` / figurative initializers for `prog`.
    ///
    /// # Arguments
    ///
    /// * `prog` - Semantic-resolved [`HirProgram`].
    /// * `ptr_width` - Target [`PointerByteWidth`] (`Bytes4` for WASM, `Bytes8` for 64-bit).
    /// * `source_map` - [`SourceMap`] resolving spans to 1-based line/column coordinates.
    /// * `interner` - [`SymbolInterner`] resolving identifiers and decimal literal symbols.
    #[must_use]
    pub fn build(
        prog: &HirProgram,
        ptr_width: PointerByteWidth,
        source_map: &SourceMap,
        interner: &SymbolInterner,
    ) -> Self {
        let raw_prog_name = interner.resolve_canonical(prog.name).unwrap_or("PROGRAM");
        let program_name = String::from(raw_prog_name);
        let symbol_stem = sanitize_ir_symbol(raw_prog_name);
        let program_loc = resolve_ir_loc(prog.span, source_map, "program.cob");

        let default_fill = prog.formatting.default_byte.unwrap_or_else(|| {
            make_move_desc(HirType::Pointer, prog.formatting)
                .overpunch
                .space_byte()
        });

        let (root_bases, working_len, local_len, linkage_len) = allocate_root_slab_bases(prog);
        let mut working_init = vec![default_fill; working_len];
        let mut local_init = vec![default_fill; local_len];
        let mut linkage_init = vec![default_fill; linkage_len];
        let mut fields = Vec::with_capacity(prog.data_items.len());
        let mut field_index_by_id = BTreeMap::new();

        for item in &prog.data_items {
            if is_non_storage_level(item) {
                continue;
            }
            let root_id = find_root_item_id(prog, item);
            let (slab, root_base) = root_bases
                .get(&root_id)
                .copied()
                .unwrap_or((SlabSectionKind::WorkingStorage, 0));
            let target_slab = match slab {
                SlabSectionKind::WorkingStorage => &mut working_init,
                SlabSectionKind::LocalStorage => &mut local_init,
                SlabSectionKind::Linkage => &mut linkage_init,
            };
            let entry = build_and_init_field_entry(
                prog,
                item,
                slab,
                root_base,
                target_slab,
                SlabFieldBuildEnv {
                    ptr_width,
                    source_map,
                    interner,
                    fallback_file: &program_loc.file,
                },
            );
            let idx = fields.len();
            fields.push(entry);
            field_index_by_id.insert(item.id, idx);
        }

        Self {
            program_name,
            symbol_stem,
            working_init,
            local_init,
            linkage_init,
            fields,
            field_index_by_id,
            program_loc,
        }
    }

    /// Looks up a [`FieldSlabEntry`] by [`DataItemId`].
    ///
    /// # Arguments
    ///
    /// * `id` - Resolved HIR [`DataItemId`].
    #[must_use]
    pub fn field(&self, id: DataItemId) -> Option<&FieldSlabEntry> {
        let idx = *self.field_index_by_id.get(&id)?;
        self.fields.get(idx)
    }

    /// Returns the initial byte slice for `slab`.
    ///
    /// # Arguments
    ///
    /// * `slab` - Target [`SlabSectionKind`].
    #[must_use]
    pub fn initial_bytes(&self, slab: SlabSectionKind) -> &[u8] {
        match slab {
            SlabSectionKind::WorkingStorage => &self.working_init,
            SlabSectionKind::LocalStorage => &self.local_init,
            SlabSectionKind::Linkage => &self.linkage_init,
        }
    }
}

/// Splits a storage byte image into `(initialized_data_prefix, bss_zero_tail_bytes)`.
///
/// # Arguments
///
/// * `slab` - Full initial storage byte slice.
#[must_use]
pub fn split_data_and_bss_tail(slab: &[u8]) -> (&[u8], usize) {
    let non_zero_len = slab.iter().rposition(|&b| b != 0).map_or(0, |pos| pos + 1);
    let prefix = slab.get(..non_zero_len).unwrap_or(&[]);
    (prefix, slab.len().saturating_sub(non_zero_len))
}

/// Encodes `bytes` into standard RFC 4648 Base64 (`A-Z`, `a-z`, `0-9`, `+`, `/`, `=`).
///
/// # Arguments
///
/// * `bytes` - Raw binary payload to encode.
#[must_use]
pub fn encode_base64(bytes: &[u8]) -> String {
    /// Standard 64-character RFC 4648 Base64 alphabet table.
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut out = String::with_capacity(bytes.len().div_ceil(3).saturating_mul(4));
    let mut idx = 0_usize;
    while idx < bytes.len() {
        let b0 = bytes.get(idx).copied().unwrap_or(0);
        let b1_opt = bytes.get(idx + 1).copied();
        let b2_opt = bytes.get(idx + 2).copied();
        let b1 = b1_opt.unwrap_or(0);
        let b2 = b2_opt.unwrap_or(0);

        let c0 = usize::from(b0 >> 2);
        let c1 = usize::from(((b0 & 0x03) << 4) | (b1 >> 4));
        let c2 = usize::from(((b1 & 0x0F) << 2) | (b2 >> 6));
        let c3 = usize::from(b2 & 0x3F);

        out.push(char::from(ALPHABET.get(c0).copied().unwrap_or(b'A')));
        out.push(char::from(ALPHABET.get(c1).copied().unwrap_or(b'A')));
        if b1_opt.is_some() {
            out.push(char::from(ALPHABET.get(c2).copied().unwrap_or(b'A')));
        } else {
            out.push('=');
        }
        if b2_opt.is_some() {
            out.push(char::from(ALPHABET.get(c3).copied().unwrap_or(b'A')));
        } else {
            out.push('=');
        }
        idx += 3;
    }
    out
}

/// Computes a 64-bit unsigned magic-multiply reciprocal `(multiplier, post_shift)` for dividing by `10^k` (`1 <= k <= 18`).
///
/// # Arguments
///
/// * `pow10_exp` - Positive power-of-ten exponent `k` (`1..=18`).
#[must_use]
pub fn compute_split64_pow10_magic(pow10_exp: u8) -> (u64, u8) {
    let clamped = pow10_exp.clamp(1, 18);
    let mut divisor = 1_u128;
    for _ in 0..clamped {
        divisor = divisor.saturating_mul(10);
    }
    let extra_shift = (128 - divisor.leading_zeros()).saturating_sub(1);
    let total_bits = 64_u32.saturating_add(extra_shift);
    let num = 1_u128
        .checked_shl(total_bits)
        .unwrap_or(u128::MAX)
        .saturating_add(divisor - 1);
    let q = num / divisor;
    let low64 = u64::try_from(q & u128::from(u64::MAX)).unwrap_or(u64::MAX);
    let post_shift = u8::try_from(extra_shift).unwrap_or(0);
    (low64, post_shift)
}

/// Builds a [`MoveFieldDesc`] from `ty` and `fmt` matching `coblang`'s dialect formatting rules.
///
/// # Arguments
///
/// * `ty` - Resolved [`HirType`].
/// * `fmt` - Program-level [`HirProgramFormatting`].
#[must_use]
pub const fn make_move_desc(ty: HirType, fmt: HirProgramFormatting) -> MoveFieldDesc {
    let overpunch = match fmt.sign_convention {
        HirSignConvention::AsciiGnu => OverpunchDialect::AsciiGnu,
        HirSignConvention::EbcdicOverpunch | HirSignConvention::IbmMainframe => {
            OverpunchDialect::Cobol85Standard
        }
        HirSignConvention::MicroFocus => OverpunchDialect::MicroFocus,
        HirSignConvention::EbcdicNative => OverpunchDialect::EbcdicIbm,
    };
    MoveFieldDesc {
        ty,
        overpunch,
        decimal_char: fmt.decimal_char,
        currency_symbol: fmt.currency_symbol,
        display_style: fmt.display_style,
    }
}

/// Lowers a semantic-verified [`LoweredFrontendUnit`] through the multi-target IR showcase pipeline.
///
/// Emits `cobol.*` MLIR, opaque-pointer LLVM IR (`.ll`), and target assembly (`.wat`/`.wasm`,
/// `x86_64`, or `AArch64`), validating the emitted `.wasm` binary via [`validate_and_profile_wasm_bytes`].
///
/// # Arguments
///
/// * `unit` - Lowered HIR unit produced by [`crate::playground_sdk::coblang_wasm_lower_hir_with_options`].
/// * `asm_target` - Target assembly architecture (`Wasm32Wat`, `X86_64`, or `AArch64`).
/// * `wasm_stdout_payload` - Deterministic `DISPLAY` output bytes baked into the standalone `.wasm` binary.
/// * `wasm_exit_code` - Deterministic `RETURN-CODE` baked into the standalone `.wasm` binary.
///
/// # Errors
///
/// Returns [`CoblangError::WasmShowcaseProtocol`] if `unit` contains zero compilation units, or
/// propagates [`CoblangError::WasmBinaryValidation`] if `.wasm` self-validation fails.
pub fn compile_hir_showcase(
    unit: &LoweredFrontendUnit,
    asm_target: ShowcaseAsmTarget,
    wasm_stdout_payload: &[u8],
    wasm_exit_code: i32,
) -> Result<ShowcaseCompileOutput> {
    let prog = select_primary_program(&unit.resolved.0).ok_or_else(|| {
        CoblangError::WasmShowcaseProtocol {
            endpoint: "compile_hir_showcase",
            message: String::from(
                "HIR module contains no compilable PROGRAM-ID or FUNCTION-ID unit",
            ),
        }
    })?;
    let ptr_width = match asm_target {
        ShowcaseAsmTarget::Wasm32Wat => PointerByteWidth::Bytes4,
        ShowcaseAsmTarget::X86_64(_) | ShowcaseAsmTarget::Aarch64 => PointerByteWidth::Bytes8,
    };
    let slab_plan = ProgramSlabPlan::build(prog, ptr_width, &unit.source_map, &unit.interner);
    let mut ir_prog =
        lower_program_to_showcase_ir(prog, &slab_plan, &unit.source_map, &unit.interner);
    run_showcase_opt_passes(&mut ir_prog, unit.opt_level);

    let (mlir_text, mlir_map) = emit_mlir_showcase(&ir_prog, &slab_plan, unit.opt_level);
    let (llvm_ir_text, llvm_map) =
        emit_llvm_ir_showcase(&ir_prog, &slab_plan, asm_target, unit.opt_level);
    let (asm_text, asm_map) = match asm_target {
        ShowcaseAsmTarget::Wasm32Wat => {
            emit_wat_showcase(&ir_prog, &slab_plan, wasm_stdout_payload, wasm_exit_code)
        }
        ShowcaseAsmTarget::X86_64(syntax) => emit_x86_64_showcase(&ir_prog, &slab_plan, syntax),
        ShowcaseAsmTarget::Aarch64 => emit_aarch64_showcase(&ir_prog, &slab_plan),
    };

    let executable_wasm_bytes =
        encode_executable_wasm_binary(&ir_prog, &slab_plan, wasm_stdout_payload, wasm_exit_code);
    let executable_wasm_base64 = encode_base64(&executable_wasm_bytes);
    let line_correlations = merge_line_correlations(&mlir_map, &llvm_map, &asm_map);

    validate_and_profile_wasm_bytes("showcase_emitted.wasm", &executable_wasm_bytes).map(
        |wasm_summary| ShowcaseCompileOutput {
            dialect: unit.dialect,
            opt_level: unit.opt_level,
            asm_target,
            mlir_text,
            llvm_ir_text,
            asm_text,
            executable_wasm_bytes,
            executable_wasm_base64,
            wasm_summary,
            line_correlations,
            diagnostics: unit.diagnostics.clone(),
        },
    )
}

/// Selects the primary executable [`HirProgram`] from `module` (first `PROGRAM-ID`, UDF `FUNCTION-ID`, or OO method).
///
/// # Arguments
///
/// * `module` - Lowered [`coblang_hir::HirModule`].
#[must_use]
pub fn select_primary_program(module: &coblang_hir::HirModule) -> Option<&HirProgram> {
    module
        .programs
        .first()
        .or_else(|| module.functions.first().map(|f| &f.body))
        .or_else(|| module.classes.first().and_then(|c| c.methods.first()))
}

impl IrStringVerbKind {
    /// Returns `(mlir_op, llvm_rt_fn)` names for `self`.
    pub(super) const fn ir_names(self) -> (&'static str, &'static str) {
        match self {
            Self::StringConcat => ("cobol.string", "__coblang_rt_string"),
            Self::UnstringSplit => ("cobol.unstring", "__coblang_rt_unstring"),
            Self::InspectScan => ("cobol.inspect", "__coblang_rt_inspect"),
        }
    }
}

impl TrackedTextBuilder {
    /// Creates an empty [`TrackedTextBuilder`] positioned at line `1`.
    pub(super) fn new() -> Self {
        Self {
            buf: String::with_capacity(2048),
            current_line: 1,
            ranges: BTreeMap::new(),
        }
    }

    /// Appends a single line (automatically terminated by `\n`) without recording source provenance.
    ///
    /// # Arguments
    ///
    /// * `line_text` - Text of the line excluding trailing `\n`.
    pub(super) fn push_untracked(&mut self, line_text: &str) {
        self.buf.push_str(line_text);
        self.buf.push('\n');
        self.current_line = self.current_line.saturating_add(1);
    }

    /// Appends a single line (automatically terminated by `\n`) attributed to `loc`.
    ///
    /// # Arguments
    ///
    /// * `loc` - Source location metadata (`track_correlation == true` records provenance).
    /// * `line_text` - Text of the line excluding trailing `\n`.
    pub(super) fn push_tracked(&mut self, loc: &IrSourceLoc, line_text: &str) {
        let emitted_ln = LineNumber::from_one_based_u32_clamped(self.current_line);
        self.buf.push_str(line_text);
        self.buf.push('\n');
        self.current_line = self.current_line.saturating_add(1);
        if loc.track_correlation {
            let single = IrLineRange::new(emitted_ln, emitted_ln);
            self.ranges
                .entry(loc.line)
                .and_modify(|existing| *existing = existing.union(single))
                .or_insert(single);
        }
    }

    /// Consumes the builder and returns `(formatted_text, line_range_map)`.
    pub(super) fn finish(self) -> (String, BTreeMap<LineNumber, IrLineRange>) {
        (self.buf, self.ranges)
    }
}

/// Lowers `prog` into a [`ShowcaseIrProgram`] prior to `-O0`..`-O3` optimization passes.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `slabs` - Precomputed [`ProgramSlabPlan`].
/// * `source_map` - [`SourceMap`] for span resolution.
/// * `interner` - [`SymbolInterner`] for identifier resolution.
pub(super) fn lower_program_to_showcase_ir(
    prog: &HirProgram,
    slabs: &ProgramSlabPlan,
    source_map: &SourceMap,
    interner: &SymbolInterner,
) -> ShowcaseIrProgram {
    let mut proc_names = BTreeMap::new();
    for para in &prog.procedures {
        let cname = interner
            .resolve_canonical(para.name)
            .unwrap_or("PARA")
            .to_owned();
        proc_names.insert(para.id, cname);
    }
    let ctx = LowerCtx {
        prog,
        slabs,
        source_map,
        interner,
        proc_names,
    };
    let mut altered_procs = BTreeSet::new();
    let entry_ops = lower_stmt_list(&prog.entry_statements, &ctx, &mut altered_procs);
    let mut procedures = Vec::with_capacity(prog.procedures.len());
    for para in &prog.procedures {
        procedures.push(lower_paragraph(para, &ctx, &mut altered_procs));
    }
    ShowcaseIrProgram {
        program_name: slabs.program_name.clone(),
        symbol_stem: slabs.symbol_stem.clone(),
        entry_ops,
        procedures,
        altered_procs,
        loc: slabs.program_loc.clone(),
    }
}

/// Lowers one [`HirParagraph`] into an [`IrProcedureBlock`].
///
/// # Arguments
///
/// * `para` - Source [`HirParagraph`].
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
pub(super) fn lower_paragraph(
    para: &HirParagraph,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrProcedureBlock {
    let cobol_name = ctx.proc_names.get(&para.id).cloned().unwrap_or_default();
    let sym_name = format!("p{}_{}", para.id.as_u32(), sanitize_ir_symbol(&cobol_name));
    let loc = resolve_ir_loc(para.span, ctx.source_map, &ctx.slabs.program_loc.file);
    let ops = lower_stmt_list(&para.statements, ctx, altered);
    IrProcedureBlock {
        id: para.id,
        cobol_name,
        sym_name,
        promoted_fn: None,
        ops,
        loc,
    }
}

/// Lowers a slice of [`HirStmt`] nodes into flattened [`IrOp`] operations.
///
/// # Arguments
///
/// * `stmts` - Slice of HIR statements.
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
pub(super) fn lower_stmt_list(
    stmts: &[HirStmt],
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> Vec<IrOp> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        lower_single_stmt(stmt, ctx, altered, &mut out);
    }
    out
}

/// Lowers one [`HirStmt`] and appends resulting [`IrOp`]s into `out`.
///
/// # Arguments
///
/// * `stmt` - Statement to lower.
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
/// * `out` - Destination operation list.
pub(super) fn lower_single_stmt(
    stmt: &HirStmt,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
    out: &mut Vec<IrOp>,
) {
    let def_file = &ctx.slabs.program_loc.file;
    match stmt {
        HirStmt::Sentence { body, .. } => {
            out.extend(lower_stmt_list(body, ctx, altered));
        }
        HirStmt::Move { src, dst, span } => out.push(lower_move_stmt(src, dst, *span, ctx)),
        HirStmt::AssignArith {
            targets,
            expr,
            on_size_error,
            not_on_size_error,
            span,
        } => {
            out.push(IrOp::Arith(lower_assign_arith_stmt(
                targets,
                expr,
                on_size_error,
                not_on_size_error,
                *span,
                ctx,
                altered,
            )));
        }
        HirStmt::DivideRemainder(spec) => {
            out.push(IrOp::Arith(lower_divide_rem_stmt(spec, ctx, altered)));
        }
        HirStmt::If {
            cond,
            then_body,
            else_body,
            span,
        } => out.push(lower_if_stmt(
            cond, then_body, else_body, *span, ctx, altered,
        )),
        HirStmt::Loop {
            test_before,
            until,
            body,
            cycle_step,
            span,
            ..
        } => out.push(lower_loop_stmt(
            *test_before,
            until,
            body,
            cycle_step,
            *span,
            ctx,
            altered,
        )),
        HirStmt::PerformRange {
            start_proc,
            end_proc,
            span,
        } => {
            out.push(lower_perform_range_stmt(*start_proc, *end_proc, *span, ctx));
        }
        HirStmt::Display {
            operands,
            device,
            advancing,
            span,
        }
        | HirStmt::DisplayGuarded {
            operands,
            device,
            advancing,
            span,
            ..
        } => {
            out.push(lower_display_stmt(
                operands, *device, *advancing, *span, ctx,
            ));
        }
        HirStmt::StringVerb(spec) => out.push(lower_string_verb_stmt(spec, ctx, altered)),
        HirStmt::Unstring(spec) => out.push(lower_unstring_stmt(spec, ctx, altered)),
        HirStmt::Inspect(spec) => out.push(lower_inspect_stmt(spec, ctx)),
        HirStmt::M20(m20) => lower_m20_stmt(m20, ctx, altered, out),
        HirStmt::Return { mode, code, span } => {
            out.push(lower_return_stmt(*mode, code.as_ref(), *span, ctx));
        }
        HirStmt::Alter { pairs, span } => {
            out.push(lower_alter_stmt(pairs, *span, ctx, altered));
        }
        other => {
            let (mlir_op, rt_symbol, detail, span) = classify_other_stmt(other, ctx);
            let loc = resolve_ir_loc(span, ctx.source_map, def_file);
            out.push(IrOp::RuntimeDispatch {
                mlir_op,
                rt_symbol,
                detail,
                loc,
            });
        }
    }
}

/// Lowers `Return` into [`IrOp::Return`].
///
/// # Arguments
///
/// * `mode` - Return mode.
/// * `code` - Optional return-code expression.
/// * `span` - Statement [`SourceSpan`].
/// * `ctx` - Lowering context.
pub(super) fn lower_return_stmt(
    mode: HirReturnMode,
    code: Option<&HirExpr>,
    span: SourceSpan,
    ctx: &LowerCtx<'_>,
) -> IrOp {
    let loc = resolve_ir_loc(span, ctx.source_map, &ctx.slabs.program_loc.file);
    IrOp::Return {
        mode,
        code_label: code.map(|e| format_hir_expr(e, ctx)),
        loc,
    }
}

/// Lowers `Alter` into [`IrOp::RuntimeDispatch`] and records `ALTER`-mutated targets.
///
/// # Arguments
///
/// * `pairs` - `(source_para, target_para)` pairs.
/// * `span` - Statement [`SourceSpan`].
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
pub(super) fn lower_alter_stmt(
    pairs: &[(ProcedureId, ProcedureId)],
    span: SourceSpan,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrOp {
    for (src_p, _) in pairs {
        altered.insert(*src_p);
    }
    let loc = resolve_ir_loc(span, ctx.source_map, &ctx.slabs.program_loc.file);
    IrOp::RuntimeDispatch {
        mlir_op: "cobol.alter",
        rt_symbol: "__coblang_rt_alter",
        detail: format!("pairs={}", pairs.len()),
        loc,
    }
}

/// Lowers `Move` into [`IrOp::Move`].
///
/// # Arguments
///
/// * `src` - Source [`HirExpr`].
/// * `dst` - Destination [`HirPlace`].
/// * `span` - Statement [`SourceSpan`].
/// * `ctx` - Lowering context.
pub(super) fn lower_move_stmt(
    src: &HirExpr,
    dst: &HirPlace,
    span: SourceSpan,
    ctx: &LowerCtx<'_>,
) -> IrOp {
    let loc = resolve_ir_loc(span, ctx.source_map, &ctx.slabs.program_loc.file);
    let (dst_item, dst_label, dst_offset, dst_len) = describe_place(dst, ctx);
    let src_label = format_hir_expr(src, ctx);
    let const_src = dst_item
        .and_then(|id| ctx.slabs.field(id))
        .and_then(|entry| try_preencode_const_move(src, entry, ctx.interner));
    IrOp::Move(IrMoveOp {
        dst_label,
        dst_offset,
        dst_len,
        src_label,
        const_src,
        folded_bytes: None,
        loc,
    })
}

/// Lowers `If` into [`IrOp::If`].
///
/// # Arguments
///
/// * `cond` - Condition predicate.
/// * `then_body` - `THEN` statements.
/// * `else_body` - `ELSE` statements.
/// * `span` - Statement [`SourceSpan`].
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
pub(super) fn lower_if_stmt(
    cond: &HirCondition,
    then_body: &[HirStmt],
    else_body: &[HirStmt],
    span: SourceSpan,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrOp {
    let loc = resolve_ir_loc(span, ctx.source_map, &ctx.slabs.program_loc.file);
    IrOp::If {
        cond_label: format_hir_cond(cond, ctx),
        fast_cmp: false,
        then_ops: lower_stmt_list(then_body, ctx, altered),
        else_ops: lower_stmt_list(else_body, ctx, altered),
        loc,
    }
}

/// Lowers `Loop` into [`IrOp::Loop`].
///
/// # Arguments
///
/// * `test_before` - Loop condition timing.
/// * `until` - Termination condition.
/// * `body` - Loop body statements.
/// * `cycle_step` - Cycle increment statements.
/// * `span` - Statement [`SourceSpan`].
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
pub(super) fn lower_loop_stmt(
    test_before: HirLoopTest,
    until: &HirCondition,
    body: &[HirStmt],
    cycle_step: &[HirStmt],
    span: SourceSpan,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrOp {
    let loc = resolve_ir_loc(span, ctx.source_map, &ctx.slabs.program_loc.file);
    IrOp::Loop {
        test_before: test_before == HirLoopTest::Before,
        until_label: format_hir_cond(until, ctx),
        body_ops: lower_stmt_list(body, ctx, altered),
        step_ops: lower_stmt_list(cycle_step, ctx, altered),
        loc,
    }
}

/// Lowers `PerformRange` into [`IrOp::Perform`].
///
/// # Arguments
///
/// * `start_proc` - Start `ProcedureId`.
/// * `end_proc` - Inclusive end `ProcedureId`.
/// * `span` - Statement [`SourceSpan`].
/// * `ctx` - Lowering context.
pub(super) fn lower_perform_range_stmt(
    start_proc: ProcedureId,
    end_proc: ProcedureId,
    span: SourceSpan,
    ctx: &LowerCtx<'_>,
) -> IrOp {
    let loc = resolve_ir_loc(span, ctx.source_map, &ctx.slabs.program_loc.file);
    let start_name = ctx.proc_names.get(&start_proc).cloned().unwrap_or_default();
    let end_name = ctx.proc_names.get(&end_proc).cloned().unwrap_or_default();
    IrOp::Perform {
        start_id: start_proc,
        end_id: end_proc,
        start_name,
        end_name,
        promoted_fn: None,
        is_tail_call: false,
        loc,
    }
}

/// Lowers `AssignArith` into [`IrArithOp`].
///
/// # Arguments
///
/// * `targets` - Target `(HirPlace, HirRounding)` pairs.
/// * `expr` - Evaluated arithmetic [`HirExpr`].
/// * `on_size_error` - `ON SIZE ERROR` statements.
/// * `not_on_size_error` - `NOT ON SIZE ERROR` statements.
/// * `span` - Statement [`SourceSpan`].
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
pub(super) fn lower_assign_arith_stmt(
    targets: &[(HirPlace, HirRounding)],
    expr: &HirExpr,
    on_size_error: &[HirStmt],
    not_on_size_error: &[HirStmt],
    span: SourceSpan,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrArithOp {
    let loc = resolve_ir_loc(span, ctx.source_map, &ctx.slabs.program_loc.file);
    let ir_targets = collect_arith_targets(targets, ctx);
    let max_digits = estimate_arith_digits(&ir_targets, expr, ctx);
    let op_kind = classify_arith_expr_op(expr);
    let pow10_divisor = detect_pow10_divisor(expr, &ir_targets, ctx.interner);
    IrArithOp {
        op_kind,
        targets: ir_targets,
        expr_label: format_hir_expr(expr, ctx),
        max_digits,
        pow10_divisor,
        fast_width: FastArithWidth::RuntimeDecimal,
        split64: None,
        on_size_error: lower_stmt_list(on_size_error, ctx, altered),
        not_on_size_error: lower_stmt_list(not_on_size_error, ctx, altered),
        loc,
    }
}

/// Lowers `DivideRemainder` into [`IrArithOp`].
///
/// # Arguments
///
/// * `spec` - Divide-remainder specification.
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
pub(super) fn lower_divide_rem_stmt(
    spec: &coblang_hir::HirDivideRemainderSpec,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrArithOp {
    let loc = resolve_ir_loc(spec.span, ctx.source_map, &ctx.slabs.program_loc.file);
    let ir_targets = collect_arith_targets(
        &[
            spec.quotient.clone(),
            (spec.remainder.clone(), HirRounding::Truncate),
        ],
        ctx,
    );
    let max_digits = estimate_arith_digits(&ir_targets, &spec.dividend, ctx);
    let pow10_divisor = detect_const_pow10(&spec.divisor, ctx.interner);
    IrArithOp {
        op_kind: "div_rem",
        targets: ir_targets,
        expr_label: format!(
            "{} / {}",
            format_hir_expr(&spec.dividend, ctx),
            format_hir_expr(&spec.divisor, ctx)
        ),
        max_digits,
        pow10_divisor,
        fast_width: FastArithWidth::RuntimeDecimal,
        split64: None,
        on_size_error: lower_stmt_list(&spec.on_size_error, ctx, altered),
        not_on_size_error: lower_stmt_list(&spec.not_on_size_error, ctx, altered),
        loc,
    }
}

/// Lowers `DISPLAY` into [`IrOp::Display`].
///
/// # Arguments
///
/// * `operands` - Displayed operand expressions.
/// * `device` - Output [`HirDisplayDevice`].
/// * `advancing` - Line [`HirAdvancing`].
/// * `span` - Statement [`SourceSpan`].
/// * `ctx` - Lowering context.
pub(super) fn lower_display_stmt(
    operands: &[HirExpr],
    device: HirDisplayDevice,
    advancing: HirAdvancing,
    span: SourceSpan,
    ctx: &LowerCtx<'_>,
) -> IrOp {
    let loc = resolve_ir_loc(span, ctx.source_map, &ctx.slabs.program_loc.file);
    let ir_ops = operands
        .iter()
        .map(|op| {
            let simple_id = extract_simple_place_id(op);
            let lit_txt = extract_const_display_str(op, ctx.interner);
            (simple_id, format_hir_expr(op, ctx), lit_txt)
        })
        .collect();
    let device_code = match device {
        HirDisplayDevice::Stdout => 0,
        HirDisplayDevice::Stderr => 1,
        HirDisplayDevice::Printer => 2,
        HirDisplayDevice::Syspunch => 3,
    };
    IrOp::Display {
        operands: ir_ops,
        folded_text: None,
        device_code,
        newline: advancing == HirAdvancing::AdvanceLine,
        loc,
    }
}
