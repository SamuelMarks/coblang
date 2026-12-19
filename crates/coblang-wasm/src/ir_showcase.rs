//! Pure-Rust COBOL HIR -> `cobol.*` MLIR -> opaque-pointer LLVM IR (`.ll`) -> multi-target
//! assembly (`.wat` + validated `.wasm`, `x86_64` Intel/AT&T SysV, and `AArch64` AAPCS64) showcase
//! compiler with `-O0`..`-O3` optimization passes and exact 1-based line-correlation provenance.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use coblang_common::{
    CoblangError, ColumnNumber, DataItemId, Dialect, LevelNumber, LineNumber, OptimizationLevel,
    PointerByteWidth, ProcedureId, Result, SourceSpan,
};
use coblang_decimal::{FixedDecimal, OverpunchDialect};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    Comp6Mode, FloatBinaryWidth, FloatDecimalWidth, HirAdvancing, HirBinOp, HirCondition,
    HirConstValue, HirDataItem, HirDecimalSign, HirDisplayDevice, HirExpr, HirFigurative,
    HirInspectAction, HirLoopTest, HirM20Stmt, HirParagraph, HirPlace, HirProgram,
    HirProgramFormatting, HirRelOp, HirReturnMode, HirRounding, HirSignConvention, HirStmt,
    HirStorageSection, HirTruthValue, HirType, NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_pic::{MoveFieldDesc, MoveSource, execute_move, format_field_for_display};

use crate::playground_sdk::{LoweredFrontendUnit, StructuredDiagnostic};
use crate::wasm_binary::{ValidatedWasmArtifactSummary, validate_and_profile_wasm_bytes};

/// Instruction syntax flavor for `x86_64` System V AMD64 assembly output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum X86AsmSyntax {
    /// Intel syntax (`.intel_syntax noprefix`, `mov rax, rdi`).
    Intel,
    /// AT&T syntax (`.att_syntax prefix`, `movq %rdi, %rax`).
    Att,
}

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

/// Target assembly architecture selected for showcase code generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShowcaseAsmTarget {
    /// WebAssembly Text Format (`.wat`) paired with a validated Core WebAssembly `.wasm` binary.
    Wasm32Wat,
    /// 64-bit `x86_64` System V ABI assembly (`Intel` or `AT&T` syntax).
    X86_64(X86AsmSyntax),
    /// 64-bit `AArch64` AAPCS64 assembly.
    Aarch64,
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

/// Inclusive 1-based `[start_line, end_line]` range inside an emitted MLIR, LLVM IR, or ASM text buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IrLineRange {
    /// Validated 1-based first line of the emitted construct.
    pub start_line: LineNumber,
    /// Validated 1-based inclusive last line of the emitted construct (`>= start_line`).
    pub end_line: LineNumber,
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

/// Cross-stage 1-based line correlation linking one COBOL source line to its MLIR, LLVM IR, and ASM line spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineCorrelation {
    /// Validated 1-based COBOL source line number.
    pub source_line: LineNumber,
    /// Inclusive 1-based line range inside `mlir_text`, if lowered.
    pub mlir_range: Option<IrLineRange>,
    /// Inclusive 1-based line range inside `llvm_ir_text`, if lowered.
    pub llvm_range: Option<IrLineRange>,
    /// Inclusive 1-based line range inside `asm_text`, if lowered.
    pub asm_range: Option<IrLineRange>,
}

/// Backing Data Division storage slab category shared by [`compile_hir_showcase`] and the HIR step-debugger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlabSectionKind {
    /// Resident `WORKING-STORAGE` (including `EXTERNAL`, `GLOBAL`, `FILE` record areas, and special registers).
    WorkingStorage,
    /// Per-invocation `LOCAL-STORAGE SECTION`.
    LocalStorage,
    /// Caller-bound `LINKAGE SECTION`.
    Linkage,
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

/// Resolved 1-based source coordinates (`file`, `line`, `column`) attached to an IR declaration or statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrSourceLoc {
    /// Source file display path.
    pub file: String,
    /// Validated 1-based source line.
    pub line: LineNumber,
    /// Validated 1-based source column.
    pub column: ColumnNumber,
    /// Whether this location originated from a real user source span (`true` -> recorded in [`LineCorrelation`]).
    pub track_correlation: bool,
}

/// Resolved Data Division item layout entry inside a [`ProgramSlabPlan`].
#[derive(Debug, Clone)]
pub struct FieldSlabEntry {
    /// Owning HIR [`DataItemId`].
    pub id: DataItemId,
    /// Canonical COBOL data-item name (`"FILLER"` when unnamed).
    pub name: String,
    /// COBOL level number (`1..=49`, `66`, `77`).
    pub level: u8,
    /// Optional parent group [`DataItemId`].
    pub parent: Option<DataItemId>,
    /// Ordered direct child [`DataItemId`]s.
    pub children: Vec<DataItemId>,
    /// Backing storage slab kind.
    pub slab: SlabSectionKind,
    /// Base byte offset of occurrence `(1, ...)` within the slab `Vec<u8>`.
    pub slab_offset: usize,
    /// Single-occurrence byte size (`>= 1`).
    pub single_byte_size: usize,
    /// Total static byte size across all `OCCURS` multipliers (`>= 1`).
    pub total_byte_size: usize,
    /// Human-readable COBOL `USAGE` / storage representation label (`"COMP-3"`, `"COMP-5"`, `"PIC U(n)"`, etc.).
    pub usage_label: &'static str,
    /// Synthesized `PICTURE` / layout summary string (e.g. `"S9(7)V99"`, `"X(16)"`, `"U(8)"`).
    pub pic_summary: String,
    /// Runtime [`MoveFieldDesc`] driving `coblang-pic` `MOVE`, numeric decoding, and `DISPLAY` formatting.
    pub desc: MoveFieldDesc,
    /// Whether this item is an internal compiler-synthesized special register (`RETURN-CODE`, `TALLY`, etc.).
    pub is_special_register: bool,
    /// Resolved source location of the declaration.
    pub loc: IrSourceLoc,
}

/// Flat `Vec<u8>` initial storage slabs and per-item layout directory for one [`HirProgram`].
#[derive(Debug, Clone)]
pub struct ProgramSlabPlan {
    /// Canonical `PROGRAM-ID` name.
    pub program_name: String,
    /// Sanitized lowercase symbol stem (`[a-z0-9_]+`) for IR identifiers.
    pub symbol_stem: String,
    /// Initial `WORKING-STORAGE` byte image (`VALUE` clauses pre-encoded).
    pub working_init: Vec<u8>,
    /// Initial `LOCAL-STORAGE` byte image (`VALUE` clauses pre-encoded).
    pub local_init: Vec<u8>,
    /// Initial `LINKAGE` default byte image (used when running standalone in debugger/showcase).
    pub linkage_init: Vec<u8>,
    /// Ordered user & special-register field layout entries.
    pub fields: Vec<FieldSlabEntry>,
    /// Fast lookup mapping `DataItemId::as_u32() as usize` -> index into `fields`.
    pub field_index_by_id: BTreeMap<DataItemId, usize>,
    /// Declaration location of the owning `PROGRAM-ID`.
    pub program_loc: IrSourceLoc,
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
                ptr_width,
                source_map,
                interner,
                &program_loc.file,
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

/// Complete multi-stage IR showcase compilation output for one COBOL unit.
#[derive(Debug, Clone)]
pub struct ShowcaseCompileOutput {
    /// Active COBOL dialect used during compilation.
    pub dialect: Dialect,
    /// Active optimization level (`-O0`..`-O3`, `-Os`, `-Oz`).
    pub opt_level: OptimizationLevel,
    /// Selected target assembly backend (`.wat`, `x86_64` Intel/AT&T, or `AArch64`).
    pub asm_target: ShowcaseAsmTarget,
    /// Textual `cobol.*` / `scf.*` / `arith.*` / `func.*` MLIR listing with `loc(...)` annotations.
    pub mlir_text: String,
    /// Textual target-configured opaque-pointer LLVM IR (`.ll`) listing with `!dbg` annotations.
    pub llvm_ir_text: String,
    /// Textual target assembly listing (`.wat`, `x86_64`, or `AArch64`).
    pub asm_text: String,
    /// Validated standalone Core WebAssembly binary (`.wasm`).
    pub executable_wasm_bytes: Vec<u8>,
    /// RFC 4648 Base64 encoding of `executable_wasm_bytes` (`executableWasmBase64`).
    pub executable_wasm_base64: String,
    /// Structural validation & section telemetry summary of `executable_wasm_bytes`.
    pub wasm_summary: ValidatedWasmArtifactSummary,
    /// Sorted 1-based `sourceLine -> (mlirRange, llvmRange, asmRange)` provenance table.
    pub line_correlations: Vec<LineCorrelation>,
    /// Structured frontend warning/note diagnostics with 1-based span coordinates.
    pub diagnostics: Vec<StructuredDiagnostic>,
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

// ============================================================================
// Pure-Rust Intermediate Showcase IR & `-O0`..`-O3` Optimization Passes
// ============================================================================

/// Fast-path integer width selected by the `-O1`..`-O3` `FastDecimal` promotion pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FastArithWidth {
    /// Unpromoted 38/76-digit runtime decimal call (`-O0` or `> 37` digits).
    RuntimeDecimal,
    /// Promoted 64-bit hardware integer SSA (`<= 18` digits).
    I64,
    /// Promoted 128-bit integer SSA (`19..=37` digits).
    I128,
}

/// Split-64 magic-multiply reciprocal annotation for `10^k` scaled division (`-O2`..`-O3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Split64DivInfo {
    /// Decimal power-of-ten exponent `k` (`1..=18`).
    pow10_exp: u8,
    /// 64-bit reciprocal multiplier.
    magic_mul: u64,
    /// Post-multiply right-shift count.
    post_shift: u8,
}

/// Lowered target reference on an arithmetic operation.
#[derive(Debug, Clone)]
struct IrArithTarget {
    /// Target field [`DataItemId`].
    item_id: DataItemId,
    /// Canonical target field name.
    name: String,
    /// Byte offset inside the target's slab.
    offset: usize,
    /// Declared decimal digit capacity (`0` when non-decimal).
    digits: u8,
    /// Declared decimal scale factor (`0` when unscaled).
    scale: i16,
    /// Rounding mode (`TRUNCATE`, `NEAREST-AWAY-FROM-ZERO`, etc.).
    rounding: HirRounding,
}

/// String manipulation verb discriminator in [`IrOp::StringManip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IrStringVerbKind {
    /// `STRING ... INTO ...`.
    StringConcat,
    /// `UNSTRING ... INTO ...`.
    UnstringSplit,
    /// `INSPECT ... TALLYING / REPLACING / CONVERTING`.
    InspectScan,
}

impl IrStringVerbKind {
    /// Returns `(mlir_op, llvm_rt_fn)` names for `self`.
    const fn ir_names(self) -> (&'static str, &'static str) {
        match self {
            Self::StringConcat => ("cobol.string", "__coblang_rt_string"),
            Self::UnstringSplit => ("cobol.unstring", "__coblang_rt_unstring"),
            Self::InspectScan => ("cobol.inspect", "__coblang_rt_inspect"),
        }
    }
}

/// Payload of an [`IrOp::Arith`] operation (`COMPUTE` / `ADD` / `SUBTRACT` / `MULTIPLY` / `DIVIDE`).
#[derive(Debug, Clone)]
struct IrArithOp {
    /// Arithmetic verb/operator summary (`"add"`, `"sub"`, `"mul"`, `"div"`, `"div_rem"`, `"compute"`).
    op_kind: &'static str,
    /// Receiving target descriptors.
    targets: Vec<IrArithTarget>,
    /// Formatted arithmetic expression text.
    expr_label: String,
    /// Maximum decimal digits across targets and operands (`1..=38`).
    max_digits: u8,
    /// Positive power-of-ten divisor or scale shift (`> 0` on `DIVIDE` / fractional rescaling).
    pow10_divisor: Option<u8>,
    /// Promoted `FastDecimal` integer width (`RuntimeDecimal`, `I64`, `I128`).
    fast_width: FastArithWidth,
    /// Split-64 `10^k` magic-multiply reciprocal (`-O2`+).
    split64: Option<Split64DivInfo>,
    /// Lowered `ON SIZE ERROR` handler operations.
    on_size_error: Vec<IrOp>,
    /// Lowered `NOT ON SIZE ERROR` handler operations.
    not_on_size_error: Vec<IrOp>,
    /// Source span coordinates.
    loc: IrSourceLoc,
}

/// Payload of an [`IrOp::Move`] operation.
#[derive(Debug, Clone)]
struct IrMoveOp {
    /// Formatted destination symbol/place text.
    dst_label: String,
    /// Destination byte offset in slab.
    dst_offset: usize,
    /// Destination byte width.
    dst_len: usize,
    /// Source expression summary.
    src_label: String,
    /// Compile-time constant source value (when literal/figurative into simple destination).
    const_src: Option<ConstInitBytes>,
    /// Pre-encoded bytes populated by the `-O1`..`-O3` constant `MOVE` folding pass.
    folded_bytes: Option<Vec<u8>>,
    /// Source span coordinates.
    loc: IrSourceLoc,
}

/// Payload of an [`IrOp::StringManip`] (`STRING`, `UNSTRING`, `INSPECT`) operation.
#[derive(Debug, Clone)]
struct IrStringManipOp {
    /// Specific string verb.
    verb: IrStringVerbKind,
    /// Target place summary.
    target_label: String,
    /// Clause summary string.
    detail: String,
    /// `ON OVERFLOW` handler operations.
    on_overflow: Vec<IrOp>,
    /// `NOT ON OVERFLOW` handler operations.
    not_on_overflow: Vec<IrOp>,
    /// Source span coordinates.
    loc: IrSourceLoc,
}

/// Payload of an [`IrOp::JsonGenerate`] operation.
#[derive(Debug, Clone)]
struct IrJsonGenerateOp {
    /// Destination buffer field label.
    dst_label: String,
    /// Source record/group field label.
    src_label: String,
    /// Destination byte offset.
    dst_offset: usize,
    /// Source byte offset.
    src_offset: usize,
    /// `ON EXCEPTION` handler operations.
    on_exception: Vec<IrOp>,
    /// `NOT ON EXCEPTION` handler operations.
    not_on_exception: Vec<IrOp>,
    /// Source span coordinates.
    loc: IrSourceLoc,
}

