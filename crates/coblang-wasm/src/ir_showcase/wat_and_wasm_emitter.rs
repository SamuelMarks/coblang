//! Cohesive `wat_and_wasm_emitter` submodule for `ir_showcase`.

use super::native_asm_printer::{
    format_csv_bytes, initialize_elementary_default, op_loc, pack_first_u64_le, push_sleb32,
    push_uleb32, push_wasm_func_body, push_wasm_name, push_wasm_section, resolve_ir_loc,
};
use super::{
    FieldSlabEntry, IrArithOp, IrLineRange, IrOp, IrSourceLoc, LineCorrelation, ProgramSlabPlan,
    RootSlabMap, ShowcaseIrProgram, SlabSectionKind, TrackedTextBuilder, WASM_WS_BASE_OFFSET,
    X86AsmSyntax, apply_const_initializer, describe_hir_type, make_move_desc,
    split_data_and_bss_tail,
};
use coblang_common::{DataItemId, LevelNumber, LineNumber, PointerByteWidth};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{HirDataItem, HirProgram, HirReturnMode, HirStorageSection};
use std::collections::{BTreeMap, BTreeSet};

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
pub(super) fn encode_executable_wasm_binary(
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
pub(super) fn encode_wasm_declaration_sections(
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
pub(super) fn encode_wasm_code_section(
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

/// Emits `x86_64` System V AMD64 assembly (in `Intel` or `AT&T` syntax) with exact line correlations.
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `syntax` - [`X86AsmSyntax::Intel`] or [`X86AsmSyntax::Att`].
pub(super) fn emit_x86_64_showcase(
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
pub(super) fn emit_x86_prologue(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    syntax: X86AsmSyntax,
) {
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
pub(super) fn emit_x86_epilogue(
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
pub(super) fn emit_x86_ops(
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
pub(super) fn emit_x86_move_op(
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
pub(super) fn emit_x86_arith_op(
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
pub(super) fn emit_aarch64_showcase(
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
pub(super) fn emit_aarch64_ops(
    tb: &mut TrackedTextBuilder,
    ops: &[IrOp],
    stem: &str,
    lbl: &mut u32,
) {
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
pub(super) fn emit_aarch64_move_op(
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
pub(super) fn emit_aarch64_arith_op(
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

/// Merges per-stage `LineNumber -> IrLineRange` maps into a sorted [`Vec<LineCorrelation>`].
///
/// # Arguments
///
/// * `mlir` - MLIR line range map.
/// * `llvm` - LLVM IR line range map.
/// * `asm` - Assembly line range map.
pub(super) fn merge_line_correlations(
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
pub(super) const fn is_non_storage_level(item: &HirDataItem) -> bool {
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
pub(super) const fn classify_item_slab(section: HirStorageSection) -> SlabSectionKind {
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

/// Computes `(root_bases, working_len, local_len, linkage_len)` for all root storage items in `prog`.
///
/// # Arguments
///
/// * `prog` - Owning [`HirProgram`].
pub(super) fn allocate_root_slab_bases(prog: &HirProgram) -> (RootSlabMap, usize, usize, usize) {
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

/// Target pointer width and source/symbol lookup tables for slab field initialization.
#[derive(Clone, Copy)]
pub(super) struct SlabFieldBuildEnv<'a> {
    /// Active target [`PointerByteWidth`].
    pub(super) ptr_width: PointerByteWidth,
    /// [`SourceMap`] resolving spans.
    pub(super) source_map: &'a SourceMap,
    /// [`SymbolInterner`] resolving identifiers and literals.
    pub(super) interner: &'a SymbolInterner,
    /// Fallback filename string.
    pub(super) fallback_file: &'a str,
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
/// * `env` - Target pointer width, source map, and symbol interner.
pub(super) fn build_and_init_field_entry(
    prog: &HirProgram,
    item: &HirDataItem,
    slab: SlabSectionKind,
    root_base: usize,
    target_slab: &mut [u8],
    env: SlabFieldBuildEnv<'_>,
) -> FieldSlabEntry {
    let SlabFieldBuildEnv {
        ptr_width,
        source_map,
        interner,
        fallback_file,
    } = env;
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
pub(super) fn find_root_item_id(prog: &HirProgram, item: &HirDataItem) -> DataItemId {
    let mut cur = item;
    while let Some(next) = cur
        .parent
        .and_then(|pid| prog.data_items.iter().find(|d| d.id == pid))
    {
        cur = next;
    }
    cur.id
}