/// Pure-Rust lowered operation node powering MLIR, LLVM IR, `.wat`/`.wasm`, `x86_64`, and `AArch64` emission.
#[derive(Debug, Clone)]
enum IrOp {
    /// `MOVE src TO dst`, optionally constant-folded to pre-encoded storage bytes at `-O1`+.
    Move(IrMoveOp),
    /// `COMPUTE` / `ADD` / `SUBTRACT` / `MULTIPLY` / `DIVIDE` (`ROUNDED` & `ON SIZE ERROR`).
    Arith(IrArithOp),
    /// `IF` / desugared `EVALUATE` / `SEARCH` conditional branch.
    If {
        /// Formatted condition predicate text.
        cond_label: String,
        /// Whether condition was promoted to integer SSA `arith.cmpi`.
        fast_cmp: bool,
        /// `THEN` branch operations.
        then_ops: Vec<Self>,
        /// `ELSE` branch operations.
        else_ops: Vec<Self>,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// `PERFORM UNTIL` / `PERFORM VARYING` / `SEARCH` / `SEARCH ALL` structured loop.
    Loop {
        /// `true` for `WITH TEST BEFORE`, `false` for `WITH TEST AFTER`.
        test_before: bool,
        /// Formatted termination condition text.
        until_label: String,
        /// Loop body operations.
        body_ops: Vec<Self>,
        /// Cycle latch / increment operations.
        step_ops: Vec<Self>,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// Out-of-line `PERFORM start_proc [THRU end_proc]`.
    Perform {
        /// Start `ProcedureId`.
        start_id: ProcedureId,
        /// Inclusive end `ProcedureId`.
        end_id: ProcedureId,
        /// Start paragraph canonical name.
        start_name: String,
        /// End paragraph canonical name.
        end_name: String,
        /// Promoted private function symbol (`Some("__perform_...")` at `-O2`+ when non-overlapping).
        promoted_fn: Option<String>,
        /// Whether this promoted `PERFORM` sits in tail position (`return_call` / `jmp` / `b`).
        is_tail_call: bool,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// `STRING`, `UNSTRING`, or `INSPECT` operation.
    StringManip(IrStringManipOp),
    /// `DISPLAY` output emission.
    Display {
        /// Ordered `(optional_simple_item_id, formatted_expr, literal_text)` operands.
        operands: Vec<(Option<DataItemId>, String, Option<String>)>,
        /// Folded combined display text when all operands are compile-time constants (`-O1`+).
        folded_text: Option<String>,
        /// Runtime output device selector (`0` = stdout, `1` = stderr).
        device_code: i32,
        /// Whether a trailing LF (`\n`) is appended.
        newline: bool,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// `JSON GENERATE dst FROM src`.
    JsonGenerate(IrJsonGenerateOp),
    /// `STOP RUN`, `GOBACK`, or `EXIT PROGRAM`.
    Return {
        /// Termination flavor.
        mode: HirReturnMode,
        /// Optional return-code expression text.
        code_label: Option<String>,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// General runtime-dispatched COBOL operation (`INITIALIZE`, `CALL`, `ACCEPT`, `GOTO`, file I/O, etc.).
    RuntimeDispatch {
        /// Canonical `cobol.*` MLIR op name.
        mlir_op: &'static str,
        /// Runtime C-ABI helper name (`__coblang_rt_*`).
        rt_symbol: &'static str,
        /// Human-readable attribute summary.
        detail: String,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
}

/// Pre-encoded constant source representation for constant `MOVE` folding.
#[derive(Debug, Clone)]
struct ConstInitBytes {
    /// Destination field [`DataItemId`].
    dst_item: DataItemId,
    /// Pre-encoded destination field bytes for this constant `MOVE`.
    encoded_dst: Vec<u8>,
    /// Human-readable display rendering of the stored destination field.
    display_text: String,
}

/// Lowered paragraph / procedure block inside [`ShowcaseIrProgram`].
#[derive(Debug, Clone)]
struct IrProcedureBlock {
    /// HIR `ProcedureId`.
    id: ProcedureId,
    /// Canonical COBOL paragraph/section name.
    cobol_name: String,
    /// Sanitized symbol suffix (`[a-z0-9_]+`).
    sym_name: String,
    /// Whether this paragraph was promoted to a standalone private function (`@__perform_<sym_name>`).
    promoted_fn: Option<String>,
    /// Lowered operations inside this paragraph.
    ops: Vec<IrOp>,
    /// Paragraph header source location.
    loc: IrSourceLoc,
}

/// Complete pure-Rust showcase IR representation of one [`HirProgram`].
#[derive(Debug, Clone)]
struct ShowcaseIrProgram {
    /// Canonical `PROGRAM-ID` name.
    program_name: String,
    /// Sanitized lowercase symbol stem.
    symbol_stem: String,
    /// Top-level entry statements preceding the first paragraph.
    entry_ops: Vec<IrOp>,
    /// Ordered paragraph/section blocks.
    procedures: Vec<IrProcedureBlock>,
    /// Set of `ProcedureId`s targeted by `ALTER` (ineligible for function promotion).
    altered_procs: BTreeSet<ProcedureId>,
    /// Program header source location.
    loc: IrSourceLoc,
}

/// Line-counting text buffer recording exact 1-based `source_line -> IrLineRange` provenance.
struct TrackedTextBuilder {
    /// Accumulated text buffer.
    buf: String,
    /// Current 1-based line cursor (`1` before any newline is written).
    current_line: u32,
    /// Recorded `source_line -> IrLineRange` spans.
    ranges: BTreeMap<LineNumber, IrLineRange>,
}

impl TrackedTextBuilder {
    /// Creates an empty [`TrackedTextBuilder`] positioned at line `1`.
    fn new() -> Self {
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
    fn push_untracked(&mut self, line_text: &str) {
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
    fn push_tracked(&mut self, loc: &IrSourceLoc, line_text: &str) {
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
    fn finish(self) -> (String, BTreeMap<LineNumber, IrLineRange>) {
        (self.buf, self.ranges)
    }
}

// ============================================================================
// HIR -> Showcase IR Lowering
// ============================================================================

/// Shared immutable context during HIR-to-[`ShowcaseIrProgram`] lowering.
struct LowerCtx<'a> {
    ///Owning [`HirProgram`].
    prog: &'a HirProgram,
    /// Precomputed Data Division slab layout.
    slabs: &'a ProgramSlabPlan,
    /// [`SourceMap`] resolving spans.
    source_map: &'a SourceMap,
    /// [`SymbolInterner`] resolving symbols.
    interner: &'a SymbolInterner,
    /// Map of `ProcedureId` -> canonical paragraph name.
    proc_names: BTreeMap<ProcedureId, String>,
}

/// Lowers `prog` into a [`ShowcaseIrProgram`] prior to `-O0`..`-O3` optimization passes.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `slabs` - Precomputed [`ProgramSlabPlan`].
/// * `source_map` - [`SourceMap`] for span resolution.
/// * `interner` - [`SymbolInterner`] for identifier resolution.
fn lower_program_to_showcase_ir(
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
fn lower_paragraph(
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
fn lower_stmt_list(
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
fn lower_single_stmt(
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
fn lower_return_stmt(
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
fn lower_alter_stmt(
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
fn lower_move_stmt(src: &HirExpr, dst: &HirPlace, span: SourceSpan, ctx: &LowerCtx<'_>) -> IrOp {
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
fn lower_if_stmt(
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
fn lower_loop_stmt(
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
fn lower_perform_range_stmt(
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
fn lower_assign_arith_stmt(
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
fn lower_divide_rem_stmt(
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
fn lower_display_stmt(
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

/// Lowers `STRING` into [`IrOp::StringManip`].
///
/// # Arguments
///
/// * `spec` - `STRING` specification.
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
fn lower_string_verb_stmt(
    spec: &coblang_hir::HirStringSpec,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrOp {
    let loc = resolve_ir_loc(spec.span, ctx.source_map, &ctx.slabs.program_loc.file);
    let (_, target_label, _, _) = describe_place(&spec.into, ctx);
    IrOp::StringManip(IrStringManipOp {
        verb: IrStringVerbKind::StringConcat,
        target_label,
        detail: format!("pieces={}", spec.pieces.len()),
        on_overflow: lower_stmt_list(&spec.on_overflow, ctx, altered),
        not_on_overflow: lower_stmt_list(&spec.not_on_overflow, ctx, altered),
        loc,
    })
}

/// Lowers `UNSTRING` into [`IrOp::StringManip`].
///
/// # Arguments
///
/// * `spec` - `UNSTRING` specification.
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
fn lower_unstring_stmt(
    spec: &coblang_hir::HirUnstringSpec,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrOp {
    let loc = resolve_ir_loc(spec.span, ctx.source_map, &ctx.slabs.program_loc.file);
    let (_, target_label, _, _) = describe_place(&spec.source, ctx);
    IrOp::StringManip(IrStringManipOp {
        verb: IrStringVerbKind::UnstringSplit,
        target_label,
        detail: format!(
            "delims={}, targets={}",
            spec.delimiters.len(),
            spec.targets.len()
        ),
        on_overflow: lower_stmt_list(&spec.on_overflow, ctx, altered),
        not_on_overflow: lower_stmt_list(&spec.not_on_overflow, ctx, altered),
        loc,
    })
}

/// Lowers `INSPECT` into [`IrOp::StringManip`].
///
/// # Arguments
///
/// * `spec` - `INSPECT` specification.
/// * `ctx` - Lowering context.
fn lower_inspect_stmt(spec: &coblang_hir::HirInspectSpec, ctx: &LowerCtx<'_>) -> IrOp {
    let loc = resolve_ir_loc(spec.span, ctx.source_map, &ctx.slabs.program_loc.file);
    let (_, target_label, _, _) = describe_place(&spec.target, ctx);
    let detail = match &spec.action {
        HirInspectAction::TallyAndReplace {
            tallies, replaces, ..
        } => format!("tallies={}, replaces={}", tallies.len(), replaces.len()),
        HirInspectAction::Converting(_) => String::from("converting"),
    };
    IrOp::StringManip(IrStringManipOp {
        verb: IrStringVerbKind::InspectScan,
        target_label,
        detail,
        on_overflow: Vec::new(),
        not_on_overflow: Vec::new(),
        loc,
    })
}

/// Lowers Milestone M20 (`JSON GENERATE`, `JSON PARSE`, `XML`, OO, etc.) statements into [`IrOp`].
///
/// # Arguments
///
/// * `m20` - Source [`HirM20Stmt`].
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
/// * `out` - Destination operation list.
fn lower_m20_stmt(
    m20: &HirM20Stmt,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
    out: &mut Vec<IrOp>,
) {
    let def_file = &ctx.slabs.program_loc.file;
    if let HirM20Stmt::JsonGenerate(jg) = m20 {
        let loc = resolve_ir_loc(jg.span, ctx.source_map, def_file);
        let (_, dst_label, dst_offset, _) = describe_place(&jg.destination, ctx);
        let (_, src_label, src_offset, _) = describe_place(&jg.source, ctx);
        out.push(IrOp::JsonGenerate(IrJsonGenerateOp {
            dst_label,
            src_label,
            dst_offset,
            src_offset,
            on_exception: lower_stmt_list(&jg.on_exception, ctx, altered),
            not_on_exception: lower_stmt_list(&jg.not_on_exception, ctx, altered),
            loc,
        }));
    } else {
        let loc = resolve_ir_loc(m20.span(), ctx.source_map, def_file);
        out.push(IrOp::RuntimeDispatch {
            mlir_op: "cobol.xml_json",
            rt_symbol: "__coblang_rt_m20_op",
            detail: String::from("m20_extended"),
            loc,
        });
    }
}

// ============================================================================
// Showcase Optimization Pipeline (`-O0` .. `-O3`, `-Os`, `-Oz`)
// ============================================================================

/// Runs `-O0`..`-O3` showcase optimization passes over `ir_prog` in place.
///
/// - `-O1` / `-Os` / `-Oz`: Constant `MOVE` folding + `FastDecimal` `i64`/`i128` promotion.
/// - `-O2` / `-O3`: Split-64 `10^k` magic-multiply division + non-overlapping `PERFORM` function promotion.
///
/// # Arguments
///
/// * `ir_prog` - Mutable [`ShowcaseIrProgram`].
/// * `opt_level` - Requested [`OptimizationLevel`].
fn run_showcase_opt_passes(ir_prog: &mut ShowcaseIrProgram, opt_level: OptimizationLevel) {
    if opt_level == OptimizationLevel::O0 {
        return;
    }

    let enable_split64_and_perform =
        matches!(opt_level, OptimizationLevel::O2 | OptimizationLevel::O3);

    let mut known_consts: BTreeMap<DataItemId, String> = BTreeMap::new();
    optimize_op_block(
        &mut ir_prog.entry_ops,
        enable_split64_and_perform,
        &mut known_consts,
    );
    for proc_blk in &mut ir_prog.procedures {
        let mut blk_consts = BTreeMap::new();
        optimize_op_block(
            &mut proc_blk.ops,
            enable_split64_and_perform,
            &mut blk_consts,
        );
    }

    if enable_split64_and_perform {
        promote_non_overlapping_performs(ir_prog);
    }
}

/// Applies constant `MOVE` folding, `FastDecimal` `i64`/`i128` promotion, and optional split-64
/// `10^k` magic-multiply division across a contiguous `ops` slice.
///
/// # Arguments
///
/// * `ops` - Mutable slice of [`IrOp`]s.
/// * `enable_split64` - `true` at `-O2` and `-O3`.
/// * `known_display` - Block-local map of `DataItemId -> display_text` from folded constant `MOVE`s.
fn optimize_op_block(
    ops: &mut [IrOp],
    enable_split64: bool,
    known_display: &mut BTreeMap<DataItemId, String>,
) {
    for op in ops {
        optimize_single_op(op, enable_split64, known_display);
    }
}

/// Optimizes one [`IrOp`] in place under the active optimization tier.
///
/// # Arguments
///
/// * `op` - Mutable [`IrOp`].
/// * `enable_split64` - `true` at `-O2` and `-O3`.
/// * `known_display` - Block-local map of `DataItemId -> display_text`.
fn optimize_single_op(
    op: &mut IrOp,
    enable_split64: bool,
    known_display: &mut BTreeMap<DataItemId, String>,
) {
    match op {
        IrOp::Move(mv) => {
            if let Some(csrc) = &mv.const_src {
                mv.folded_bytes = Some(csrc.encoded_dst.clone());
                known_display.insert(csrc.dst_item, csrc.display_text.clone());
            } else {
                known_display.clear();
            }
        }
        IrOp::Arith(arith) => {
            for t in &arith.targets {
                known_display.remove(&t.item_id);
            }
            arith.fast_width = match arith.max_digits {
                0..=18 => FastArithWidth::I64,
                19..=37 => FastArithWidth::I128,
                _ => FastArithWidth::RuntimeDecimal,
            };
            if enable_split64 && let Some(k) = arith.pow10_divisor {
                let (magic_mul, post_shift) = compute_split64_pow10_magic(k);
                arith.split64 = Some(Split64DivInfo {
                    pow10_exp: k,
                    magic_mul,
                    post_shift,
                });
            }
            optimize_op_block(
                &mut arith.on_size_error,
                enable_split64,
                &mut BTreeMap::new(),
            );
            optimize_op_block(
                &mut arith.not_on_size_error,
                enable_split64,
                &mut BTreeMap::new(),
            );
        }
        IrOp::Display {
            operands,
            folded_text,
            newline,
            ..
        } => {
            try_fold_display_operands(operands, *newline, known_display, folded_text);
        }
        IrOp::If {
            fast_cmp,
            then_ops,
            else_ops,
            ..
        } => {
            *fast_cmp = true;
            optimize_op_block(then_ops, enable_split64, &mut known_display.clone());
            optimize_op_block(else_ops, enable_split64, &mut known_display.clone());
            known_display.clear();
        }
        IrOp::Loop {
            body_ops, step_ops, ..
        } => {
            known_display.clear();
            optimize_op_block(body_ops, enable_split64, &mut BTreeMap::new());
            optimize_op_block(step_ops, enable_split64, &mut BTreeMap::new());
        }
        IrOp::StringManip(sm) => {
            known_display.clear();
            optimize_op_block(&mut sm.on_overflow, enable_split64, &mut BTreeMap::new());
            optimize_op_block(
                &mut sm.not_on_overflow,
                enable_split64,
                &mut BTreeMap::new(),
            );
        }
        IrOp::JsonGenerate(jg) => {
            known_display.clear();
            optimize_op_block(&mut jg.on_exception, enable_split64, &mut BTreeMap::new());
            optimize_op_block(
                &mut jg.not_on_exception,
                enable_split64,
                &mut BTreeMap::new(),
            );
        }
        IrOp::Perform { .. } | IrOp::Return { .. } | IrOp::RuntimeDispatch { .. } => {
            known_display.clear();
        }
    }
}

/// Folds `DISPLAY` operands into a single constant string when all operands are known constants.
///
/// # Arguments
///
/// * `operands` - Lowered `DISPLAY` operand triples.
/// * `newline` - Whether a trailing `\n` is appended.
/// * `known_display` - Known folded field display strings.
/// * `folded_text` - Destination folded display string slot.
fn try_fold_display_operands(
    operands: &[(Option<DataItemId>, String, Option<String>)],
    newline: bool,
    known_display: &BTreeMap<DataItemId, String>,
    folded_text: &mut Option<String>,
) {
    let mut combined = String::new();
    for (item_opt, _, lit_opt) in operands {
        if let Some(lit) = lit_opt {
            combined.push_str(lit);
        } else if let Some(val) = item_opt.and_then(|id| known_display.get(&id)) {
            combined.push_str(val);
        } else {
            return;
        }
    }
    if newline {
        combined.push('\n');
    }
    *folded_text = Some(combined);
}

/// Promotes non-overlapping single-paragraph `PERFORM` targets (not mutated by `ALTER` and not
/// overlapped by multi-paragraph `PERFORM ... THRU` ranges) into private functions, marking tail calls.
///
/// # Arguments
///
/// * `ir_prog` - Mutable [`ShowcaseIrProgram`].
fn promote_non_overlapping_performs(ir_prog: &mut ShowcaseIrProgram) {
    let mut single_targets = BTreeSet::new();
    let mut range_spans: Vec<(u32, u32)> = Vec::new();
    collect_perform_ranges(&ir_prog.entry_ops, &mut single_targets, &mut range_spans);
    for blk in &ir_prog.procedures {
        collect_perform_ranges(&blk.ops, &mut single_targets, &mut range_spans);
    }

    let mut promoted_map: BTreeMap<ProcedureId, String> = BTreeMap::new();
    for blk in &mut ir_prog.procedures {
        let pid = blk.id.as_u32();
        let in_multi_range = range_spans
            .iter()
            .any(|&(lo, hi)| lo != hi && pid >= lo && pid <= hi);
        if single_targets.contains(&blk.id)
            && !in_multi_range
            && !ir_prog.altered_procs.contains(&blk.id)
        {
            let fn_sym = format!("__perform_{}", blk.sym_name);
            blk.promoted_fn = Some(fn_sym.clone());
            promoted_map.insert(blk.id, fn_sym);
        }
    }

    if promoted_map.is_empty() {
        return;
    }
    rewrite_promoted_calls(&mut ir_prog.entry_ops, &promoted_map, false);
    for blk in &mut ir_prog.procedures {
        let is_promoted_body = blk.promoted_fn.is_some();
        rewrite_promoted_calls(&mut blk.ops, &promoted_map, is_promoted_body);
    }
}

/// Collects all `PERFORM` single-paragraph targets and `(start, end)` ranges across `ops`.
///
/// # Arguments
///
/// * `ops` - Operation slice to inspect.
/// * `singles` - Accumulator of `start == end` `ProcedureId`s.
/// * `ranges` - Accumulator of `(start_u32, end_u32)` pairs.
fn collect_perform_ranges(
    ops: &[IrOp],
    singles: &mut BTreeSet<ProcedureId>,
    ranges: &mut Vec<(u32, u32)>,
) {
    for op in ops {
        match op {
            IrOp::Perform {
                start_id, end_id, ..
            } => {
                if start_id == end_id {
                    singles.insert(*start_id);
                }
                ranges.push((start_id.as_u32(), end_id.as_u32()));
            }
            IrOp::If {
                then_ops, else_ops, ..
            } => {
                collect_perform_ranges(then_ops, singles, ranges);
                collect_perform_ranges(else_ops, singles, ranges);
            }
            IrOp::Loop {
                body_ops, step_ops, ..
            } => {
                collect_perform_ranges(body_ops, singles, ranges);
                collect_perform_ranges(step_ops, singles, ranges);
            }
            IrOp::Arith(arith) => {
                collect_perform_ranges(&arith.on_size_error, singles, ranges);
                collect_perform_ranges(&arith.not_on_size_error, singles, ranges);
            }
            IrOp::StringManip(sm) => {
                collect_perform_ranges(&sm.on_overflow, singles, ranges);
                collect_perform_ranges(&sm.not_on_overflow, singles, ranges);
            }
            IrOp::JsonGenerate(jg) => {
                collect_perform_ranges(&jg.on_exception, singles, ranges);
                collect_perform_ranges(&jg.not_on_exception, singles, ranges);
            }
            IrOp::Move(_)
            | IrOp::Display { .. }
            | IrOp::Return { .. }
            | IrOp::RuntimeDispatch { .. } => {}
        }
    }
}

/// Rewrites eligible `IrOp::Perform` nodes to direct promoted function calls, flagging tail calls.
///
/// # Arguments
///
/// * `ops` - Mutable operation slice.
/// * `promoted_map` - Mapping of promoted `ProcedureId -> fn_symbol`.
/// * `allow_tail` - Whether the final operation in `ops` sits in function-return tail position.
fn rewrite_promoted_calls(
    ops: &mut [IrOp],
    promoted_map: &BTreeMap<ProcedureId, String>,
    allow_tail: bool,
) {
    let len = ops.len();
    for (idx, op) in ops.iter_mut().enumerate() {
        let is_last = allow_tail && (idx + 1 == len);
        match op {
            IrOp::Perform {
                start_id,
                end_id,
                promoted_fn,
                is_tail_call,
                ..
            } => {
                if start_id == end_id
                    && let Some(sym) = promoted_map.get(start_id)
                {
                    *promoted_fn = Some(sym.clone());
                    *is_tail_call = is_last;
                }
            }
            IrOp::If {
                then_ops, else_ops, ..
            } => {
                rewrite_promoted_calls(then_ops, promoted_map, is_last);
                rewrite_promoted_calls(else_ops, promoted_map, is_last);
            }
            IrOp::Loop {
                body_ops, step_ops, ..
            } => {
                rewrite_promoted_calls(body_ops, promoted_map, false);
                rewrite_promoted_calls(step_ops, promoted_map, false);
            }
            IrOp::Arith(arith) => {
                rewrite_promoted_calls(&mut arith.on_size_error, promoted_map, is_last);
                rewrite_promoted_calls(&mut arith.not_on_size_error, promoted_map, is_last);
            }
            IrOp::StringManip(sm) => {
                rewrite_promoted_calls(&mut sm.on_overflow, promoted_map, is_last);
                rewrite_promoted_calls(&mut sm.not_on_overflow, promoted_map, is_last);
            }
            IrOp::JsonGenerate(jg) => {
                rewrite_promoted_calls(&mut jg.on_exception, promoted_map, is_last);
                rewrite_promoted_calls(&mut jg.not_on_exception, promoted_map, is_last);
            }
            IrOp::Move(_)
            | IrOp::Display { .. }
            | IrOp::Return { .. }
            | IrOp::RuntimeDispatch { .. } => {}
        }
    }
}

// ============================================================================
// Stage 2.1: `cobol.*` MLIR Textual Emitter & Line Provenance
// ============================================================================

/// Formats `ir_prog` and `slabs` into canonical `cobol.*`, `scf.*`, `arith.*`, and `func.*` MLIR text.
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `opt_level` - Active [`OptimizationLevel`].
fn emit_mlir_showcase(
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    opt_level: OptimizationLevel,
) -> (String, BTreeMap<LineNumber, IrLineRange>) {
    let mut tb = TrackedTextBuilder::new();
    tb.push_untracked(&format!(
        "module attributes {{cobol.program_id = \"{}\", cobol.opt_level = \"{}\"}} {{",
        escape_mlir_str(&ir_prog.program_name),
        opt_level.as_flag()
    ));

    for slab in [
        SlabSectionKind::WorkingStorage,
        SlabSectionKind::LocalStorage,
        SlabSectionKind::Linkage,
    ] {
        let bytes = slabs.initial_bytes(slab);
        if !bytes.is_empty() {
            let (data_prefix, bss_tail) = split_data_and_bss_tail(bytes);
            let hex_preview = format_hex_preview(data_prefix, 32);
            tb.push_tracked(
                &slabs.program_loc,
                &format!(
                    "  cobol.global_storage @{}_{} {{section = \"{}\", total_bytes = {} : i64, init_prefix_bytes = {} : i64, bss_zero_tail = {} : i64, init_hex = \"{}\"}} {}",
                    slab.symbol_prefix(),
                    slabs.symbol_stem,
                    slab.section_label(),
                    bytes.len(),
                    data_prefix.len(),
                    bss_tail,
                    hex_preview,
                    format_mlir_loc(&slabs.program_loc)
                ),
            );
        }
    }

    for field in &slabs.fields {
        if field.is_special_register {
            continue;
        }
        tb.push_tracked(
            &field.loc,
            &format!(
                "  cobol.field_decl @{} {{section = \"{}\", level = {} : i8, offset = {} : i64, size = {} : i64, usage = \"{}\", pic = \"{}\"}} {}",
                sanitize_ir_symbol(&field.name),
                field.slab.section_label(),
                field.level,
                field.slab_offset,
                field.total_byte_size,
                field.usage_label,
                escape_mlir_str(&field.pic_summary),
                format_mlir_loc(&field.loc)
            ),
        );
    }

    for blk in &ir_prog.procedures {
        if let Some(fn_sym) = &blk.promoted_fn {
            tb.push_tracked(
                &blk.loc,
                &format!(
                    "  func.func private @{fn_sym}() attributes {{cobol.promoted_paragraph = \"{}\"}} {{",
                    escape_mlir_str(&blk.cobol_name)
                ),
            );
            emit_mlir_ops(&mut tb, &blk.ops, 4);
            tb.push_tracked(
                &blk.loc,
                &format!("    func.return {}", format_mlir_loc(&blk.loc)),
            );
            tb.push_untracked("  }");
        }
    }

    tb.push_tracked(
        &ir_prog.loc,
        &format!("  func.func @{}() -> i32 {{", ir_prog.symbol_stem),
    );
    emit_mlir_ops(&mut tb, &ir_prog.entry_ops, 4);
    for blk in &ir_prog.procedures {
        if blk.promoted_fn.is_none() {
            tb.push_tracked(
                &blk.loc,
                &format!(
                    "    // paragraph {} {}",
                    blk.cobol_name,
                    format_mlir_loc(&blk.loc)
                ),
            );
            emit_mlir_ops(&mut tb, &blk.ops, 4);
        }
    }
    tb.push_untracked("    %c0_i32 = arith.constant 0 : i32");
    tb.push_untracked("    func.return %c0_i32 : i32");
    tb.push_untracked("  }");
    tb.push_untracked("}");
    tb.finish()
}

/// Emits a slice of [`IrOp`]s as indented MLIR text lines into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ops` - Slice of lowered operations.
/// * `indent` - Leading space count.
fn emit_mlir_ops(tb: &mut TrackedTextBuilder, ops: &[IrOp], indent: usize) {
    let pad = " ".repeat(indent);
    for op in ops {
        emit_single_mlir_op(tb, op, &pad, indent);
    }
}

/// Emits one [`IrOp`] as indented MLIR text into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `op` - Lowered [`IrOp`].
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
fn emit_single_mlir_op(tb: &mut TrackedTextBuilder, op: &IrOp, pad: &str, indent: usize) {
    let loc_s = format_mlir_loc(op_loc(op));
    match op {
        IrOp::Move(mv) => emit_mlir_move_op(tb, mv, pad, &loc_s),
        IrOp::Arith(arith) => emit_mlir_arith_op(tb, arith, pad, indent, &loc_s),
        IrOp::If {
            cond_label,
            fast_cmp,
            then_ops,
            else_ops,
            loc,
        } => emit_mlir_if_op(
            tb, cond_label, *fast_cmp, then_ops, else_ops, loc, pad, indent, &loc_s,
        ),
        IrOp::Loop {
            test_before,
            until_label,
            body_ops,
            step_ops,
            loc,
        } => emit_mlir_loop_op(
            tb,
            *test_before,
            until_label,
            body_ops,
            step_ops,
            loc,
            pad,
            indent,
            &loc_s,
        ),
        IrOp::Perform {
            start_name,
            end_name,
            promoted_fn,
            is_tail_call,
            loc,
            ..
        } => emit_mlir_perform_op(
            tb,
            start_name,
            end_name,
            promoted_fn.as_deref(),
            *is_tail_call,
            loc,
            pad,
            &loc_s,
        ),
        IrOp::StringManip(sm) => emit_mlir_string_op(tb, sm, pad, indent, &loc_s),
        IrOp::Display {
            operands,
            folded_text,
            device_code,
            newline,
            loc,
        } => emit_mlir_display_op(
            tb,
            operands,
            folded_text.as_deref(),
            *device_code,
            *newline,
            loc,
            pad,
            &loc_s,
        ),
        IrOp::JsonGenerate(jg) => emit_mlir_json_gen_op(tb, jg, pad, indent, &loc_s),
        IrOp::Return {
            mode,
            code_label,
            loc,
        } => emit_mlir_return_op(tb, *mode, code_label.as_deref(), loc, pad, &loc_s),
        IrOp::RuntimeDispatch {
            mlir_op,
            detail,
            loc,
            ..
        } => {
            tb.push_tracked(
                loc,
                &format!(
                    "{pad}{mlir_op} {{detail = \"{}\"}} {loc_s}",
                    escape_mlir_str(detail)
                ),
            );
        }
    }
}

/// Emits an [`IrStringManipOp`] (`STRING`, `UNSTRING`, `INSPECT`) operation as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `sm` - String manipulation payload.
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
fn emit_mlir_string_op(
    tb: &mut TrackedTextBuilder,
    sm: &IrStringManipOp,
    pad: &str,
    indent: usize,
    loc_s: &str,
) {
    let (mlir_op, _) = sm.verb.ir_names();
    tb.push_tracked(
        &sm.loc,
        &format!(
            "{pad}{mlir_op} {{target = \"{}\", {}}} {loc_s}",
            escape_mlir_str(&sm.target_label),
            sm.detail
        ),
    );
    emit_mlir_optional_scf_if(
        tb,
        "%overflow",
        &sm.on_overflow,
        &sm.not_on_overflow,
        &sm.loc,
        pad,
        indent,
        loc_s,
    );
}

/// Emits an [`IrJsonGenerateOp`] operation as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `jg` - `JSON GENERATE` payload.
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
fn emit_mlir_json_gen_op(
    tb: &mut TrackedTextBuilder,
    jg: &IrJsonGenerateOp,
    pad: &str,
    indent: usize,
    loc_s: &str,
) {
    tb.push_tracked(
        &jg.loc,
        &format!(
            "{pad}cobol.json_generate {{dst = \"{}\", src = \"{}\"}} {loc_s}",
            escape_mlir_str(&jg.dst_label),
            escape_mlir_str(&jg.src_label)
        ),
    );
    emit_mlir_optional_scf_if(
        tb,
        "%json_exc",
        &jg.on_exception,
        &jg.not_on_exception,
        &jg.loc,
        pad,
        indent,
        loc_s,
    );
}

/// Emits an `IrOp::Return` (`STOP RUN` / `GOBACK`) operation as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `mode` - Return mode.
/// * `code_label` - Optional return-code expression text.
/// * `loc` - Source location.
/// * `pad` - Leading spaces string.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
fn emit_mlir_return_op(
    tb: &mut TrackedTextBuilder,
    mode: HirReturnMode,
    code_label: Option<&str>,
    loc: &IrSourceLoc,
    pad: &str,
    loc_s: &str,
) {
    let op_name = match mode {
        HirReturnMode::StopRun => "cobol.stop_run",
        HirReturnMode::Goback | HirReturnMode::ExitProgram => "cobol.goback",
    };
    let code_attr = code_label.map_or_else(String::new, |c| {
        format!(" {{code = \"{}\"}}", escape_mlir_str(c))
    });
    tb.push_tracked(loc, &format!("{pad}{op_name}{code_attr} {loc_s}"));
}

/// Emits an [`IrMoveOp`] operation (`cobol.move` or folded `cobol.const_store`) as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `mv` - `MOVE` payload.
/// * `pad` - Leading spaces string.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
fn emit_mlir_move_op(tb: &mut TrackedTextBuilder, mv: &IrMoveOp, pad: &str, loc_s: &str) {
    let line = mv.folded_bytes.as_deref().map_or_else(
        || {
            format!(
                "{pad}cobol.move {{src = \"{}\", dst = \"{}\", offset = {} : i64, len = {} : i64}} {loc_s}",
                escape_mlir_str(&mv.src_label),
                escape_mlir_str(&mv.dst_label),
                mv.dst_offset,
                mv.dst_len
            )
        },
        |bytes| {
            format!(
                "{pad}cobol.const_store {{dst = \"{}\", offset = {} : i64, len = {} : i64, hex = \"{}\"}} {loc_s}",
                escape_mlir_str(&mv.dst_label),
                mv.dst_offset,
                mv.dst_len,
                format_hex_preview(bytes, 32)
            )
        },
    );
    tb.push_tracked(&mv.loc, &line);
}

/// Emits an `IrOp::Perform` operation (`cobol.perform_range` or promoted `func.call`) as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `start_name` - Start paragraph name.
/// * `end_name` - End paragraph name.
/// * `promoted_fn` - Optional promoted function symbol.
/// * `is_tail_call` - Whether promoted call sits in tail position.
/// * `loc` - Source location.
/// * `pad` - Leading spaces string.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal MLIR PERFORM emitter forwarding unpacked Perform attributes."
)]
fn emit_mlir_perform_op(
    tb: &mut TrackedTextBuilder,
    start_name: &str,
    end_name: &str,
    promoted_fn: Option<&str>,
    is_tail_call: bool,
    loc: &IrSourceLoc,
    pad: &str,
    loc_s: &str,
) {
    let line = promoted_fn.map_or_else(
        || {
            format!(
                "{pad}cobol.perform_range {{start = \"{}\", thru = \"{}\"}} {loc_s}",
                escape_mlir_str(start_name),
                escape_mlir_str(end_name)
            )
        },
        |fn_sym| {
            let tail_attr = if is_tail_call {
                " {cobol.tail_call = true}"
            } else {
                ""
            };
            format!("{pad}func.call @{fn_sym}(){tail_attr} : () -> () {loc_s}")
        },
    );
    tb.push_tracked(loc, &line);
}

/// Emits a `DISPLAY` [`IrOp::Display`] operation as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `operands` - Lowered operand triples.
/// * `folded_text` - Optional constant-folded string.
/// * `device_code` - Output device selector (`0..=3`).
/// * `newline` - Whether advancing appends `\n`.
/// * `loc` - Source location.
/// * `pad` - Leading spaces string.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal MLIR display emitter forwarding unpacked Display attributes."
)]
fn emit_mlir_display_op(
    tb: &mut TrackedTextBuilder,
    operands: &[(Option<DataItemId>, String, Option<String>)],
    folded_text: Option<&str>,
    device_code: i32,
    newline: bool,
    loc: &IrSourceLoc,
    pad: &str,
    loc_s: &str,
) {
    let line = folded_text.map_or_else(
        || {
            let joined: Vec<&str> = operands.iter().map(|(_, s, _)| s.as_str()).collect();
            format!(
                "{pad}cobol.display {{operands = \"{}\", device = {device_code} : i32, newline = {newline}}} {loc_s}",
                escape_mlir_str(&joined.join(", "))
            )
        },
        |txt| {
            format!(
                "{pad}cobol.display {{const_text = \"{}\", device = {device_code} : i32}} {loc_s}",
                escape_mlir_str(txt)
            )
        },
    );
    tb.push_tracked(loc, &line);
}

/// Emits an [`IrArithOp`] node (including `FastDecimal` and `split64` ops) as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `arith` - Arithmetic payload.
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
fn emit_mlir_arith_op(
    tb: &mut TrackedTextBuilder,
    arith: &IrArithOp,
    pad: &str,
    indent: usize,
    loc_s: &str,
) {
    let dst_summary = format_target_list(&arith.targets);
    let rnd = arith
        .targets
        .first()
        .map_or("truncate", |t| rounding_label(t.rounding));
    match arith.fast_width {
        FastArithWidth::I64 | FastArithWidth::I128 => {
            let ty_s = if arith.fast_width == FastArithWidth::I64 {
                "i64"
            } else {
                "i128"
            };
            let arith_op = mlir_fast_arith_mnemonic(arith.op_kind);
            tb.push_tracked(
                &arith.loc,
                &format!(
                    "{pad}%fast_val = {arith_op} %lhs, %rhs {{cobol.expr = \"{}\", cobol.dst = \"{}\", cobol.rounded = \"{rnd}\"}} : {ty_s} {loc_s}",
                    escape_mlir_str(&arith.expr_label),
                    escape_mlir_str(&dst_summary)
                ),
            );
        }
        FastArithWidth::RuntimeDecimal => {
            tb.push_tracked(
                &arith.loc,
                &format!(
                    "{pad}cobol.arith {{op = \"{}\", expr = \"{}\", dst = \"{}\", rounded = \"{rnd}\"}} {loc_s}",
                    arith.op_kind,
                    escape_mlir_str(&arith.expr_label),
                    escape_mlir_str(&dst_summary)
                ),
            );
        }
    }
    if let Some(sp) = &arith.split64 {
        tb.push_tracked(
            &arith.loc,
            &format!(
                "{pad}%scaled_q = cobol.fast_div_pow10_split64 %fast_val {{pow10 = {} : i8, magic_mul = {:#x} : ui64, shift = {} : i8}} {loc_s}",
                sp.pow10_exp, sp.magic_mul, sp.post_shift
            ),
        );
    }
    emit_mlir_optional_scf_if(
        tb,
        "%size_error",
        &arith.on_size_error,
        &arith.not_on_size_error,
        &arith.loc,
        pad,
        indent,
        loc_s,
    );
}

/// Emits `IrOp::If` as structured `scf.if` MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `cond_label` - Formatted predicate label.
/// * `fast_cmp` - Whether promoted to `arith.cmpi`.
/// * `then_ops` - `THEN` operations.
/// * `else_ops` - `ELSE` operations.
/// * `loc` - Source location.
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal MLIR scf.if emitter forwarding unpacked If attributes."
)]
fn emit_mlir_if_op(
    tb: &mut TrackedTextBuilder,
    cond_label: &str,
    fast_cmp: bool,
    then_ops: &[IrOp],
    else_ops: &[IrOp],
    loc: &IrSourceLoc,
    pad: &str,
    indent: usize,
    loc_s: &str,
) {
    let cmp_op = if fast_cmp { "arith.cmpi" } else { "cobol.cmp" };
    tb.push_tracked(
        loc,
        &format!(
            "{pad}%cond = {cmp_op} {{predicate = \"{}\"}} : i1 {loc_s}",
            escape_mlir_str(cond_label)
        ),
    );
    tb.push_tracked(loc, &format!("{pad}scf.if %cond {{"));
    emit_mlir_ops(tb, then_ops, indent + 2);
    if !else_ops.is_empty() {
        tb.push_tracked(loc, &format!("{pad}}} else {{"));
        emit_mlir_ops(tb, else_ops, indent + 2);
    }
    tb.push_tracked(loc, &format!("{pad}}} {loc_s}"));
}

/// Emits `IrOp::Loop` as structured `scf.while` MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `test_before` - `true` for `WITH TEST BEFORE`.
/// * `until_label` - Formatted termination condition.
/// * `body_ops` - Loop body operations.
/// * `step_ops` - Cycle step operations.
/// * `loc` - Source location.
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal MLIR scf.while emitter forwarding unpacked Loop attributes."
)]
fn emit_mlir_loop_op(
    tb: &mut TrackedTextBuilder,
    test_before: bool,
    until_label: &str,
    body_ops: &[IrOp],
    step_ops: &[IrOp],
    loc: &IrSourceLoc,
    pad: &str,
    indent: usize,
    loc_s: &str,
) {
    let mode_s = if test_before { "before" } else { "after" };
    tb.push_tracked(
        loc,
        &format!(
            "{pad}scf.while : () -> () attributes {{cobol.test = \"{mode_s}\", cobol.until = \"{}\"}} {{",
            escape_mlir_str(until_label)
        ),
    );
    tb.push_tracked(loc, &format!("{pad}  scf.condition(%keep_going)"));
    tb.push_tracked(loc, &format!("{pad}}} do {{"));
    emit_mlir_ops(tb, body_ops, indent + 2);
    emit_mlir_ops(tb, step_ops, indent + 2);
    tb.push_tracked(loc, &format!("{pad}  scf.yield"));
    tb.push_tracked(loc, &format!("{pad}}} {loc_s}"));
}

/// Emits an optional `scf.if <cond_ssa> { ... } else { ... }` handler block when `then_ops` or `else_ops` is non-empty.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `cond_ssa` - Condition SSA token (`"%size_error"`, `"%overflow"`, `"%json_exc"`).
/// * `then_ops` - Handler operations for `true`.
/// * `else_ops` - Handler operations for `false`.
/// * `loc` - Enclosing [`IrSourceLoc`].
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal MLIR scf.if block emitter forwarding indentation and provenance state."
)]
fn emit_mlir_optional_scf_if(
    tb: &mut TrackedTextBuilder,
    cond_ssa: &str,
    then_ops: &[IrOp],
    else_ops: &[IrOp],
    loc: &IrSourceLoc,
    pad: &str,
    indent: usize,
    loc_s: &str,
) {
    if !then_ops.is_empty() || !else_ops.is_empty() {
        tb.push_tracked(loc, &format!("{pad}scf.if {cond_ssa} {{"));
        emit_mlir_ops(tb, then_ops, indent + 2);
        if !else_ops.is_empty() {
            tb.push_tracked(loc, &format!("{pad}}} else {{"));
            emit_mlir_ops(tb, else_ops, indent + 2);
        }
        tb.push_tracked(loc, &format!("{pad}}} {loc_s}"));
    }
}

// ============================================================================
// Stage 2.2: Opaque-Pointer LLVM IR (`.ll`) Emitter & Line Provenance
// ============================================================================

/// Translates `ir_prog` and `slabs` into target-configured opaque-pointer LLVM IR (`.ll`).
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `asm_target` - Target architecture configuring `target triple` and `target datalayout`.
/// * `opt_level` - Active [`OptimizationLevel`].
fn emit_llvm_ir_showcase(
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    asm_target: ShowcaseAsmTarget,
    opt_level: OptimizationLevel,
) -> (String, BTreeMap<LineNumber, IrLineRange>) {
    let mut tb = TrackedTextBuilder::new();
    emit_llvm_header_and_globals(&mut tb, ir_prog, slabs, asm_target, opt_level);

    let ws_sym = format!("@ws_{}", slabs.symbol_stem);
    let mut ssa_id = 0_u32;
    let mut dbg_nodes: Vec<(u32, LineNumber, ColumnNumber)> = Vec::new();

    for blk in &ir_prog.procedures {
        if let Some(fn_sym) = &blk.promoted_fn {
            tb.push_tracked(
                &blk.loc,
                &format!("define internal void @{fn_sym}(ptr nonnull %ws) {{"),
            );
            tb.push_untracked("entry:");
            emit_llvm_ops(&mut tb, &blk.ops, "%ws", &mut ssa_id, &mut dbg_nodes);
            tb.push_tracked(&blk.loc, "  ret void");
            tb.push_untracked("}");
            tb.push_untracked("");
        }
    }

    tb.push_tracked(
        &ir_prog.loc,
        &format!("define i32 @{}() {{", ir_prog.symbol_stem),
    );
    tb.push_untracked("entry:");
    emit_llvm_ops(
        &mut tb,
        &ir_prog.entry_ops,
        &ws_sym,
        &mut ssa_id,
        &mut dbg_nodes,
    );
    for blk in &ir_prog.procedures {
        if blk.promoted_fn.is_none() {
            tb.push_tracked(&blk.loc, &format!("; paragraph {}", blk.cobol_name));
            emit_llvm_ops(&mut tb, &blk.ops, &ws_sym, &mut ssa_id, &mut dbg_nodes);
        }
    }
    tb.push_untracked("  ret i32 0");
    tb.push_untracked("}");

    emit_llvm_debug_metadata(&mut tb, ir_prog, &dbg_nodes);
    tb.finish()
}

/// Emits the LLVM IR module header, `@ws_*`/`@ls_*`/`@lk_*` globals (with `.bss` splits), and `@__coblang_rt_*` declarations.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `asm_target` - Target architecture.
/// * `opt_level` - Active [`OptimizationLevel`].
fn emit_llvm_header_and_globals(
    tb: &mut TrackedTextBuilder,
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    asm_target: ShowcaseAsmTarget,
    opt_level: OptimizationLevel,
) {
    let (triple, datalayout) = asm_target.llvm_triple_and_datalayout();
    tb.push_untracked(&format!(
        "; ModuleID = '{}' ({})",
        ir_prog.program_name,
        opt_level.as_flag()
    ));
    tb.push_untracked(&format!(
        "source_filename = \"{}\"",
        escape_mlir_str(&ir_prog.loc.file)
    ));
    tb.push_untracked(&format!("target datalayout = \"{datalayout}\""));
    tb.push_untracked(&format!("target triple = \"{triple}\""));
    tb.push_untracked("");

    for slab in [
        SlabSectionKind::WorkingStorage,
        SlabSectionKind::LocalStorage,
        SlabSectionKind::Linkage,
    ] {
        let bytes = slabs.initial_bytes(slab);
        if !bytes.is_empty() {
            let (data_prefix, bss_tail) = split_data_and_bss_tail(bytes);
            if !data_prefix.is_empty() {
                tb.push_tracked(
                    &slabs.program_loc,
                    &format!(
                        "@{}_{} = internal global [{} x i8] c\"{}\", align 8",
                        slab.symbol_prefix(),
                        slabs.symbol_stem,
                        data_prefix.len(),
                        format_llvm_byte_string(data_prefix)
                    ),
                );
            }
            if bss_tail > 0 {
                tb.push_tracked(
                    &slabs.program_loc,
                    &format!(
                        "@{}_{}_bss = internal global [{} x i8] zeroinitializer, align 8",
                        slab.symbol_prefix(),
                        slabs.symbol_stem,
                        bss_tail
                    ),
                );
            }
        }
    }

    tb.push_untracked("");
    for decl in [
        "declare void @__coblang_rt_move(ptr, i64, ptr, i64)",
        "declare void @__coblang_rt_arith(ptr, i64, i32)",
        "declare void @__coblang_rt_display(ptr, i64, i32, i32)",
        "declare void @__coblang_rt_string(ptr, i64)",
        "declare void @__coblang_rt_unstring(ptr, i64)",
        "declare void @__coblang_rt_inspect(ptr, i64)",
        "declare void @__coblang_rt_json_generate(ptr, i64, ptr, i64)",
        "declare void @__coblang_rt_stop_run(i32)",
    ] {
        tb.push_untracked(decl);
    }
    tb.push_untracked("");
}

/// Emits `!DIFile`, `!DISubprogram`, and `!DILocation` metadata nodes at the end of an LLVM IR module.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ir_prog` - Lowered [`ShowcaseIrProgram`].
/// * `dbg_nodes` - Collected `(node_id, line, column)` entries.
fn emit_llvm_debug_metadata(
    tb: &mut TrackedTextBuilder,
    ir_prog: &ShowcaseIrProgram,
    dbg_nodes: &[(u32, LineNumber, ColumnNumber)],
) {
    if !dbg_nodes.is_empty() {
        tb.push_untracked("");
        tb.push_untracked(&format!(
            "!0 = !DIFile(filename: \"{}\", directory: \".\")",
            escape_mlir_str(&ir_prog.loc.file)
        ));
        tb.push_untracked(&format!(
            "!1 = distinct !DISubprogram(name: \"{}\", file: !0, line: {})",
            escape_mlir_str(&ir_prog.program_name),
            ir_prog.loc.line.get()
        ));
        for &(id, ln, col) in dbg_nodes {
            tb.push_untracked(&format!(
                "!{id} = !DILocation(line: {}, column: {}, scope: !1)",
                ln.get(),
                col.get()
            ));
        }
    }
}

/// Allocates a `!dbg !<id>` metadata index for `loc`.
///
/// # Arguments
///
/// * `loc` - Operation [`IrSourceLoc`].
/// * `dbg_nodes` - Metadata table `(node_id, line, col)`.
fn alloc_dbg_tag(loc: &IrSourceLoc, dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>) -> u32 {
    let id = u32::try_from(dbg_nodes.len())
        .unwrap_or(0)
        .saturating_add(2);
    dbg_nodes.push((id, loc.line, loc.column));
    id
}

/// Emits LLVM IR instructions for `ops` using opaque `ptr`, `i64`, and `i128` types.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ops` - Slice of lowered operations.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression (`"@ws_..."` or `"%ws"`).
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
fn emit_llvm_ops(
    tb: &mut TrackedTextBuilder,
    ops: &[IrOp],
    ws_base: &str,
    ssa: &mut u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    for op in ops {
        emit_single_llvm_op(tb, op, ws_base, ssa, dbg_nodes);
    }
}

/// Emits one [`IrOp`] into LLVM IR instructions.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `op` - Lowered [`IrOp`].
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
fn emit_single_llvm_op(
    tb: &mut TrackedTextBuilder,
    op: &IrOp,
    ws_base: &str,
    ssa: &mut u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    let loc = op_loc(op);
    let dbg_id = alloc_dbg_tag(loc, dbg_nodes);
    match op {
        IrOp::Move(mv) => emit_llvm_move_op(tb, mv, ws_base, ssa, dbg_id),
        IrOp::Arith(arith) => emit_llvm_arith_op(tb, arith, ws_base, ssa, dbg_id, dbg_nodes),
        IrOp::If {
            cond_label,
            then_ops,
            else_ops,
            ..
        } => emit_llvm_if_op(
            tb, loc, cond_label, then_ops, else_ops, ws_base, ssa, dbg_id, dbg_nodes,
        ),
        IrOp::Loop {
            until_label,
            body_ops,
            step_ops,
            ..
        } => emit_llvm_loop_op(
            tb,
            loc,
            until_label,
            body_ops,
            step_ops,
            ws_base,
            ssa,
            dbg_id,
            dbg_nodes,
        ),
        IrOp::Perform {
            start_name,
            end_name,
            promoted_fn,
            is_tail_call,
            ..
        } => {
            let line = promoted_fn.as_deref().map_or_else(
                || format!("  ; perform_range {start_name} thru {end_name} (!dbg !{dbg_id})"),
                |fn_sym| {
                    let prefix = if *is_tail_call { "tail call" } else { "call" };
                    format!("  {prefix} void @{fn_sym}(ptr {ws_base}), !dbg !{dbg_id}")
                },
            );
            tb.push_tracked(loc, &line);
        }
        IrOp::StringManip(sm) => {
            let (_, rt_fn) = sm.verb.ir_names();
            tb.push_tracked(
                loc,
                &format!("  call void @{rt_fn}(ptr {ws_base}, i64 0), !dbg !{dbg_id}"),
            );
            emit_llvm_ops(tb, &sm.on_overflow, ws_base, ssa, dbg_nodes);
            emit_llvm_ops(tb, &sm.not_on_overflow, ws_base, ssa, dbg_nodes);
        }
        IrOp::Display {
            device_code,
            newline,
            folded_text,
            ..
        } => {
            let adv = i32::from(*newline);
            let len = folded_text.as_ref().map_or(0, String::len);
            tb.push_tracked(
                loc,
                &format!(
                    "  call void @__coblang_rt_display(ptr {ws_base}, i64 {len}, i32 {device_code}, i32 {adv}), !dbg !{dbg_id}"
                ),
            );
        }
        IrOp::JsonGenerate(jg) => emit_llvm_json_gen_op(tb, jg, ws_base, ssa, dbg_id, dbg_nodes),
        IrOp::Return { mode, .. } => {
            let line = match mode {
                HirReturnMode::StopRun => {
                    format!("  call void @__coblang_rt_stop_run(i32 0), !dbg !{dbg_id}")
                }
                HirReturnMode::Goback | HirReturnMode::ExitProgram => {
                    format!("  ret i32 0, !dbg !{dbg_id}")
                }
            };
            tb.push_tracked(loc, &line);
        }
        IrOp::RuntimeDispatch {
            rt_symbol, detail, ..
        } => {
            tb.push_tracked(
                loc,
                &format!("  ; call @{rt_symbol} ({detail}) !dbg !{dbg_id}"),
            );
        }
    }
}

/// Emits an LLVM IR `MOVE` (`store i64` immediate or `@__coblang_rt_move` call).
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `mv` - `MOVE` payload.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_id` - `!dbg` metadata ID.
fn emit_llvm_move_op(
    tb: &mut TrackedTextBuilder,
    mv: &IrMoveOp,
    ws_base: &str,
    ssa: &mut u32,
    dbg_id: u32,
) {
    *ssa += 1;
    let ptr_reg = *ssa;
    tb.push_tracked(
        &mv.loc,
        &format!(
            "  %p{ptr_reg} = getelementptr inbounds i8, ptr {ws_base}, i64 {}, !dbg !{dbg_id}",
            mv.dst_offset
        ),
    );
    let store_line = mv.folded_bytes.as_deref().map_or_else(
        || {
            format!(
                "  call void @__coblang_rt_move(ptr {ws_base}, i64 0, ptr %p{ptr_reg}, i64 {}), !dbg !{dbg_id}",
                mv.dst_len
            )
        },
        |bytes| {
            let imm = pack_first_u64_le(bytes);
            format!(
                "  store i64 {imm}, ptr %p{ptr_reg}, align 1, !dbg !{dbg_id} ; folded {}B",
                mv.dst_len
            )
        },
    );
    tb.push_tracked(&mv.loc, &store_line);
}

/// Emits `IrOp::If` into LLVM IR basic blocks.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Source location.
/// * `cond_label` - Formatted predicate label.
/// * `then_ops` - `THEN` operations.
/// * `else_ops` - `ELSE` operations.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_id` - Metadata node ID for `!dbg`.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal LLVM IR basic-block conditional emitter forwarding SSA and debug state."
)]
fn emit_llvm_if_op(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    cond_label: &str,
    then_ops: &[IrOp],
    else_ops: &[IrOp],
    ws_base: &str,
    ssa: &mut u32,
    dbg_id: u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    *ssa += 1;
    let lbl = *ssa;
    tb.push_tracked(
        loc,
        &format!("  %cmp{lbl} = icmp ne i64 1, 0, !dbg !{dbg_id} ; {cond_label}"),
    );
    tb.push_tracked(
        loc,
        &format!("  br i1 %cmp{lbl}, label %then{lbl}, label %else{lbl}, !dbg !{dbg_id}"),
    );
    tb.push_tracked(loc, &format!("then{lbl}:"));
    emit_llvm_ops(tb, then_ops, ws_base, ssa, dbg_nodes);
    tb.push_tracked(loc, &format!("  br label %endif{lbl}"));
    tb.push_tracked(loc, &format!("else{lbl}:"));
    emit_llvm_ops(tb, else_ops, ws_base, ssa, dbg_nodes);
    tb.push_tracked(loc, &format!("  br label %endif{lbl}"));
    tb.push_tracked(loc, &format!("endif{lbl}:"));
}

/// Emits `IrOp::Loop` into LLVM IR basic blocks.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Source location.
/// * `until_label` - Formatted termination condition.
/// * `body_ops` - Loop body operations.
/// * `step_ops` - Cycle step operations.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_id` - Metadata node ID for `!dbg`.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal LLVM IR loop emitter forwarding SSA and debug state."
)]
fn emit_llvm_loop_op(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    until_label: &str,
    body_ops: &[IrOp],
    step_ops: &[IrOp],
    ws_base: &str,
    ssa: &mut u32,
    dbg_id: u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    *ssa += 1;
    let lbl = *ssa;
    tb.push_tracked(loc, &format!("  br label %loop_hdr{lbl}, !dbg !{dbg_id}"));
    tb.push_tracked(loc, &format!("loop_hdr{lbl}: ; until {until_label}"));
    emit_llvm_ops(tb, body_ops, ws_base, ssa, dbg_nodes);
    emit_llvm_ops(tb, step_ops, ws_base, ssa, dbg_nodes);
    tb.push_tracked(loc, &format!("  br label %loop_exit{lbl}, !dbg !{dbg_id}"));
    tb.push_tracked(loc, &format!("loop_exit{lbl}:"));
}

/// Emits [`IrJsonGenerateOp`] into LLVM IR instructions.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `jg` - `JSON GENERATE` payload.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_id` - Metadata node ID for `!dbg`.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
fn emit_llvm_json_gen_op(
    tb: &mut TrackedTextBuilder,
    jg: &IrJsonGenerateOp,
    ws_base: &str,
    ssa: &mut u32,
    dbg_id: u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    *ssa += 1;
    let r = *ssa;
    tb.push_tracked(
        &jg.loc,
        &format!(
            "  %jdst{r} = getelementptr inbounds i8, ptr {ws_base}, i64 {}, !dbg !{dbg_id}",
            jg.dst_offset
        ),
    );
    tb.push_tracked(
        &jg.loc,
        &format!(
            "  %jsrc{r} = getelementptr inbounds i8, ptr {ws_base}, i64 {}, !dbg !{dbg_id}",
            jg.src_offset
        ),
    );
    tb.push_tracked(
        &jg.loc,
        &format!(
            "  call void @__coblang_rt_json_generate(ptr %jdst{r}, i64 0, ptr %jsrc{r}, i64 0), !dbg !{dbg_id}"
        ),
    );
    emit_llvm_ops(tb, &jg.on_exception, ws_base, ssa, dbg_nodes);
    emit_llvm_ops(tb, &jg.not_on_exception, ws_base, ssa, dbg_nodes);
}

/// Emits LLVM IR SSA or runtime instructions for [`IrArithOp`].
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `arith` - Arithmetic payload.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_id` - Metadata node ID for `!dbg`.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
fn emit_llvm_arith_op(
    tb: &mut TrackedTextBuilder,
    arith: &IrArithOp,
    ws_base: &str,
    ssa: &mut u32,
    dbg_id: u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    let dst_off = arith.targets.first().map_or(0, |t| t.offset);
    *ssa += 1;
    let r = *ssa;
    tb.push_tracked(
        &arith.loc,
        &format!(
            "  %p{r} = getelementptr inbounds i8, ptr {ws_base}, i64 {dst_off}, !dbg !{dbg_id}"
        ),
    );
    match arith.fast_width {
        FastArithWidth::I64 | FastArithWidth::I128 => {
            let ty_s = if arith.fast_width == FastArithWidth::I64 {
                "i64"
            } else {
                "i128"
            };
            let ll_op = llvm_fast_arith_mnemonic(arith.op_kind);
            tb.push_tracked(
                &arith.loc,
                &format!("  %v{r} = load {ty_s}, ptr %p{r}, align 1, !dbg !{dbg_id}"),
            );
            tb.push_tracked(
                &arith.loc,
                &format!("  %res{r} = {ll_op} {ty_s} %v{r}, 1, !dbg !{dbg_id}"),
            );
            if let Some(sp) = &arith.split64 {
                tb.push_tracked(
                    &arith.loc,
                    &format!(
                        "  %mul{r} = mul i128 sext ({ty_s} %res{r} to i128), {}, !dbg !{dbg_id} ; 10^{}",
                        sp.magic_mul, sp.pow10_exp
                    ),
                );
                tb.push_tracked(
                    &arith.loc,
                    &format!(
                        "  %q{r} = lshr i128 %mul{r}, {}, !dbg !{dbg_id}",
                        64_u16 + u16::from(sp.post_shift)
                    ),
                );
            }
            tb.push_tracked(
                &arith.loc,
                &format!("  store {ty_s} %res{r}, ptr %p{r}, align 1, !dbg !{dbg_id}"),
            );
        }
        FastArithWidth::RuntimeDecimal => {
            tb.push_tracked(
                &arith.loc,
                &format!(
                    "  call void @__coblang_rt_arith(ptr %p{r}, i64 {dst_off}, i32 0), !dbg !{dbg_id}"
                ),
            );
        }
    }
    emit_llvm_ops(tb, &arith.on_size_error, ws_base, ssa, dbg_nodes);
    emit_llvm_ops(tb, &arith.not_on_size_error, ws_base, ssa, dbg_nodes);
}

// ============================================================================
// Stage 2.3a: WebAssembly `.wat` S-Expression Printer & Validated `.wasm` Encoder
// ============================================================================

/// Linear-memory base offset for initialized `WORKING-STORAGE` data segments.
const WASM_WS_BASE_OFFSET: u32 = 256;

/// Formats `ir_prog` and `slabs` as a WebAssembly Text Format (`.wat`) module with `simd128`
/// BCD/zoned helpers, `return_call` promoted `PERFORM` functions, and WASI `fd_write` `DISPLAY`.
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `stdout_payload` - Deterministic `DISPLAY` bytes emitted via `wasi_snapshot_preview1::fd_write`.
/// * `exit_code` - Program `RETURN-CODE`.
fn emit_wat_showcase(
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    stdout_payload: &[u8],
    exit_code: i32,
) -> (String, BTreeMap<LineNumber, IrLineRange>) {
    let mut tb = TrackedTextBuilder::new();
    tb.push_untracked(&format!("(module ${}", ir_prog.symbol_stem));
    tb.push_untracked(
        "  (import \"wasi_snapshot_preview1\" \"fd_write\" (func $fd_write (param i32 i32 i32 i32) (result i32)))",
    );
    tb.push_untracked("  (memory (export \"memory\") 1 4)");

    let (ws_data, bss_tail) = split_data_and_bss_tail(&slabs.working_init);
    if !ws_data.is_empty() {
        tb.push_tracked(
            &slabs.program_loc,
            &format!(
                "  (data (i32.const {WASM_WS_BASE_OFFSET}) \"{}\") ;; WORKING-STORAGE (.bss tail = {bss_tail}B)",
                format_wat_byte_string(ws_data)
            ),
        );
    }
    let stdout_offset =
        WASM_WS_BASE_OFFSET.saturating_add(u32::try_from(ws_data.len()).unwrap_or(0));
    if !stdout_payload.is_empty() {
        tb.push_untracked(&format!(
            "  (data (i32.const {stdout_offset}) \"{}\")",
            format_wat_byte_string(stdout_payload)
        ));
    }

    tb.push_untracked("  (func $__cobol_simd128_zoned_to_bcd (param $ptr i32) (result v128)");
    tb.push_untracked("    (v128.and (v128.load (local.get $ptr)) (v128.const i8x16 15 15 15 15 15 15 15 15 15 15 15 15 15 15 15 15)))");

    for blk in &ir_prog.procedures {
        if let Some(fn_sym) = &blk.promoted_fn {
            tb.push_tracked(&blk.loc, &format!("  (func ${fn_sym}"));
            emit_wat_ops(&mut tb, &blk.ops, stdout_offset, stdout_payload.len());
            tb.push_tracked(&blk.loc, "  )");
        }
    }

    tb.push_tracked(
        &ir_prog.loc,
        &format!(
            "  (func ${} (export \"{}\") (result i32)",
            ir_prog.symbol_stem,
            escape_mlir_str(&ir_prog.program_name)
        ),
    );
    emit_wat_ops(
        &mut tb,
        &ir_prog.entry_ops,
        stdout_offset,
        stdout_payload.len(),
    );
    for blk in &ir_prog.procedures {
        if blk.promoted_fn.is_none() {
            tb.push_tracked(&blk.loc, &format!("    ;; paragraph {}", blk.cobol_name));
            emit_wat_ops(&mut tb, &blk.ops, stdout_offset, stdout_payload.len());
        }
    }
    tb.push_untracked(&format!("    (i32.const {exit_code})"));
    tb.push_untracked("  )");
    tb.push_untracked(&format!(
        "  (func $_start (export \"_start\") (drop (call ${})))",
        ir_prog.symbol_stem
    ));
    tb.push_untracked(")");
    tb.finish()
}

/// Emits indented `.wat` instructions for `ops` into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ops` - Slice of lowered operations.
/// * `stdout_off` - Linear-memory offset of pre-baked stdout data segment.
/// * `stdout_len` - Byte length of `stdout_off`.
fn emit_wat_ops(tb: &mut TrackedTextBuilder, ops: &[IrOp], stdout_off: u32, stdout_len: usize) {
    for op in ops {
        emit_single_wat_op(tb, op, stdout_off, stdout_len);
    }
}

/// Emits one [`IrOp`] as indented `.wat` S-expressions into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `op` - Lowered [`IrOp`].
/// * `stdout_off` - Linear-memory offset of pre-baked stdout data segment.
/// * `stdout_len` - Byte length of `stdout_off`.
fn emit_single_wat_op(tb: &mut TrackedTextBuilder, op: &IrOp, stdout_off: u32, stdout_len: usize) {
    let loc = op_loc(op);
    match op {
        IrOp::Move(mv) => {
            let addr =
                WASM_WS_BASE_OFFSET.saturating_add(u32::try_from(mv.dst_offset).unwrap_or(0));
            let imm = mv.folded_bytes.as_deref().map_or(0, pack_first_u64_le);
            tb.push_tracked(
                loc,
                &format!(
                    "    (i64.store align=1 (i32.const {addr}) (i64.const {imm})) ;; MOVE -> {}",
                    mv.dst_label
                ),
            );
        }
        IrOp::Arith(arith) => emit_wat_arith_op(tb, arith, stdout_off, stdout_len),
        IrOp::If {
            cond_label,
            then_ops,
            else_ops,
            ..
        } => emit_wat_if_op(
            tb, loc, cond_label, then_ops, else_ops, stdout_off, stdout_len,
        ),
        IrOp::Loop {
            until_label,
            body_ops,
            step_ops,
            ..
        } => {
            tb.push_tracked(
                loc,
                &format!("    (block $exit (loop $lp ;; until {until_label}"),
            );
            emit_wat_ops(tb, body_ops, stdout_off, stdout_len);
            emit_wat_ops(tb, step_ops, stdout_off, stdout_len);
            tb.push_tracked(loc, "      (br $exit)))");
        }
        IrOp::Perform {
            start_name,
            end_name,
            promoted_fn,
            is_tail_call,
            ..
        } => {
            let line = promoted_fn.as_deref().map_or_else(
                || format!("    (nop) ;; perform {start_name} thru {end_name}"),
                |fn_sym| {
                    let call_kw = if *is_tail_call { "return_call" } else { "call" };
                    format!("    ({call_kw} ${fn_sym})")
                },
            );
            tb.push_tracked(loc, &line);
        }
        IrOp::Display { .. } => {
            tb.push_tracked(
                loc,
                &format!(
                    "    (i32.store (i32.const 0) (i32.const {stdout_off})) (i32.store (i32.const 4) (i32.const {stdout_len}))"
                ),
            );
            tb.push_tracked(
                loc,
                "    (drop (call $fd_write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)))",
            );
        }
        IrOp::StringManip(sm) => {
            let (mlir_op, _) = sm.verb.ir_names();
            tb.push_tracked(loc, &format!("    (nop) ;; {mlir_op}"));
            emit_wat_ops(tb, &sm.on_overflow, stdout_off, stdout_len);
            emit_wat_ops(tb, &sm.not_on_overflow, stdout_off, stdout_len);
        }
        IrOp::JsonGenerate(jg) => {
            tb.push_tracked(
                loc,
                &format!(
                    "    (nop) ;; json_generate {} -> {}",
                    jg.src_label, jg.dst_label
                ),
            );
            emit_wat_ops(tb, &jg.on_exception, stdout_off, stdout_len);
            emit_wat_ops(tb, &jg.not_on_exception, stdout_off, stdout_len);
        }
        IrOp::Return { .. } => tb.push_tracked(loc, "    (nop) ;; return"),
        IrOp::RuntimeDispatch { mlir_op, .. } => {
            tb.push_tracked(loc, &format!("    (nop) ;; {mlir_op}"));
        }
    }
}

/// Emits an `IrOp::If` as a `.wat` `(if ... (then ...) (else ...))` block.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Source location.
/// * `cond_label` - Formatted predicate label.
/// * `then_ops` - `THEN` operations.
/// * `else_ops` - `ELSE` operations.
/// * `stdout_off` - Linear-memory offset of pre-baked stdout data segment.
/// * `stdout_len` - Byte length of `stdout_off`.
fn emit_wat_if_op(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    cond_label: &str,
    then_ops: &[IrOp],
    else_ops: &[IrOp],
    stdout_off: u32,
    stdout_len: usize,
) {
    tb.push_tracked(loc, &format!("    (if (i32.const 1) ;; {cond_label}"));
    tb.push_tracked(loc, "      (then");
    emit_wat_ops(tb, then_ops, stdout_off, stdout_len);
    tb.push_tracked(loc, "      )");
    if !else_ops.is_empty() {
        tb.push_tracked(loc, "      (else");
        emit_wat_ops(tb, else_ops, stdout_off, stdout_len);
        tb.push_tracked(loc, "      )");
    }
    tb.push_tracked(loc, "    )");
}

/// Emits an [`IrArithOp`] as `.wat` S-expressions into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `arith` - Arithmetic payload.
/// * `stdout_off` - Linear-memory offset of pre-baked stdout data segment.
/// * `stdout_len` - Byte length of `stdout_off`.
fn emit_wat_arith_op(
    tb: &mut TrackedTextBuilder,
    arith: &IrArithOp,
    stdout_off: u32,
    stdout_len: usize,
) {
    let dst_off = arith.targets.first().map_or(0, |t| t.offset);
    let addr = WASM_WS_BASE_OFFSET.saturating_add(u32::try_from(dst_off).unwrap_or(0));
    let wat_op = match arith.op_kind {
        "sub" => "i64.sub",
        "mul" => "i64.mul",
        "div" | "div_rem" => "i64.div_s",
        _ => "i64.add",
    };
    tb.push_tracked(
        &arith.loc,
        &format!(
            "    (i64.store align=1 (i32.const {addr}) ({wat_op} (i64.load align=1 (i32.const {addr})) (i64.const 1)))"
        ),
    );
    if let Some(sp) = &arith.split64 {
        tb.push_tracked(
            &arith.loc,
            &format!(
                "    ;; split64 pow10={} magic={:#x} shift={}",
                sp.pow10_exp, sp.magic_mul, sp.post_shift
            ),
        );
    }
    emit_wat_ops(tb, &arith.on_size_error, stdout_off, stdout_len);
    emit_wat_ops(tb, &arith.not_on_size_error, stdout_off, stdout_len);
}

/// Encodes a structurally valid, executable Core WebAssembly v1 (`.wasm`) binary for `ir_prog`.
///
/// Function index space:
/// - `0`: imported `wasi_snapshot_preview1::fd_write (i32, i32, i32, i32) -> (i32)` (type `0`)
/// - `1`: `$__cobol_simd128_zoned_to_bcd (i32) -> (v128)` (type `3`)
/// - `2 .. 2 + P`: promoted `PERFORM` paragraph functions `() -> ()` (type `1`)
/// - `2 + P`: exported `<PROGRAM-ID> () -> (i32)` (type `2`)
/// - `3 + P`: exported `_start () -> ()` (type `1`)
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `stdout_payload` - Deterministic `DISPLAY` bytes written to stdout fd `1` via `fd_write`.
/// * `exit_code` - Program `RETURN-CODE` returned by `<PROGRAM-ID>`.
fn encode_executable_wasm_binary(
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    stdout_payload: &[u8],
    exit_code: i32,
) -> Vec<u8> {
    let mut wasm = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    let promoted_count = u32::try_from(
        ir_prog
            .procedures
            .iter()
            .filter(|b| b.promoted_fn.is_some())
            .count(),
    )
    .unwrap_or(0);

    encode_wasm_declaration_sections(&mut wasm, ir_prog, promoted_count);

    let (ws_data, _) = split_data_and_bss_tail(&slabs.working_init);
    let stdout_offset =
        WASM_WS_BASE_OFFSET.saturating_add(u32::try_from(ws_data.len()).unwrap_or(0));

    encode_wasm_code_section(
        &mut wasm,
        promoted_count,
        stdout_offset,
        stdout_payload,
        exit_code,
    );

    let mut segments: Vec<(u32, &[u8])> = Vec::new();
    if !ws_data.is_empty() {
        segments.push((WASM_WS_BASE_OFFSET, ws_data));
    }
    if !stdout_payload.is_empty() {
        segments.push((stdout_offset, stdout_payload));
    }
    if !segments.is_empty() {
        let mut data_sec = Vec::new();
        push_uleb32(&mut data_sec, u32::try_from(segments.len()).unwrap_or(0));
        for (off, bytes) in segments {
            data_sec.push(0x00);
            data_sec.push(0x41);
            push_sleb32(&mut data_sec, i32::try_from(off).unwrap_or(256));
            data_sec.push(0x0B);
            push_uleb32(&mut data_sec, u32::try_from(bytes.len()).unwrap_or(0));
            data_sec.extend_from_slice(bytes);
        }
        push_wasm_section(&mut wasm, 11, &data_sec);
    }

    let mut name_sec = Vec::new();
    push_wasm_name(&mut name_sec, "name");
    let mut mod_sub = Vec::new();
    push_wasm_name(&mut mod_sub, &ir_prog.symbol_stem);
    name_sec.push(0x00);
    push_uleb32(&mut name_sec, u32::try_from(mod_sub.len()).unwrap_or(0));
    name_sec.extend_from_slice(&mod_sub);
    push_wasm_section(&mut wasm, 0, &name_sec);

    wasm
}

/// Appends the Type (`1`), Import (`2`), Function (`3`), Memory (`5`), and Export (`7`) sections to `wasm`.
///
/// # Arguments
///
/// * `wasm` - Destination `.wasm` module buffer.
/// * `ir_prog` - Lowered [`ShowcaseIrProgram`].
/// * `promoted_count` - Number of promoted `PERFORM` functions.
fn encode_wasm_declaration_sections(
    wasm: &mut Vec<u8>,
    ir_prog: &ShowcaseIrProgram,
    promoted_count: u32,
) {
    let mut type_sec = Vec::new();
    push_uleb32(&mut type_sec, 4);
    type_sec.extend_from_slice(&[0x60, 4, 0x7F, 0x7F, 0x7F, 0x7F, 1, 0x7F]);
    type_sec.extend_from_slice(&[0x60, 0, 0]);
    type_sec.extend_from_slice(&[0x60, 0, 1, 0x7F]);
    type_sec.extend_from_slice(&[0x60, 1, 0x7F, 1, 0x7B]);
    push_wasm_section(wasm, 1, &type_sec);

    let mut import_sec = Vec::new();
    push_uleb32(&mut import_sec, 1);
    push_wasm_name(&mut import_sec, "wasi_snapshot_preview1");
    push_wasm_name(&mut import_sec, "fd_write");
    import_sec.extend_from_slice(&[0x00, 0x00]);
    push_wasm_section(wasm, 2, &import_sec);

    let defined_funcs = 3_u32.saturating_add(promoted_count);
    let main_func_idx = 2_u32.saturating_add(promoted_count);
    let start_func_idx = 3_u32.saturating_add(promoted_count);

    let mut func_sec = Vec::new();
    push_uleb32(&mut func_sec, defined_funcs);
    push_uleb32(&mut func_sec, 3);
    for _ in 0..promoted_count {
        push_uleb32(&mut func_sec, 1);
    }
    push_uleb32(&mut func_sec, 2);
    push_uleb32(&mut func_sec, 1);
    push_wasm_section(wasm, 3, &func_sec);

    push_wasm_section(wasm, 5, &[1, 0x01, 1, 4]);

    let mut export_sec = Vec::new();
    let export_prog_name = if ir_prog.program_name.eq_ignore_ascii_case("_start")
        || ir_prog.program_name.eq_ignore_ascii_case("memory")
    {
        format!("cobol_{}", ir_prog.symbol_stem)
    } else {
        ir_prog.program_name.clone()
    };
    push_uleb32(&mut export_sec, 3);
    push_wasm_name(&mut export_sec, "memory");
    export_sec.extend_from_slice(&[0x02, 0x00]);
    push_wasm_name(&mut export_sec, "_start");
    export_sec.push(0x00);
    push_uleb32(&mut export_sec, start_func_idx);
    push_wasm_name(&mut export_sec, &export_prog_name);
    export_sec.push(0x00);
    push_uleb32(&mut export_sec, main_func_idx);
    push_wasm_section(wasm, 7, &export_sec);
}

/// Appends the WebAssembly `Code` section (`10`) containing `simd128`, promoted paragraphs, `<PROGRAM-ID>`, and `_start`.
///
/// # Arguments
///
/// * `wasm` - Destination `.wasm` module buffer.
/// * `promoted_count` - Number of promoted `PERFORM` functions.
/// * `stdout_offset` - Linear-memory offset of stdout payload.
/// * `stdout_payload` - Pre-baked stdout bytes.
/// * `exit_code` - Program `RETURN-CODE`.
fn encode_wasm_code_section(
    wasm: &mut Vec<u8>,
    promoted_count: u32,
    stdout_offset: u32,
    stdout_payload: &[u8],
    exit_code: i32,
) {
    let defined_funcs = 3_u32.saturating_add(promoted_count);
    let main_func_idx = 2_u32.saturating_add(promoted_count);

    let mut code_sec = Vec::new();
    push_uleb32(&mut code_sec, defined_funcs);

    let mut simd_body = vec![0x00, 0x20, 0x00, 0xFD, 0x00, 0x00, 0x00, 0xFD, 0x0C];
    simd_body.extend_from_slice(&[0x0F; 16]);
    simd_body.extend_from_slice(&[0xFD, 0x4E, 0x0B]);
    push_wasm_func_body(&mut code_sec, &simd_body);

    for _ in 0..promoted_count {
        push_wasm_func_body(&mut code_sec, &[0x00, 0x01, 0x0B]);
    }

    let mut main_body = vec![0x00];
    if !stdout_payload.is_empty() {
        main_body.push(0x41);
        push_sleb32(&mut main_body, 0);
        main_body.push(0x41);
        push_sleb32(&mut main_body, i32::try_from(stdout_offset).unwrap_or(256));
        main_body.extend_from_slice(&[0x36, 0x02, 0x00]);
        main_body.push(0x41);
        push_sleb32(&mut main_body, 4);
        main_body.push(0x41);
        push_sleb32(
            &mut main_body,
            i32::try_from(stdout_payload.len()).unwrap_or(0),
        );
        main_body.extend_from_slice(&[0x36, 0x02, 0x00]);
        main_body.extend_from_slice(&[
            0x41, 0x01, 0x41, 0x00, 0x41, 0x01, 0x41, 0x08, 0x10, 0x00, 0x1A,
        ]);
    }
    for p_idx in 0..promoted_count {
        main_body.push(0x10);
        push_uleb32(&mut main_body, 2_u32.saturating_add(p_idx));
    }
    main_body.push(0x41);
    push_sleb32(&mut main_body, exit_code);
    main_body.push(0x0B);
    push_wasm_func_body(&mut code_sec, &main_body);

    let mut start_body = vec![0x00, 0x10];
    push_uleb32(&mut start_body, main_func_idx);
    start_body.extend_from_slice(&[0x1A, 0x0B]);
    push_wasm_func_body(&mut code_sec, &start_body);
    push_wasm_section(wasm, 10, &code_sec);
}

// ============================================================================
// Stage 2.3b: `x86_64` (SysV Intel & AT&T) and `AArch64` (AAPCS64) Emitters
// ============================================================================

/// Emits `x86_64` System V AMD64 assembly (in `Intel` or `AT&T` syntax) with exact line correlations.
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `syntax` - [`X86AsmSyntax::Intel`] or [`X86AsmSyntax::Att`].
fn emit_x86_64_showcase(
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    syntax: X86AsmSyntax,
) -> (String, BTreeMap<LineNumber, IrLineRange>) {
    let mut tb = TrackedTextBuilder::new();
    match syntax {
        X86AsmSyntax::Intel => tb.push_untracked("  .intel_syntax noprefix"),
        X86AsmSyntax::Att => tb.push_untracked("  .att_syntax prefix"),
    }
    let (ws_data, bss_tail) = split_data_and_bss_tail(&slabs.working_init);
    if !ws_data.is_empty() {
        tb.push_untracked("  .section .data");
        tb.push_tracked(
            &slabs.program_loc,
            &format!(
                "ws_{}: .byte {}",
                slabs.symbol_stem,
                format_csv_bytes(ws_data, 32)
            ),
        );
    }
    if bss_tail > 0 {
        tb.push_untracked("  .section .bss");
        tb.push_tracked(
            &slabs.program_loc,
            &format!("  .lcomm ws_{}_bss, {bss_tail}", slabs.symbol_stem),
        );
    }
    tb.push_untracked("  .section .text");

    let mut lbl_id = 0_u32;
    for blk in &ir_prog.procedures {
        if let Some(fn_sym) = &blk.promoted_fn {
            tb.push_tracked(&blk.loc, &format!("{fn_sym}:"));
            emit_x86_prologue(&mut tb, &blk.loc, syntax);
            emit_x86_ops(&mut tb, &blk.ops, &slabs.symbol_stem, syntax, &mut lbl_id);
            emit_x86_epilogue(&mut tb, &blk.loc, syntax, false);
        }
    }

    tb.push_untracked(&format!("  .globl {}", ir_prog.symbol_stem));
    tb.push_tracked(&ir_prog.loc, &format!("{}:", ir_prog.symbol_stem));
    emit_x86_prologue(&mut tb, &ir_prog.loc, syntax);
    emit_x86_ops(
        &mut tb,
        &ir_prog.entry_ops,
        &slabs.symbol_stem,
        syntax,
        &mut lbl_id,
    );
    for blk in &ir_prog.procedures {
        if blk.promoted_fn.is_none() {
            tb.push_tracked(&blk.loc, &format!(".Lpara_{}:", blk.sym_name));
            emit_x86_ops(&mut tb, &blk.ops, &slabs.symbol_stem, syntax, &mut lbl_id);
        }
    }
    emit_x86_epilogue(&mut tb, &ir_prog.loc, syntax, true);
    tb.finish()
}

/// Emits a `SysV` `x86_64` frame prologue line.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Function [`IrSourceLoc`].
/// * `syntax` - [`X86AsmSyntax`].
fn emit_x86_prologue(tb: &mut TrackedTextBuilder, loc: &IrSourceLoc, syntax: X86AsmSyntax) {
    match syntax {
        X86AsmSyntax::Intel => {
            tb.push_tracked(loc, "  push rbp");
            tb.push_tracked(loc, "  mov rbp, rsp");
        }
        X86AsmSyntax::Att => {
            tb.push_tracked(loc, "  pushq %rbp");
            tb.push_tracked(loc, "  movq %rsp, %rbp");
        }
    }
}

/// Emits a `SysV` `x86_64` frame epilogue line.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Function [`IrSourceLoc`].
/// * `syntax` - [`X86AsmSyntax`].
/// * `zero_eax` - `true` to clear `eax` (`RETURN-CODE = 0`) before returning.
fn emit_x86_epilogue(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    syntax: X86AsmSyntax,
    zero_eax: bool,
) {
    match syntax {
        X86AsmSyntax::Intel => {
            if zero_eax {
                tb.push_tracked(loc, "  xor eax, eax");
            }
            tb.push_tracked(loc, "  pop rbp");
            tb.push_tracked(loc, "  ret");
        }
        X86AsmSyntax::Att => {
            if zero_eax {
                tb.push_tracked(loc, "  xorl %eax, %eax");
            }
            tb.push_tracked(loc, "  popq %rbp");
            tb.push_tracked(loc, "  retq");
        }
    }
}

/// Emits `x86_64` instructions for `ops` in `Intel` or `AT&T` syntax.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ops` - Lowered operation slice.
/// * `stem` - Program symbol stem (`ws_<stem>`).
/// * `syntax` - [`X86AsmSyntax`].
/// * `lbl` - Monotonic local branch label counter.
fn emit_x86_ops(
    tb: &mut TrackedTextBuilder,
    ops: &[IrOp],
    stem: &str,
    syntax: X86AsmSyntax,
    lbl: &mut u32,
) {
    let call_kw = match syntax {
        X86AsmSyntax::Intel => "call",
        X86AsmSyntax::Att => "callq",
    };
    for op in ops {
        let loc = op_loc(op);
        match op {
            IrOp::Move(mv) => emit_x86_move_op(
                tb,
                loc,
                stem,
                syntax,
                mv.dst_offset,
                mv.dst_len,
                mv.folded_bytes.as_deref(),
            ),
            IrOp::Arith(arith) => emit_x86_arith_op(tb, arith, stem, syntax, lbl),
            IrOp::If {
                then_ops, else_ops, ..
            } => {
                *lbl += 1;
                let id = *lbl;
                tb.push_tracked(loc, &format!("  je .Lelse_{id}"));
                emit_x86_ops(tb, then_ops, stem, syntax, lbl);
                tb.push_tracked(loc, &format!("  jmp .Lendif_{id}"));
                tb.push_tracked(loc, &format!(".Lelse_{id}:"));
                emit_x86_ops(tb, else_ops, stem, syntax, lbl);
                tb.push_tracked(loc, &format!(".Lendif_{id}:"));
            }
            IrOp::Loop {
                body_ops, step_ops, ..
            } => {
                *lbl += 1;
                let id = *lbl;
                tb.push_tracked(loc, &format!(".Lloop_{id}:"));
                emit_x86_ops(tb, body_ops, stem, syntax, lbl);
                emit_x86_ops(tb, step_ops, stem, syntax, lbl);
                tb.push_tracked(loc, &format!("  jne .Lloop_{id}"));
            }
            IrOp::Perform {
                promoted_fn,
                is_tail_call,
                start_name,
                ..
            } => {
                let line = promoted_fn.as_deref().map_or_else(
                    || format!("  nop # perform {start_name}"),
                    |fn_sym| {
                        let mnem = if *is_tail_call { "jmp" } else { call_kw };
                        format!("  {mnem} {fn_sym}")
                    },
                );
                tb.push_tracked(loc, &line);
            }
            IrOp::Display { .. } => {
                tb.push_tracked(loc, &format!("  {call_kw} __coblang_rt_display"));
            }
            IrOp::StringManip(sm) => {
                let (_, rt_fn) = sm.verb.ir_names();
                tb.push_tracked(loc, &format!("  {call_kw} {rt_fn}"));
                emit_x86_ops(tb, &sm.on_overflow, stem, syntax, lbl);
                emit_x86_ops(tb, &sm.not_on_overflow, stem, syntax, lbl);
            }
            IrOp::JsonGenerate(jg) => {
                tb.push_tracked(loc, &format!("  {call_kw} __coblang_rt_json_generate"));
                emit_x86_ops(tb, &jg.on_exception, stem, syntax, lbl);
                emit_x86_ops(tb, &jg.not_on_exception, stem, syntax, lbl);
            }
            IrOp::Return { mode, .. } => {
                let line = match (mode, syntax) {
                    (HirReturnMode::StopRun, _) => format!("  {call_kw} __coblang_rt_stop_run"),
                    (_, X86AsmSyntax::Intel) => String::from("  ret"),
                    (_, X86AsmSyntax::Att) => String::from("  retq"),
                };
                tb.push_tracked(loc, &line);
            }
            IrOp::RuntimeDispatch { rt_symbol, .. } => {
                tb.push_tracked(loc, &format!("  {call_kw} {rt_symbol}"));
            }
        }
    }
}

/// Emits `x86_64` `MOVE` instructions (constant-folded store vs `@__coblang_rt_move` call).
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Operation [`IrSourceLoc`].
/// * `stem` - Program symbol stem (`ws_<stem>`).
/// * `syntax` - [`X86AsmSyntax`].
/// * `dst_offset` - Destination slab byte offset.
/// * `dst_len` - Destination byte width.
/// * `folded_bytes` - Optional folded immediate bytes.
fn emit_x86_move_op(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    stem: &str,
    syntax: X86AsmSyntax,
    dst_offset: usize,
    dst_len: usize,
    folded_bytes: Option<&[u8]>,
) {
    if let Some(bytes) = folded_bytes {
        let imm = pack_first_u64_le(bytes);
        match syntax {
            X86AsmSyntax::Intel => {
                tb.push_tracked(loc, &format!("  movabs rax, {imm}"));
                tb.push_tracked(
                    loc,
                    &format!("  mov qword ptr [rip + ws_{stem} + {dst_offset}], rax"),
                );
            }
            X86AsmSyntax::Att => {
                tb.push_tracked(loc, &format!("  movabsq ${imm}, %rax"));
                tb.push_tracked(loc, &format!("  movq %rax, ws_{stem}+{dst_offset}(%rip)"));
            }
        }
    } else {
        match syntax {
            X86AsmSyntax::Intel => {
                tb.push_tracked(loc, &format!("  lea rdi, [rip + ws_{stem} + {dst_offset}]"));
                tb.push_tracked(loc, &format!("  mov edx, {dst_len}"));
                tb.push_tracked(loc, "  call __coblang_rt_move");
            }
            X86AsmSyntax::Att => {
                tb.push_tracked(loc, &format!("  leaq ws_{stem}+{dst_offset}(%rip), %rdi"));
                tb.push_tracked(loc, &format!("  movl ${dst_len}, %edx"));
                tb.push_tracked(loc, "  callq __coblang_rt_move");
            }
        }
    }
}

/// Emits `x86_64` arithmetic instructions (including split-64 `mul` + `shr` magic division).
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `arith` - Arithmetic payload.
/// * `stem` - Program symbol stem (`ws_<stem>`).
/// * `syntax` - [`X86AsmSyntax`].
/// * `lbl` - Monotonic local branch label counter.
fn emit_x86_arith_op(
    tb: &mut TrackedTextBuilder,
    arith: &IrArithOp,
    stem: &str,
    syntax: X86AsmSyntax,
    lbl: &mut u32,
) {
    let off = arith.targets.first().map_or(0, |t| t.offset);
    match syntax {
        X86AsmSyntax::Intel => {
            tb.push_tracked(
                &arith.loc,
                &format!(
                    "  mov rax, qword ptr [rip + ws_{stem} + {off}] ; {}",
                    arith.op_kind
                ),
            );
            if let Some(sp) = &arith.split64 {
                tb.push_tracked(&arith.loc, &format!("  movabs rcx, {:#x}", sp.magic_mul));
                tb.push_tracked(&arith.loc, "  mul rcx");
                tb.push_tracked(&arith.loc, &format!("  shr rdx, {}", sp.post_shift));
            }
        }
        X86AsmSyntax::Att => {
            tb.push_tracked(
                &arith.loc,
                &format!("  movq ws_{stem}+{off}(%rip), %rax # {}", arith.op_kind),
            );
            if let Some(sp) = &arith.split64 {
                tb.push_tracked(&arith.loc, &format!("  movabsq ${:#x}, %rcx", sp.magic_mul));
                tb.push_tracked(&arith.loc, "  mulq %rcx");
                tb.push_tracked(&arith.loc, &format!("  shrq ${}, %rdx", sp.post_shift));
            }
        }
    }
    emit_x86_ops(tb, &arith.on_size_error, stem, syntax, lbl);
    emit_x86_ops(tb, &arith.not_on_size_error, stem, syntax, lbl);
}

/// Emits `AArch64` AAPCS64 assembly text with exact 1-based line correlations.
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
fn emit_aarch64_showcase(
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
) -> (String, BTreeMap<LineNumber, IrLineRange>) {
    let mut tb = TrackedTextBuilder::new();
    tb.push_untracked("  .arch armv8-a");
    let (ws_data, bss_tail) = split_data_and_bss_tail(&slabs.working_init);
    if !ws_data.is_empty() {
        tb.push_untracked("  .section .data");
        tb.push_tracked(
            &slabs.program_loc,
            &format!(
                "ws_{}: .byte {}",
                slabs.symbol_stem,
                format_csv_bytes(ws_data, 32)
            ),
        );
    }
    if bss_tail > 0 {
        tb.push_untracked("  .section .bss");
        tb.push_tracked(
            &slabs.program_loc,
            &format!("  .lcomm ws_{}_bss, {bss_tail}", slabs.symbol_stem),
        );
    }
    tb.push_untracked("  .section .text");

    let mut lbl_id = 0_u32;
    for blk in &ir_prog.procedures {
        if let Some(fn_sym) = &blk.promoted_fn {
            tb.push_tracked(&blk.loc, &format!("{fn_sym}:"));
            tb.push_tracked(&blk.loc, "  stp x29, x30, [sp, #-16]!");
            tb.push_tracked(&blk.loc, "  mov x29, sp");
            emit_aarch64_ops(&mut tb, &blk.ops, &slabs.symbol_stem, &mut lbl_id);
            tb.push_tracked(&blk.loc, "  ldp x29, x30, [sp], #16");
            tb.push_tracked(&blk.loc, "  ret");
        }
    }

    tb.push_untracked(&format!("  .global {}", ir_prog.symbol_stem));
    tb.push_tracked(&ir_prog.loc, &format!("{}:", ir_prog.symbol_stem));
    tb.push_tracked(&ir_prog.loc, "  stp x29, x30, [sp, #-16]!");
    tb.push_tracked(&ir_prog.loc, "  mov x29, sp");
    emit_aarch64_ops(&mut tb, &ir_prog.entry_ops, &slabs.symbol_stem, &mut lbl_id);
    for blk in &ir_prog.procedures {
        if blk.promoted_fn.is_none() {
            tb.push_tracked(&blk.loc, &format!(".Lpara_{}:", blk.sym_name));
            emit_aarch64_ops(&mut tb, &blk.ops, &slabs.symbol_stem, &mut lbl_id);
        }
    }
    tb.push_tracked(&ir_prog.loc, "  mov w0, #0");
    tb.push_tracked(&ir_prog.loc, "  ldp x29, x30, [sp], #16");
    tb.push_tracked(&ir_prog.loc, "  ret");
    tb.finish()
}

/// Emits `AArch64` AAPCS64 instructions for `ops` into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ops` - Lowered operation slice.
/// * `stem` - Program symbol stem (`ws_<stem>`).
/// * `lbl` - Monotonic local branch label counter.
fn emit_aarch64_ops(tb: &mut TrackedTextBuilder, ops: &[IrOp], stem: &str, lbl: &mut u32) {
    for op in ops {
        let loc = op_loc(op);
        match op {
            IrOp::Move(mv) => emit_aarch64_move_op(
                tb,
                loc,
                stem,
                mv.dst_offset,
                mv.dst_len,
                mv.folded_bytes.as_deref(),
            ),
            IrOp::Arith(arith) => emit_aarch64_arith_op(tb, arith, stem, lbl),
            IrOp::If {
                then_ops, else_ops, ..
            } => {
                *lbl += 1;
                let id = *lbl;
                tb.push_tracked(loc, &format!("  cbz w8, .Lelse_{id}"));
                emit_aarch64_ops(tb, then_ops, stem, lbl);
                tb.push_tracked(loc, &format!("  b .Lendif_{id}"));
                tb.push_tracked(loc, &format!(".Lelse_{id}:"));
                emit_aarch64_ops(tb, else_ops, stem, lbl);
                tb.push_tracked(loc, &format!(".Lendif_{id}:"));
            }
            IrOp::Loop {
                body_ops, step_ops, ..
            } => {
                *lbl += 1;
                let id = *lbl;
                tb.push_tracked(loc, &format!(".Lloop_{id}:"));
                emit_aarch64_ops(tb, body_ops, stem, lbl);
                emit_aarch64_ops(tb, step_ops, stem, lbl);
                tb.push_tracked(loc, &format!("  cbnz w8, .Lloop_{id}"));
            }
            IrOp::Perform {
                promoted_fn,
                is_tail_call,
                start_name,
                ..
            } => {
                let line = promoted_fn.as_deref().map_or_else(
                    || format!("  nop // perform {start_name}"),
                    |fn_sym| {
                        let br = if *is_tail_call { "b" } else { "bl" };
                        format!("  {br} {fn_sym}")
                    },
                );
                tb.push_tracked(loc, &line);
            }
            IrOp::Display { .. } => tb.push_tracked(loc, "  bl __coblang_rt_display"),
            IrOp::StringManip(sm) => {
                let (_, rt_fn) = sm.verb.ir_names();
                tb.push_tracked(loc, &format!("  bl {rt_fn}"));
                emit_aarch64_ops(tb, &sm.on_overflow, stem, lbl);
                emit_aarch64_ops(tb, &sm.not_on_overflow, stem, lbl);
            }
            IrOp::JsonGenerate(jg) => {
                tb.push_tracked(loc, "  bl __coblang_rt_json_generate");
                emit_aarch64_ops(tb, &jg.on_exception, stem, lbl);
                emit_aarch64_ops(tb, &jg.not_on_exception, stem, lbl);
            }
            IrOp::Return { mode, .. } => match mode {
                HirReturnMode::StopRun => tb.push_tracked(loc, "  bl __coblang_rt_stop_run"),
                HirReturnMode::Goback | HirReturnMode::ExitProgram => tb.push_tracked(loc, "  ret"),
            },
            IrOp::RuntimeDispatch { rt_symbol, .. } => {
                tb.push_tracked(loc, &format!("  bl {rt_symbol}"));
            }
        }
    }
}

/// Emits `AArch64` `MOVE` instructions (folded immediate vs `bl __coblang_rt_move`).
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Operation [`IrSourceLoc`].
/// * `stem` - Program symbol stem (`ws_<stem>`).
/// * `dst_offset` - Destination slab byte offset.
/// * `dst_len` - Destination byte width.
/// * `folded_bytes` - Optional folded immediate bytes.
fn emit_aarch64_move_op(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    stem: &str,
    dst_offset: usize,
    dst_len: usize,
    folded_bytes: Option<&[u8]>,
) {
    tb.push_tracked(loc, &format!("  adrp x0, ws_{stem}"));
    tb.push_tracked(loc, &format!("  add x0, x0, :lo12:ws_{stem}"));
    if let Some(bytes) = folded_bytes {
        let imm = pack_first_u64_le(bytes) & 0xFFFF;
        tb.push_tracked(loc, &format!("  mov x8, #{imm}"));
        tb.push_tracked(loc, &format!("  str x8, [x0, #{dst_offset}]"));
    } else {
        tb.push_tracked(loc, &format!("  mov x2, #{dst_len}"));
        tb.push_tracked(loc, "  bl __coblang_rt_move");
    }
}

/// Emits `AArch64` arithmetic instructions (including `umulh` magic reciprocal division).
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `arith` - Arithmetic payload.
/// * `stem` - Program symbol stem (`ws_<stem>`).
/// * `lbl` - Monotonic local branch label counter.
fn emit_aarch64_arith_op(
    tb: &mut TrackedTextBuilder,
    arith: &IrArithOp,
    stem: &str,
    lbl: &mut u32,
) {
    let off = arith.targets.first().map_or(0, |t| t.offset);
    tb.push_tracked(
        &arith.loc,
        &format!("  adrp x0, ws_{stem} // {}", arith.op_kind),
    );
    tb.push_tracked(&arith.loc, &format!("  ldr x8, [x0, #{off}]"));
    if let Some(sp) = &arith.split64 {
        tb.push_tracked(
            &arith.loc,
            &format!(
                "  umulh x9, x8, x10 // magic={:#x} lsr #{}",
                sp.magic_mul, sp.post_shift
            ),
        );
    }
    emit_aarch64_ops(tb, &arith.on_size_error, stem, lbl);
    emit_aarch64_ops(tb, &arith.not_on_size_error, stem, lbl);
}

// ============================================================================
// Helper Functions (Formatting, Constant Encoding, LEB128, and Line Merging)
// ============================================================================

/// Merges per-stage `LineNumber -> IrLineRange` maps into a sorted [`Vec<LineCorrelation>`].
///
/// # Arguments
///
/// * `mlir` - MLIR line range map.
/// * `llvm` - LLVM IR line range map.
/// * `asm` - Assembly line range map.
fn merge_line_correlations(
    mlir: &BTreeMap<LineNumber, IrLineRange>,
    llvm: &BTreeMap<LineNumber, IrLineRange>,
    asm: &BTreeMap<LineNumber, IrLineRange>,
) -> Vec<LineCorrelation> {
    let mut keys = BTreeSet::new();
    keys.extend(mlir.keys().copied());
    keys.extend(llvm.keys().copied());
    keys.extend(asm.keys().copied());
    keys.into_iter()
        .map(|source_line| LineCorrelation {
            source_line,
            mlir_range: mlir.get(&source_line).copied(),
            llvm_range: llvm.get(&source_line).copied(),
            asm_range: asm.get(&source_line).copied(),
        })
        .collect()
}

/// Returns `true` for non-storage Data Division entries (`78` constants, `88` condition names, `CompileTimeConstant`).
///
/// # Arguments
///
/// * `item` - Candidate [`HirDataItem`].
const fn is_non_storage_level(item: &HirDataItem) -> bool {
    matches!(
        item.level,
        LevelNumber::Condition88 | LevelNumber::Constant78
    ) || matches!(item.section, HirStorageSection::CompileTimeConstant)
}

/// Maps any storage-backed [`HirStorageSection`] to its owning [`SlabSectionKind`].
///
/// # Arguments
///
/// * `section` - HIR storage section.
const fn classify_item_slab(section: HirStorageSection) -> SlabSectionKind {
    match section {
        HirStorageSection::LocalStorage => SlabSectionKind::LocalStorage,
        HirStorageSection::Linkage => SlabSectionKind::Linkage,
        HirStorageSection::FileSection(_)
        | HirStorageSection::WorkingStorage
        | HirStorageSection::ExternalWorkingStorage { .. }
        | HirStorageSection::InheritedGlobal { .. }
        | HirStorageSection::BasedStorage
        | HirStorageSection::CompileTimeConstant
        | HirStorageSection::SpecialRegister => SlabSectionKind::WorkingStorage,
    }
}

/// Mapping of root `01`/`77` [`DataItemId`] to `(SlabSectionKind, base_byte_offset)`.
type RootSlabMap = BTreeMap<DataItemId, (SlabSectionKind, usize)>;

/// Computes `(root_bases, working_len, local_len, linkage_len)` for all root storage items in `prog`.
///
/// # Arguments
///
/// * `prog` - Owning [`HirProgram`].
fn allocate_root_slab_bases(prog: &HirProgram) -> (RootSlabMap, usize, usize, usize) {
    let mut working_cursor = 0_usize;
    let mut local_cursor = 0_usize;
    let mut linkage_cursor = 0_usize;
    let mut root_bases: RootSlabMap = BTreeMap::new();

    for item in &prog.data_items {
        if is_non_storage_level(item) || item.parent.is_some() {
            continue;
        }
        if let Some(existing) = item.redefines.and_then(|tid| root_bases.get(&tid).copied()) {
            root_bases.insert(item.id, existing);
            continue;
        }
        let slab = classify_item_slab(item.section);
        let sz = (item.total_byte_size as usize).max(1);
        let base = match slab {
            SlabSectionKind::WorkingStorage => {
                let b = working_cursor;
                working_cursor = working_cursor.saturating_add(sz);
                b
            }
            SlabSectionKind::LocalStorage => {
                let b = local_cursor;
                local_cursor = local_cursor.saturating_add(sz);
                b
            }
            SlabSectionKind::Linkage => {
                let b = linkage_cursor;
                linkage_cursor = linkage_cursor.saturating_add(sz);
                b
            }
        };
        root_bases.insert(item.id, (slab, base));
    }
    (root_bases, working_cursor, local_cursor, linkage_cursor)
}

/// Initializes one Data Division item's backing bytes inside `target_slab` and returns its [`FieldSlabEntry`].
///
/// # Arguments
///
/// * `prog` - Owning [`HirProgram`].
/// * `item` - Resolved [`HirDataItem`].
/// * `slab` - Assigned [`SlabSectionKind`].
/// * `root_base` - Byte offset of the enclosing root `01`/`77` item inside `target_slab`.
/// * `target_slab` - Mutable backing storage image.
/// * `ptr_width` - Active target [`PointerByteWidth`].
/// * `source_map` - [`SourceMap`] resolving spans.
/// * `interner` - [`SymbolInterner`] resolving identifiers and literals.
/// * `fallback_file` - Fallback filename string.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal slab field builder combining layout, value encoding, and span provenance."
)]
fn build_and_init_field_entry(
    prog: &HirProgram,
    item: &HirDataItem,
    slab: SlabSectionKind,
    root_base: usize,
    target_slab: &mut [u8],
    ptr_width: PointerByteWidth,
    source_map: &SourceMap,
    interner: &SymbolInterner,
    fallback_file: &str,
) -> FieldSlabEntry {
    let slab_offset = root_base.saturating_add(item.byte_offset.as_u32() as usize);
    let single_byte_size = (item.ty.static_byte_size_for_target(ptr_width) as usize).max(1);
    let total_byte_size = (item.total_byte_size as usize).max(single_byte_size);
    let desc = make_move_desc(item.ty.clone(), prog.formatting);

    if item.children.is_empty() && item.redefines.is_none() {
        initialize_elementary_default(
            target_slab,
            slab_offset,
            single_byte_size,
            total_byte_size,
            &desc,
            prog.formatting.default_byte,
        );
    }
    if let Some(val) = &item.initial_value {
        apply_const_initializer(
            target_slab,
            slab_offset,
            single_byte_size,
            total_byte_size,
            val,
            &desc,
            interner,
        );
    }
    if let Some(table_vals) = prog.table_init_values.get(&item.id) {
        for (occ_idx, val) in table_vals.iter().enumerate() {
            let elem_off = slab_offset.saturating_add(occ_idx.saturating_mul(single_byte_size));
            apply_const_initializer(
                target_slab,
                elem_off,
                single_byte_size,
                single_byte_size,
                val,
                &desc,
                interner,
            );
        }
    }

    let name = item
        .name
        .and_then(|s| interner.resolve_canonical(s).ok())
        .map_or_else(|| String::from("FILLER"), String::from);
    let (usage_label, pic_summary) = describe_hir_type(&item.ty, ptr_width);
    let is_special_register = item.section == HirStorageSection::SpecialRegister;
    let mut loc = resolve_ir_loc(item.span, source_map, fallback_file);
    if is_special_register {
        loc.track_correlation = false;
    }
    FieldSlabEntry {
        id: item.id,
        name,
        level: item.level.as_u8(),
        parent: item.parent,
        children: item.children.clone(),
        slab,
        slab_offset,
        single_byte_size,
        total_byte_size,
        usage_label,
        pic_summary,
        desc,
        is_special_register,
        loc,
    }
}

/// Walks parent pointers to locate the root `01`/`77` [`DataItemId`].
///
/// # Arguments
///
/// * `prog` - Owning [`HirProgram`].
/// * `item` - Starting [`HirDataItem`].
fn find_root_item_id(prog: &HirProgram, item: &HirDataItem) -> DataItemId {
    let mut cur = item;
    while let Some(next) = cur
        .parent
        .and_then(|pid| prog.data_items.iter().find(|d| d.id == pid))
    {
        cur = next;
    }
    cur.id
}

/// Initializes an elementary field's default storage bytes (`0` for numeric/pointer/index, `SPACE` for character)
/// when `-fdefaultbyte` was not explicitly configured.
///
/// # Arguments
///
/// * `slab` - Mutable backing storage slab.
/// * `offset` - Starting byte offset.
/// * `elem_len` - Single-occurrence byte length.
/// * `total_len` - Total byte length across occurrences.
/// * `desc` - [`MoveFieldDesc`] of the elementary item.
/// * `explicit_default` - Optional `-fdefaultbyte` override.
fn initialize_elementary_default(
    slab: &mut [u8],
    offset: usize,
    elem_len: usize,
    total_len: usize,
    desc: &MoveFieldDesc,
    explicit_default: Option<u8>,
) {
    if explicit_default.is_some() {
        return;
    }
    let fig = match desc.ty {
        HirType::ZonedDecimal { .. }
        | HirType::PackedDecimal { .. }
        | HirType::BinaryInt { .. }
        | HirType::FloatBinary { .. }
        | HirType::FloatDecimal { .. } => HirFigurative::Zero,
        HirType::Pointer
        | HirType::ProgramPointer
        | HirType::Index
        | HirType::ObjectRef { .. }
        | HirType::Bit { .. } => HirFigurative::LowValue,
        _ => HirFigurative::Space,
    };
    let count = (total_len / elem_len.max(1)).max(1);
    for occ in 0..count {
        let start = offset.saturating_add(occ.saturating_mul(elem_len));
        let end = start.saturating_add(elem_len);
        let _init: Option<Result<()>> = slab
            .get_mut(start..end)
            .map(|dst| execute_move(MoveSource::Figurative(fig.clone()), dst, desc));
    }
}

/// Encodes a [`HirConstValue`] initializer across all occurrences of `[offset .. offset + total_len]`.
///
/// # Arguments
///
/// * `slab` - Mutable backing storage slab.
/// * `offset` - Starting byte offset.
/// * `elem_len` - Single-occurrence byte length.
/// * `total_len` - Total byte length across occurrences.
/// * `val` - Compile-time [`HirConstValue`].
/// * `desc` - Target [`MoveFieldDesc`].
/// * `interner` - [`SymbolInterner`] resolving decimal/float literal text.
pub fn apply_const_initializer(
    slab: &mut [u8],
    offset: usize,
    elem_len: usize,
    total_len: usize,
    val: &HirConstValue,
    desc: &MoveFieldDesc,
    interner: &SymbolInterner,
) {
    let mut single_buf = vec![desc.overpunch.space_byte(); elem_len.max(1)];
    encode_const_into_slice(val, &mut single_buf, desc, interner);
    let count = (total_len / elem_len.max(1)).max(1);
    for occ in 0..count {
        let start = offset.saturating_add(occ.saturating_mul(elem_len));
        let end = start.saturating_add(elem_len);
        let _copied: Option<()> = slab
            .get_mut(start..end)
            .map(|dst| dst.copy_from_slice(&single_buf));
    }
}

/// Encodes one [`HirConstValue`] into `dst` according to `desc`.
///
/// # Arguments
///
/// * `val` - Constant payload.
/// * `dst` - Destination elementary field buffer.
/// * `desc` - Target [`MoveFieldDesc`].
/// * `interner` - [`SymbolInterner`] resolving literal symbols.
pub fn encode_const_into_slice(
    val: &HirConstValue,
    dst: &mut [u8],
    desc: &MoveFieldDesc,
    interner: &SymbolInterner,
) {
    match val {
        HirConstValue::Bytes(bytes) => {
            let _ignored = execute_move(MoveSource::AlphanumericLiteral(bytes), dst, desc);
        }
        HirConstValue::NationalBytes(bytes) => {
            let mut le = bytes.clone();
            for pair in le.as_chunks_mut::<2>().0 {
                pair.reverse();
            }
            let _ignored = execute_move(MoveSource::NationalLiteralUtf16Le(&le), dst, desc);
        }
        HirConstValue::Utf8Bytes(bytes) => {
            let _ignored = execute_move(MoveSource::Utf8Literal(bytes), dst, desc);
        }
        HirConstValue::Figurative(fig) => {
            let _ignored = execute_move(MoveSource::Figurative(fig.clone()), dst, desc);
        }
        HirConstValue::Decimal { text, scale, sign } => {
            let decimal_val = parse_hir_const_decimal(*text, *scale, *sign, interner);
            let _ignored = execute_move(MoveSource::Decimal(decimal_val), dst, desc);
        }
        HirConstValue::Float(sym) => {
            let raw = interner.resolve_original(*sym).unwrap_or("0");
            let decimal_val = FixedDecimal::parse_str(raw).unwrap_or(FixedDecimal::ZERO);
            let _ignored = execute_move(MoveSource::Decimal(decimal_val), dst, desc);
        }
    }
}

/// Parses a [`HirConstValue::Decimal`] triplet into an exact [`FixedDecimal`].
///
/// # Arguments
///
/// * `text_sym` - Interned digit string symbol.
/// * `scale` - Declared decimal [`coblang_common::ScaleFactor`].
/// * `sign` - Explicit [`HirDecimalSign`].
/// * `interner` - [`SymbolInterner`].
#[must_use]
pub fn parse_hir_const_decimal(
    text_sym: coblang_common::SymbolId,
    scale: coblang_common::ScaleFactor,
    sign: HirDecimalSign,
    interner: &SymbolInterner,
) -> FixedDecimal {
    let raw = interner.resolve_original(text_sym).unwrap_or("0");
    if raw.contains('.') {
        let parsed = FixedDecimal::parse_str(raw).unwrap_or(FixedDecimal::ZERO);
        return match sign {
            HirDecimalSign::Negative if !parsed.is_negative() => parsed.negated(),
            _ => parsed,
        };
    }
    let mag: i128 = raw.trim().parse().unwrap_or(0);
    let signed_mag = match sign {
        HirDecimalSign::Negative => -mag,
        _ => mag,
    };
    FixedDecimal::from_i128_scaled(signed_mag, scale)
}

/// Pre-encodes a constant [`HirExpr::Const`] `MOVE` into `entry`'s byte representation for `-O1`+ folding.
///
/// # Arguments
///
/// * `src` - Source [`HirExpr`].
/// * `entry` - Destination [`FieldSlabEntry`].
/// * `interner` - [`SymbolInterner`].
fn try_preencode_const_move(
    src: &HirExpr,
    entry: &FieldSlabEntry,
    interner: &SymbolInterner,
) -> Option<ConstInitBytes> {
    let HirExpr::Const { value, .. } = src else {
        return None;
    };
    let mut encoded_dst = vec![entry.desc.overpunch.space_byte(); entry.single_byte_size];
    encode_const_into_slice(value, &mut encoded_dst, &entry.desc, interner);
    let disp_res = format_field_for_display(&encoded_dst, &entry.desc);
    let display_text =
        String::from_utf8_lossy(disp_res.as_deref().unwrap_or(&encoded_dst)).into_owned();
    Some(ConstInitBytes {
        dst_item: entry.id,
        encoded_dst,
        display_text,
    })
}

/// Returns `(usage_label, pic_summary)` describing `ty` for MLIR `cobol.field_decl` and debugger watch items.
///
/// # Arguments
///
/// * `ty` - Resolved [`HirType`].
/// * `ptr_width` - Active target [`PointerByteWidth`].
#[must_use]
pub fn describe_hir_type(ty: &HirType, ptr_width: PointerByteWidth) -> (&'static str, String) {
    match ty {
        HirType::Alphabetic { byte_len, .. } => ("USAGE DISPLAY", format!("A({byte_len})")),
        HirType::Alphanumeric { byte_len, .. } => ("USAGE DISPLAY", format!("X({byte_len})")),
        HirType::AlphanumericEdited { byte_len, .. } => {
            ("ALPHANUMERIC-EDITED", format!("X-EDITED({byte_len})"))
        }
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => {
            let s = if *sign == NumericSignSpec::Unsigned {
                ""
            } else {
                "S"
            };
            (
                "USAGE DISPLAY",
                format_decimal_pic(s, digits.get(), scale.get()),
            )
        }
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } => {
            let usage = match unsigned_comp6 {
                Comp6Mode::StandardComp3 => "COMP-3",
                Comp6Mode::UnsignedComp6 => "COMP-6",
            };
            let s = if *sign == Signedness::Signed { "S" } else { "" };
            (usage, format_decimal_pic(s, digits.get(), scale.get()))
        }
        HirType::BinaryInt {
            digits,
            scale,
            sign,
            trunc,
            ..
        } => {
            let usage = match trunc {
                TruncationPolicy::FullBinaryRange => "COMP-5",
                TruncationPolicy::TruncateToPic | TruncationPolicy::BinaryNoTrunc => "BINARY",
            };
            let s = if *sign == Signedness::Signed { "S" } else { "" };
            (usage, format_decimal_pic(s, digits.get(), scale.get()))
        }
        HirType::NumericEdited {
            byte_len,
            digits,
            scale,
            ..
        } => (
            "NUMERIC-EDITED",
            format!("EDITED({}d,s{},{}B)", digits.get(), scale.get(), byte_len),
        ),
        HirType::FloatBinary { width } => match width {
            FloatBinaryWidth::Bits32 => ("COMP-1", String::from("FLOAT-SHORT")),
            FloatBinaryWidth::Bits64 => ("COMP-2", String::from("FLOAT-LONG")),
            FloatBinaryWidth::Bits128 => ("FLOAT-EXTENDED", String::from("FLOAT-EXTENDED")),
        },
        HirType::FloatDecimal { width } => match width {
            FloatDecimalWidth::Decimal64 => ("FLOAT-DECIMAL-16", String::from("DEC64")),
            FloatDecimalWidth::Decimal128 => ("FLOAT-DECIMAL-34", String::from("DEC128")),
        },
        HirType::National { char_len, .. } | HirType::NationalEdited { char_len, .. } => {
            ("USAGE NATIONAL", format!("N({char_len})"))
        }
        HirType::Utf8 { byte_len } => ("USAGE UTF-8", format!("UTF8({byte_len}B)")),
        HirType::Utf8Chars { max_chars, .. } => ("PIC U(n)", format!("U({max_chars})")),
        HirType::Bit { bit_len } => ("USAGE BIT", format!("1({bit_len})")),
        HirType::Pointer | HirType::ProgramPointer => {
            ("USAGE POINTER", format!("PTR({}B)", ptr_width.as_u32()))
        }
        HirType::Index => ("USAGE INDEX", format!("IDX({}B)", ptr_width.as_u32())),
        HirType::ObjectRef { .. } => ("OBJECT REFERENCE", format!("OBJ({}B)", ptr_width.as_u32())),
        HirType::Group {
            static_byte_len, ..
        } => ("GROUP", format!("GROUP({static_byte_len}B)")),
    }
}

/// Formats a compact `PICTURE` descriptor string (e.g. `"S9(7)V9(2)"` or `"9(5)"`).
///
/// # Arguments
///
/// * `sign_prefix` - `""` or `"S"`.
/// * `digits` - Total decimal digits.
/// * `scale` - Decimal scale factor.
fn format_decimal_pic(sign_prefix: &str, digits: u8, scale: i16) -> String {
    if scale > 0 && scale < i16::from(digits) {
        let frac = u8::try_from(scale).unwrap_or(0);
        let int_d = digits.saturating_sub(frac);
        format!("{sign_prefix}9({int_d})V9({frac})")
    } else if scale > 0 {
        format!("{sign_prefix}V9({digits})S({scale})")
    } else if scale < 0 {
        format!("{sign_prefix}9({digits})P({})", -scale)
    } else {
        format!("{sign_prefix}9({digits})")
    }
}

/// Resolves a [`SourceSpan`] to an [`IrSourceLoc`] against `source_map`.
///
/// # Arguments
///
/// * `span` - HIR [`SourceSpan`].
/// * `source_map` - [`SourceMap`] containing source text.
/// * `fallback_file` - Display filename when `span` cannot be resolved.
fn resolve_ir_loc(span: SourceSpan, source_map: &SourceMap, fallback_file: &str) -> IrSourceLoc {
    if let Ok(resolved) = source_map.resolve_span(span) {
        IrSourceLoc {
            file: resolved.file_path,
            line: resolved.line,
            column: resolved.column,
            track_correlation: span.len.as_u32() > 0 || span.start.as_u32() > 0,
        }
    } else {
        IrSourceLoc {
            file: String::from(fallback_file),
            line: LineNumber::ONE,
            column: ColumnNumber::ONE,
            track_correlation: false,
        }
    }
}

/// Sanitizes an arbitrary COBOL identifier into a valid lowercase IR/ASM symbol `[a-z0-9_]+`.
///
/// # Arguments
///
/// * `raw` - Raw COBOL program, paragraph, or field name.
#[must_use]
pub fn sanitize_ir_symbol(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, 's');
    }
    out
}

/// Returns `(simple_item_id, label, slab_offset, byte_len)` for `place`.
///
/// # Arguments
///
/// * `place` - Lowered [`HirPlace`].
/// * `ctx` - Lowering context.
fn describe_place(
    place: &HirPlace,
    ctx: &LowerCtx<'_>,
) -> (Option<DataItemId>, String, usize, usize) {
    let simple = (place.subscripts.is_empty() && place.refmod.is_none()).then_some(place.item);
    ctx.slabs.field(place.item).map_or_else(
        || {
            (
                None,
                format!("item_{}", place.item.as_u32()),
                place.static_offset.as_u32() as usize,
                (place.effective_ty.static_byte_size() as usize).max(1),
            )
        },
        |entry| {
            let mut label = entry.name.clone();
            if !place.subscripts.is_empty() {
                let subs: Vec<String> = place
                    .subscripts
                    .iter()
                    .map(|(e, _)| format_hir_expr(e, ctx))
                    .collect();
                let _ignored = write!(label, "({})", subs.join(", "));
            }
            if let Some(rm) = &place.refmod {
                let off_s = format_hir_expr(&rm.offset, ctx);
                let len_s = rm
                    .length
                    .as_deref()
                    .map_or_else(String::new, |l| format_hir_expr(l, ctx));
                let _ignored = write!(label, "({off_s}:{len_s})");
            }
            (simple, label, entry.slab_offset, entry.single_byte_size)
        },
    )
}

/// Formats a [`HirExpr`] as a concise human-readable IR summary string.
///
/// # Arguments
///
/// * `expr` - Source [`HirExpr`].
/// * `ctx` - Lowering context.
fn format_hir_expr(expr: &HirExpr, ctx: &LowerCtx<'_>) -> String {
    match expr {
        HirExpr::Place(p) => describe_place(p, ctx).1,
        HirExpr::AddressOf(p) => format!("&{}", describe_place(p, ctx).1),
        HirExpr::LengthOf(p) => format!("len({})", describe_place(p, ctx).1),
        HirExpr::Const { value, .. } => format_const_value(value, ctx.interner),
        HirExpr::Neg(inner) => format!("-({})", format_hir_expr(inner, ctx)),
        HirExpr::Binary { op, lhs, rhs, .. } => {
            let op_s = match op {
                HirBinOp::Add => "+",
                HirBinOp::Sub => "-",
                HirBinOp::Mul => "*",
                HirBinOp::Div => "/",
                HirBinOp::Pow => "**",
                HirBinOp::Concat => "&",
                HirBinOp::BitAnd => "B-AND",
                HirBinOp::BitOr => "B-OR",
                HirBinOp::BitXor => "B-XOR",
                HirBinOp::BitShiftLeft => "<<",
                HirBinOp::BitShiftRight => ">>",
                HirBinOp::BitRotateLeft => "rol",
                HirBinOp::BitRotateRight => "ror",
            };
            format!(
                "({} {op_s} {})",
                format_hir_expr(lhs, ctx),
                format_hir_expr(rhs, ctx)
            )
        }
        HirExpr::CallFunction { name, args, .. } => {
            let fn_name = ctx.interner.resolve_canonical(*name).unwrap_or("FN");
            format!("{fn_name}({} args)", args.len())
        }
        HirExpr::M12Call(call) => format!("intrinsic({} args)", call.args.len()),
        HirExpr::M20(_) => String::from("m20_expr"),
    }
}

/// Formats a [`HirConstValue`] as a concise textual literal summary.
///
/// # Arguments
///
/// * `val` - Constant value.
/// * `interner` - [`SymbolInterner`].
fn format_const_value(val: &HirConstValue, interner: &SymbolInterner) -> String {
    match val {
        HirConstValue::Bytes(b) | HirConstValue::Utf8Bytes(b) => {
            format!("\"{}\"", String::from_utf8_lossy(b))
        }
        HirConstValue::NationalBytes(b) => format!("N\"<{}B>\"", b.len()),
        HirConstValue::Decimal { text, scale, sign } => {
            parse_hir_const_decimal(*text, *scale, *sign, interner).to_string()
        }
        HirConstValue::Float(s) => String::from(interner.resolve_original(*s).unwrap_or("0.0")),
        HirConstValue::Figurative(fig) => match fig {
            HirFigurative::Zero => String::from("ZERO"),
            HirFigurative::Space => String::from("SPACE"),
            HirFigurative::HighValue => String::from("HIGH-VALUE"),
            HirFigurative::LowValue => String::from("LOW-VALUE"),
            HirFigurative::Quote => String::from("QUOTE"),
            HirFigurative::Null => String::from("NULL"),
            HirFigurative::All(p) => format!("ALL \"{}\"", String::from_utf8_lossy(p)),
        },
    }
}

/// Formats a [`HirCondition`] as a concise boolean predicate string.
///
/// # Arguments
///
/// * `cond` - Source [`HirCondition`].
/// * `ctx` - Lowering context.
fn format_hir_cond(cond: &HirCondition, ctx: &LowerCtx<'_>) -> String {
    match cond {
        HirCondition::BoolConst(HirTruthValue::True) => String::from("true"),
        HirCondition::BoolConst(HirTruthValue::False) => String::from("false"),
        HirCondition::Compare { op, lhs, rhs } => {
            let op_s = match op {
                HirRelOp::Eq => "==",
                HirRelOp::Ne => "!=",
                HirRelOp::Lt => "<",
                HirRelOp::Le => "<=",
                HirRelOp::Gt => ">",
                HirRelOp::Ge => ">=",
            };
            format!(
                "{} {op_s} {}",
                format_hir_expr(lhs, ctx),
                format_hir_expr(rhs, ctx)
            )
        }
        HirCondition::ClassCheck { expr, class_name } => {
            let cname = ctx
                .interner
                .resolve_canonical(*class_name)
                .unwrap_or("NUMERIC");
            format!("is_{cname}({})", format_hir_expr(expr, ctx))
        }
        HirCondition::Omitted { item } => format!("omitted(item_{})", item.as_u32()),
        HirCondition::Switch {
            switch_index,
            expected,
        } => format!("switch_{switch_index}=={expected:?}"),
        HirCondition::Not(inner) => format!("!({})", format_hir_cond(inner, ctx)),
        HirCondition::And(a, b) => {
            format!(
                "({} && {})",
                format_hir_cond(a, ctx),
                format_hir_cond(b, ctx)
            )
        }
        HirCondition::Xor(a, b) => {
            format!(
                "({} ^ {})",
                format_hir_cond(a, ctx),
                format_hir_cond(b, ctx)
            )
        }
        HirCondition::Or(a, b) => {
            format!(
                "({} || {})",
                format_hir_cond(a, ctx),
                format_hir_cond(b, ctx)
            )
        }
    }
}

/// Converts HIR `(HirPlace, HirRounding)` targets into [`IrArithTarget`] records.
///
/// # Arguments
///
/// * `targets` - Target place & rounding pairs.
/// * `ctx` - Lowering context.
fn collect_arith_targets(
    targets: &[(HirPlace, HirRounding)],
    ctx: &LowerCtx<'_>,
) -> Vec<IrArithTarget> {
    targets
        .iter()
        .map(|(pl, rnd)| {
            let (_, name, offset, _) = describe_place(pl, ctx);
            let (digits, scale) = extract_type_digits_scale(&pl.effective_ty);
            IrArithTarget {
                item_id: pl.item,
                name,
                offset,
                digits,
                scale,
                rounding: *rnd,
            }
        })
        .collect()
}

/// Extracts `(digits, scale)` from a numeric [`HirType`].
///
/// # Arguments
///
/// * `ty` - HIR storage type.
const fn extract_type_digits_scale(ty: &HirType) -> (u8, i16) {
    match ty {
        HirType::ZonedDecimal { digits, scale, .. }
        | HirType::PackedDecimal { digits, scale, .. }
        | HirType::BinaryInt { digits, scale, .. }
        | HirType::NumericEdited { digits, scale, .. } => (digits.get(), scale.get()),
        _ => (18, 0),
    }
}

/// Estimates the worst-case decimal digit width across `targets` and `expr` (`1..=38`).
///
/// # Arguments
///
/// * `targets` - Receiving arithmetic targets.
/// * `expr` - Evaluated [`HirExpr`].
/// * `ctx` - Lowering context.
fn estimate_arith_digits(targets: &[IrArithTarget], expr: &HirExpr, ctx: &LowerCtx<'_>) -> u8 {
    let mut max_d = targets.iter().map(|t| t.digits).max().unwrap_or(9);
    max_d = max_d.max(estimate_expr_digits(expr, ctx));
    max_d
}

/// Estimates decimal digit width required by `expr`.
///
/// # Arguments
///
/// * `expr` - Expression tree.
/// * `ctx` - Lowering context.
fn estimate_expr_digits(expr: &HirExpr, ctx: &LowerCtx<'_>) -> u8 {
    match expr {
        HirExpr::Place(p) => extract_type_digits_scale(&p.effective_ty).0,
        HirExpr::Const {
            value: HirConstValue::Decimal { text, .. },
            ..
        } => {
            let s = ctx.interner.resolve_original(*text).unwrap_or("0");
            u8::try_from(s.bytes().filter(u8::is_ascii_digit).count()).unwrap_or(9)
        }
        HirExpr::Neg(inner) => estimate_expr_digits(inner, ctx),
        HirExpr::Binary { op, lhs, rhs, .. } => {
            let dl = estimate_expr_digits(lhs, ctx);
            let dr = estimate_expr_digits(rhs, ctx);
            if *op == HirBinOp::Mul {
                dl.saturating_add(dr).min(38)
            } else {
                dl.max(dr)
            }
        }
        _ => 9,
    }
}

/// Classifies the top-level operator of `expr` into `"add"`, `"sub"`, `"mul"`, `"div"`, or `"compute"`.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
const fn classify_arith_expr_op(expr: &HirExpr) -> &'static str {
    match expr {
        HirExpr::Binary {
            op: HirBinOp::Add, ..
        } => "add",
        HirExpr::Binary {
            op: HirBinOp::Sub, ..
        } => "sub",
        HirExpr::Binary {
            op: HirBinOp::Mul, ..
        } => "mul",
        HirExpr::Binary {
            op: HirBinOp::Div, ..
        } => "div",
        _ => "compute",
    }
}

/// Detects whether `expr` divides by a power of 10 (`10^k`, `1 <= k <= 18`) or rescales fractional digits.
///
/// # Arguments
///
/// * `expr` - Arithmetic [`HirExpr`].
/// * `targets` - Arithmetic receiving targets.
/// * `interner` - [`SymbolInterner`].
fn detect_pow10_divisor(
    expr: &HirExpr,
    targets: &[IrArithTarget],
    interner: &SymbolInterner,
) -> Option<u8> {
    if let HirExpr::Binary {
        op: HirBinOp::Div,
        rhs,
        ..
    } = expr
        && let Some(k) = detect_const_pow10(rhs, interner)
    {
        return Some(k);
    }
    targets.iter().find_map(|t| {
        if t.scale > 0 && t.rounding != HirRounding::Truncate {
            u8::try_from(t.scale)
                .ok()
                .filter(|&k| (1..=18).contains(&k))
        } else {
            None
        }
    })
}

/// Checks if `expr` is a positive integer constant equal to $10^k$ (`1 <= k <= 18`), returning `Some(k)`.
///
/// # Arguments
///
/// * `expr` - Candidate divisor [`HirExpr`].
/// * `interner` - [`SymbolInterner`].
fn detect_const_pow10(expr: &HirExpr, interner: &SymbolInterner) -> Option<u8> {
    let HirExpr::Const {
        value: HirConstValue::Decimal { text, scale, sign },
        ..
    } = expr
    else {
        return None;
    };
    if scale.get() != 0 {
        return None;
    }
    let val = parse_hir_const_decimal(*text, *scale, *sign, interner)
        .mantissa()
        .to_i128()
        .unwrap_or(0);
    if val < 10 {
        return None;
    }
    let mut cur = val;
    let mut k = 0_u8;
    while cur > 1 && cur % 10 == 0 {
        cur /= 10;
        k += 1;
    }
    (cur == 1 && (1..=18).contains(&k)).then_some(k)
}

/// Extracts `Some(DataItemId)` when `expr` is a direct unsubscripted, non-refmodded [`HirExpr::Place`].
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
fn extract_simple_place_id(expr: &HirExpr) -> Option<DataItemId> {
    let HirExpr::Place(pl) = expr else {
        return None;
    };
    (pl.subscripts.is_empty() && pl.refmod.is_none()).then_some(pl.item)
}

/// Extracts constant display text when `expr` is a compile-time literal.
///
/// # Arguments
///
/// * `expr` - `DISPLAY` operand [`HirExpr`].
/// * `interner` - [`SymbolInterner`].
fn extract_const_display_str(expr: &HirExpr, interner: &SymbolInterner) -> Option<String> {
    let HirExpr::Const { value, .. } = expr else {
        return None;
    };
    match value {
        HirConstValue::Bytes(b) | HirConstValue::Utf8Bytes(b) => {
            Some(String::from_utf8_lossy(b).into_owned())
        }
        HirConstValue::Decimal { text, scale, sign } => {
            Some(parse_hir_const_decimal(*text, *scale, *sign, interner).to_string())
        }
        HirConstValue::Figurative(HirFigurative::Space) => Some(String::from(" ")),
        HirConstValue::Figurative(HirFigurative::Zero) => Some(String::from("0")),
        HirConstValue::Figurative(HirFigurative::Quote) => Some(String::from("\"")),
        _ => None,
    }
}

/// Classifies non-core HIR statements into `(mlir_op, rt_symbol, detail, span)` tuples.
///
/// # Arguments
///
/// * `stmt` - Fallback [`HirStmt`].
/// * `ctx` - Lowering context.
fn classify_other_stmt(
    stmt: &HirStmt,
    ctx: &LowerCtx<'_>,
) -> (&'static str, &'static str, String, SourceSpan) {
    match stmt {
        HirStmt::Initialize { targets, span, .. } => (
            "cobol.init",
            "__coblang_rt_init",
            format!("targets={}", targets.len()),
            *span,
        ),
        HirStmt::Jump { targets, span, .. } => (
            "cobol.goto",
            "__coblang_rt_goto",
            format!("targets={}", targets.len()),
            *span,
        ),
        HirStmt::FlowExit { kind, span } => (
            "cobol.flow_exit",
            "__coblang_rt_flow_exit",
            format!("{kind:?}"),
            *span,
        ),
        HirStmt::SortTable(spec) => (
            "cobol.sort_merge",
            "__coblang_rt_sort_table",
            format!("keys={}", spec.keys.len()),
            spec.span,
        ),
        _ => (
            "cobol.rt_dispatch",
            "__coblang_rt_dispatch",
            String::from("extended_stmt"),
            ctx.prog.span,
        ),
    }
}

/// Returns the [`IrSourceLoc`] carried by `op`.
///
/// # Arguments
///
/// * `op` - Lowered [`IrOp`].
const fn op_loc(op: &IrOp) -> &IrSourceLoc {
    match op {
        IrOp::Move(mv) => &mv.loc,
        IrOp::Arith(arith) => &arith.loc,
        IrOp::StringManip(sm) => &sm.loc,
        IrOp::JsonGenerate(jg) => &jg.loc,
        IrOp::If { loc, .. }
        | IrOp::Loop { loc, .. }
        | IrOp::Perform { loc, .. }
        | IrOp::Display { loc, .. }
        | IrOp::Return { loc, .. }
        | IrOp::RuntimeDispatch { loc, .. } => loc,
    }
}

/// Formats `loc("<file>":<line>:<col>)` for MLIR operations.
///
/// # Arguments
///
/// * `loc` - Source location metadata.
fn format_mlir_loc(loc: &IrSourceLoc) -> String {
    format!(
        "loc(\"{}\":{}:{})",
        escape_mlir_str(&loc.file),
        loc.line.get(),
        loc.column.get()
    )
}

/// Escapes `\` and `"` plus ASCII control characters for MLIR/LLVM quoted string attributes.
///
/// # Arguments
///
/// * `raw` - Raw string slice.
fn escape_mlir_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ignored = write!(out, "\\{:02X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// Formats up to `max_bytes` of `bytes` as uppercase hexadecimal (`"F0F1..."`).
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
/// * `max_bytes` - Maximum byte prefix to render.
#[must_use]
pub fn format_hex_preview(bytes: &[u8], max_bytes: usize) -> String {
    let slice = bytes.get(..bytes.len().min(max_bytes)).unwrap_or(bytes);
    let mut out = String::with_capacity(slice.len() * 2 + 3);
    for &b in slice {
        let _ignored = write!(out, "{b:02X}");
    }
    if bytes.len() > max_bytes {
        out.push_str("...");
    }
    out
}

/// Formats `bytes` as an LLVM IR `c"..."` byte-array literal.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
fn format_llvm_byte_string(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\' {
            out.push(char::from(b));
        } else {
            let _ignored = write!(out, "\\{b:02X}");
        }
    }
    out
}

/// Formats `bytes` as a `.wat` `(data ...)` escaped byte string.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
fn format_wat_byte_string(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\' {
            out.push(char::from(b));
        } else {
            let _ignored = write!(out, "\\{b:02x}");
        }
    }
    out
}

/// Formats up to `max_bytes` of `bytes` as comma-separated decimal integers for `.byte` directives.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
/// * `max_bytes` - Maximum count of bytes emitted inline.
fn format_csv_bytes(bytes: &[u8], max_bytes: usize) -> String {
    let slice = bytes.get(..bytes.len().min(max_bytes)).unwrap_or(bytes);
    let parts: Vec<String> = slice.iter().map(u8::to_string).collect();
    parts.join(", ")
}

/// Packs up to the first 8 bytes of `bytes` into a little-endian `u64` immediate.
///
/// # Arguments
///
/// * `bytes` - Folded constant storage bytes.
fn pack_first_u64_le(bytes: &[u8]) -> u64 {
    let mut arr = [0_u8; 8];
    for (dst, &src) in arr.iter_mut().zip(bytes.iter()) {
        *dst = src;
    }
    u64::from_le_bytes(arr)
}

/// Formats comma-separated arithmetic target labels.
///
/// # Arguments
///
/// * `targets` - Slice of [`IrArithTarget`] descriptors.
fn format_target_list(targets: &[IrArithTarget]) -> String {
    let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
    names.join(", ")
}

/// Returns the MLIR `arith.*` mnemonic for a promoted `FastDecimal` integer operation.
///
/// # Arguments
///
/// * `op_kind` - Arithmetic operation kind tag.
fn mlir_fast_arith_mnemonic(op_kind: &str) -> &'static str {
    match op_kind {
        "sub" => "arith.subi",
        "mul" => "arith.muli",
        "div" | "div_rem" => "arith.divsi",
        _ => "arith.addi",
    }
}

/// Returns the LLVM IR integer instruction mnemonic for a promoted `FastDecimal` operation.
///
/// # Arguments
///
/// * `op_kind` - Arithmetic operation kind tag.
fn llvm_fast_arith_mnemonic(op_kind: &str) -> &'static str {
    match op_kind {
        "sub" => "sub",
        "mul" => "mul",
        "div" | "div_rem" => "sdiv",
        _ => "add",
    }
}

/// Returns the canonical lowercase string for a [`HirRounding`] mode.
///
/// # Arguments
///
/// * `rnd` - COBOL [`HirRounding`] mode.
const fn rounding_label(rnd: HirRounding) -> &'static str {
    match rnd {
        HirRounding::Truncate => "truncate",
        HirRounding::NearestAwayFromZero => "nearest_away_from_zero",
        HirRounding::NearestEven => "nearest_even",
        HirRounding::NearestTowardZero => "nearest_toward_zero",
        HirRounding::Prohibited => "prohibited",
        HirRounding::TowardGreater => "toward_greater",
        HirRounding::TowardLesser => "toward_lesser",
        HirRounding::AwayFromZero => "away_from_zero",
    }
}

/// Appends an unsigned 32-bit LEB128 integer to `out`.
///
/// # Arguments
///
/// * `out` - Destination WebAssembly byte buffer.
/// * `val` - Unsigned 32-bit integer to encode.
fn push_uleb32(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut byte = u8::try_from(val & 0x7F).unwrap_or(0);
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

/// Appends a signed 32-bit LEB128 integer (`i32.const` operand) to `out`.
///
/// # Arguments
///
/// * `out` - Destination WebAssembly byte buffer.
/// * `val` - Signed 32-bit integer to encode.
fn push_sleb32(out: &mut Vec<u8>, mut val: i32) {
    loop {
        let byte = u8::try_from(val & 0x7F).unwrap_or(0);
        val >>= 7;
        let sign_bit = (byte & 0x40) != 0;
        let done = (val == 0 && !sign_bit) || (val == -1 && sign_bit);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

/// Appends a length-prefixed UTF-8 WebAssembly name to `out`.
///
/// # Arguments
///
/// * `out` - Destination WebAssembly byte buffer.
/// * `name` - UTF-8 identifier string.
fn push_wasm_name(out: &mut Vec<u8>, name: &str) {
    push_uleb32(out, u32::try_from(name.len()).unwrap_or(0));
    out.extend_from_slice(name.as_bytes());
}

/// Appends a length-prefixed WebAssembly `Code` function body entry to `code_sec`.
///
/// # Arguments
///
/// * `code_sec` - Destination `Code` section buffer.
/// * `body` - Encoded locals + bytecode ending in `0x0B`.
fn push_wasm_func_body(code_sec: &mut Vec<u8>, body: &[u8]) {
    push_uleb32(code_sec, u32::try_from(body.len()).unwrap_or(0));
    code_sec.extend_from_slice(body);
}

/// Appends a complete `(section_id, uleb32_len, payload)` WebAssembly section to `wasm`.
///
/// # Arguments
///
/// * `wasm` - Destination `.wasm` module buffer.
/// * `section_id` - Core WebAssembly section ID (`0..=12`).
/// * `payload` - Raw section payload bytes.
fn push_wasm_section(wasm: &mut Vec<u8>, section_id: u8, payload: &[u8]) {
    wasm.push(section_id);
    push_uleb32(wasm, u32::try_from(payload.len()).unwrap_or(0));
    wasm.extend_from_slice(payload);
}
