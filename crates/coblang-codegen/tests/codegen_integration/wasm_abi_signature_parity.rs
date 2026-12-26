//! Integration tests for `wasm_abi_signature_parity` (wasm abi signature parity).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use coblang_codegen::{emit_llvm_ir_text, emit_target_assembly, translate_to_llvm_module};
use coblang_common::{
    CoblangError, Dialect, LlvmToolchainVersion, OptimizationLevel, PointerByteWidth, Result,
    SourceFormat,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_mlir::lower_to_llvm::{
    build_global_ctors_attrs, decode_mangled_cobol_prog_suffix, decode_upper_hex_nibble,
};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir_for_target, lower_hir_to_cobol_mlir,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Normalized C-ABI parameter or return type class extracted from `coblang-rt-abi` Rust FFI definitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RustAbiTypeClass {
    /// 8-bit integer (`i8` / `u8`).
    I8,
    /// 32-bit integer (`i32` / `u32` / `c_int`).
    I32,
    /// 64-bit integer (`i64` / `u64`).
    I64,
    /// Pointer-sized integer (`usize` / `isize`, `i32` on `wasm32`, `i64` on `wasm64`).
    Usize,
    /// Raw pointer or nullable `extern "C" fn` pointer (`ptr` in LLVM IR, `i32`/`i64` in WASM `.functype`).
    Ptr,
}

impl RustAbiTypeClass {
    /// Returns the expected textual LLVM IR type token for `ptr_width`.
    ///
    /// # Arguments
    ///
    /// * `ptr_width` - Target [`PointerByteWidth`].
    #[must_use]
    const fn expected_llvm_ir_token(self, ptr_width: PointerByteWidth) -> &'static str {
        match self {
            Self::I8 => "i8",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::Usize => match ptr_width {
                PointerByteWidth::Bytes4 => "i32",
                PointerByteWidth::Bytes8 => "i64",
            },
            Self::Ptr => "ptr",
        }
    }

    /// Returns the expected WebAssembly `.functype` value-type token for `ptr_width`.
    ///
    /// # Arguments
    ///
    /// * `ptr_width` - Target [`PointerByteWidth`].
    #[must_use]
    const fn expected_wasm_valtype(self, ptr_width: PointerByteWidth) -> &'static str {
        match self {
            Self::I8 | Self::I32 => "i32",
            Self::I64 => "i64",
            Self::Usize | Self::Ptr => match ptr_width {
                PointerByteWidth::Bytes4 => "i32",
                PointerByteWidth::Bytes8 => "i64",
            },
        }
    }
}

/// Extracted `(params, optional_return)` C-ABI signature from `crates/coblang-rt-abi/src/*.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RustExternSignature {
    /// Ordered parameter type classes.
    params: Vec<RustAbiTypeClass>,
    /// Optional scalar/pointer return type class (`None` for `()`).
    ret: Option<RustAbiTypeClass>,
}

/// Classifies a single Rust FFI type string from `coblang-rt-abi` into a [`RustAbiTypeClass`].
///
/// # Arguments
///
/// * `raw_ty` - Trimmed Rust parameter or return type token.
/// * `symbol` - Enclosing symbol name for diagnostic reporting.
///
/// # Errors
///
/// Returns `CoblangError::WasmAbiSignatureMismatch` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn classify_rust_ffi_type(raw_ty: &str, symbol: &str) -> Result<RustAbiTypeClass> {
    let norm = raw_ty.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm.starts_with('*') || norm.starts_with("Option<") {
        return Ok(RustAbiTypeClass::Ptr);
    }
    match norm.as_str() {
        "i8" | "u8" | "c_char" | "c_uchar" => Ok(RustAbiTypeClass::I8),
        "i32" | "u32" | "c_int" | "c_uint" => Ok(RustAbiTypeClass::I32),
        "i64" | "u64" => Ok(RustAbiTypeClass::I64),
        "usize" | "isize" | "c_long" | "c_ulong" => Ok(RustAbiTypeClass::Usize),
        other => Err(CoblangError::WasmAbiSignatureMismatch {
            symbol: String::from(symbol),
            expected_sig: String::from("FFI-safe scalar or pointer"),
            found_sig: String::from(other),
        }),
    }
}

/// Recursively collects all `.rs` source file paths under `dir`.
///
/// # Arguments
///
/// * `dir` - Directory tree to walk.
/// * `out` - Destination buffer of `.rs` file paths.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] if reading a directory fails.
fn collect_rs_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_rs_files_recursive(&p, out)?;
        } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(p);
        }
    }
    Ok(())
}

/// Scans all `.rs` source files in `rt_abi_src_dir` and extracts every `pub [unsafe] extern "C" fn` signature.
///
/// # Arguments
///
/// * `rt_abi_src_dir` - Path to `crates/coblang-rt-abi/src`.
///
/// # Errors
///
/// Returns `CoblangError::WasmAbiSignatureMismatch` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn collect_rt_abi_extern_signatures(
    rt_abi_src_dir: &Path,
) -> Result<BTreeMap<String, RustExternSignature>> {
    let mut out = BTreeMap::new();
    let mut paths: Vec<PathBuf> = Vec::new();
    collect_rs_files_recursive(rt_abi_src_dir, &mut paths)?;
    paths.sort();

    for path in paths {
        let content = fs::read_to_string(&path)?;
        let mut rest = content.as_str();
        while let Some(pos) = rest.find("extern \"C\" fn ") {
            let after_kw = rest.get((pos + "extern \"C\" fn ".len())..).unwrap_or("");
            let Some(open_paren) = after_kw.find('(') else {
                break;
            };
            let fn_name = after_kw.get(..open_paren).unwrap_or("").trim();
            let after_open = after_kw.get((open_paren + 1)..).unwrap_or("");
            let Some(close_paren) = find_matching_close_paren(after_open) else {
                break;
            };
            let params_str = after_open.get(..close_paren).unwrap_or("");
            let after_params = after_open.get((close_paren + 1)..).unwrap_or("");
            let Some(open_brace) = after_params.find('{') else {
                break;
            };
            let ret_clause = after_params.get(..open_brace).unwrap_or("").trim();

            if !fn_name.is_empty()
                && !matches!(fn_name, "__udivti3" | "__umodti3" | "__divti3" | "__modti3")
                && fn_name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                let mut params = Vec::new();
                for part in split_top_level_commas(params_str) {
                    let trimmed = part.trim();
                    if trimmed.is_empty() || trimmed == "..." {
                        continue;
                    }
                    if let Some((_, ty_part)) = trimmed.split_once(':') {
                        params.push(classify_rust_ffi_type(ty_part.trim(), fn_name)?);
                    }
                }
                let return_abi = if let Some(ret_ty) = ret_clause.strip_prefix("->") {
                    let rt = ret_ty.trim();
                    if rt == "()" || rt == "!" || rt.is_empty() {
                        None
                    } else if let Ok(cls) = classify_rust_ffi_type(rt, fn_name) {
                        Some(cls)
                    } else {
                        rest = after_params.get(open_brace..).unwrap_or("");
                        continue;
                    }
                } else {
                    None
                };
                out.insert(
                    String::from(fn_name),
                    RustExternSignature {
                        params,
                        ret: return_abi,
                    },
                );
            }
            rest = after_params.get(open_brace..).unwrap_or("");
        }
    }
    Ok(out)
}

/// Finds the byte index of the matching `')'` balancing nested parentheses.
///
/// # Arguments
///
/// * `s` - Substring beginning immediately after `'('`.
fn find_matching_close_paren(s: &str) -> Option<usize> {
    let mut depth = 1_u32;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

/// Splits `s` on commas at angle-bracket/parenthesis nesting depth `0`.
///
/// # Arguments
///
/// * `s` - Parameter list substring.
fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_u32;
    let mut start = 0_usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                if let Some(seg) = s.get(start..idx) {
                    parts.push(seg);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if let Some(tail) = s.get(start..) {
        parts.push(tail);
    }
    parts
}

/// Parses all `declare <ret> @<name>(<params>)` lines from LLVM IR text into `name -> (params, Option<ret>)`.
///
/// # Arguments
///
/// * `llvm_ir` - Textual LLVM IR emitted by `emit_llvm_ir_text`.
fn parse_llvm_ir_declarations(llvm_ir: &str) -> BTreeMap<String, (Vec<String>, Option<String>)> {
    let mut map = BTreeMap::new();
    for line in llvm_ir.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("declare ") else {
            continue;
        };
        let Some(at_pos) = rest.find('@') else {
            continue;
        };
        let ret_part = rest
            .get(..at_pos)
            .unwrap_or("")
            .split_whitespace()
            .last()
            .unwrap_or("void");
        let after_at = rest.get((at_pos + 1)..).unwrap_or("");
        let Some(open_p) = after_at.find('(') else {
            continue;
        };
        let sym = after_at.get(..open_p).unwrap_or("").trim();
        if sym.starts_with("llvm.") || sym == "__wasm_call_ctors" {
            continue;
        }
        let after_open = after_at.get((open_p + 1)..).unwrap_or("");
        let Some(close_p) = after_open.find(')') else {
            continue;
        };
        let raw_params = after_open.get(..close_p).unwrap_or("");
        let params: Vec<String> = raw_params
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| p.split_whitespace().next().unwrap_or(p).trim().to_owned())
            .collect();
        let return_ir = (ret_part != "void").then(|| String::from(ret_part));
        map.insert(String::from(sym), (params, return_ir));
    }
    map
}

/// Parses `.functype <sym> (<params>) -> (<rets>)` directives from WebAssembly target assembly text.
///
/// # Arguments
///
/// * `wasm_asm` - Textual WebAssembly assembly emitted by `emit_target_assembly`.
fn parse_wasm_asm_functypes(wasm_asm: &str) -> BTreeMap<String, (Vec<String>, Option<String>)> {
    let mut out = BTreeMap::new();
    for line in wasm_asm.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(".functype") else {
            continue;
        };
        let rest = rest.trim();
        let Some(open_p) = rest.find('(') else {
            continue;
        };
        let sym = rest.get(..open_p).unwrap_or("").trim();
        let after_open = rest.get((open_p + 1)..).unwrap_or("");
        let Some((params_raw, arrow_rest)) = after_open.split_once(") -> (") else {
            continue;
        };
        let rets_raw = arrow_rest.trim_end_matches(')').trim();
        let params: Vec<String> = params_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let return_wasm = (!rets_raw.is_empty()).then(|| String::from(rets_raw));
        out.insert(String::from(sym), (params, return_wasm));
    }
    out
}

/// Compiles a multi-feature COBOL program (`CALL`, `DISPLAY`, `TRIM`, `POINTER`, `STOP RUN`) for `triple`
/// and verifies 100% of its emitted runtime declarations against `rt_sigs`.
///
/// # Arguments
///
/// * `triple` - Target WebAssembly triple (`wasm32-wasip1`, `wasm32-unknown-unknown`, or `wasm64-unknown-unknown`).
/// * `rt_sigs` - Ground-truth `coblang-rt-abi` FFI signature table.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_preprocessed_unit`, `lower_compilation_group` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_target_abi_parity(
    triple: &str,
    rt_sigs: &BTreeMap<String, RustExternSignature>,
) -> Result<()> {
    let src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. ABI-MAIN.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 WS-PTR USAGE POINTER VALUE NULL.\n",
        "01 WS-SUB PIC X(12) VALUE \"ABI-SUB\".\n",
        "01 WS-MSG PIC X(16) VALUE \"  HELLO WASM  \".\n",
        "PROCEDURE DIVISION.\n",
        "    SET WS-PTR TO ADDRESS OF WS-MSG.\n",
        "    DISPLAY FUNCTION TRIM(WS-MSG).\n",
        "    CALL WS-SUB USING WS-MSG.\n",
        "    STOP RUN.\n",
        "END PROGRAM ABI-MAIN.\n",
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. ABI-SUB.\n",
        "DATA DIVISION.\n",
        "LINKAGE SECTION.\n",
        "01 LK-MSG PIC X(16).\n",
        "PROCEDURE DIVISION USING LK-MSG.\n",
        "    GOBACK.\n",
        "END PROGRAM ABI-SUB.\n",
    );

    let ptr_width = PointerByteWidth::from_target_triple(triple);
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.apply_target_triple(triple);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file("abi.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(hir.0.pointer_width, ptr_width);

    let mlir_ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&mlir_ctx, &hir, &sm, &interner)?;
    let lowered = lower_cobol_to_llvm_mlir_for_target(
        &mlir_ctx,
        &verified,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
        Some(triple),
    )?;
    let llvm_mod = translate_to_llvm_module(&lowered)?;
    let ir_text = emit_llvm_ir_text(&llvm_mod);
    assert!(
        ir_text.contains("@llvm.global_ctors"),
        "missing @llvm.global_ctors in {triple} LLVM IR"
    );
    assert!(
        ir_text.contains("@__coblang_register_tu"),
        "missing @__coblang_register_tu constructor in {triple} LLVM IR"
    );

    let ir_decls = parse_llvm_ir_declarations(&ir_text);
    assert!(
        ir_decls.len() >= 180,
        "expected >= 180 runtime declarations, found {}",
        ir_decls.len()
    );
    if triple.starts_with("wasm") {
        assert!(!ir_decls.contains_key("exit"));
        assert!(ir_decls.contains_key("posix_exit"));
    } else {
        assert!(ir_decls.contains_key("exit"));
    }

    cross_check_ir_and_wasm_functypes(
        ptr_width,
        &ir_decls,
        &emit_target_assembly(&llvm_mod, triple, OptimizationLevel::O0)?,
        rt_sigs,
    )
}

/// Cross-checks parsed LLVM IR declarations and WebAssembly `.functype` directives against `rt_sigs`.
///
/// # Arguments
///
/// * `ptr_width` - Target pointer byte width (`Bytes4` or `Bytes8`).
/// * `ir_decls` - Parsed LLVM IR `declare` signature table.
/// * `wasm_asm` - Emitted WebAssembly assembly text.
/// * `rt_sigs` - Ground-truth `coblang-rt-abi` FFI signature table.
///
/// # Errors
///
/// Returns `CoblangError::WasmAbiSignatureMismatch` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn cross_check_ir_and_wasm_functypes(
    ptr_width: PointerByteWidth,
    ir_decls: &BTreeMap<String, (Vec<String>, Option<String>)>,
    wasm_asm: &str,
    rt_sigs: &BTreeMap<String, RustExternSignature>,
) -> Result<()> {
    for (sym, (ir_params, ir_ret)) in ir_decls {
        if sym == "exit" {
            assert_eq!(ir_params, &vec![String::from("i32")]);
            assert_eq!(ir_ret, &None);
            continue;
        }
        let Some(rust_sig) = rt_sigs.get(sym) else {
            return Err(CoblangError::WasmAbiSignatureMismatch {
                symbol: sym.clone(),
                expected_sig: String::from("present in crates/coblang-rt-abi/src"),
                found_sig: String::from("<missing>"),
            });
        };
        let expected_ir_params: Vec<String> = rust_sig
            .params
            .iter()
            .map(|c| String::from(c.expected_llvm_ir_token(ptr_width)))
            .collect();
        let expected_ir_ret = rust_sig
            .ret
            .map(|c| String::from(c.expected_llvm_ir_token(ptr_width)));
        if ir_params != &expected_ir_params || ir_ret != &expected_ir_ret {
            return Err(CoblangError::WasmAbiSignatureMismatch {
                symbol: sym.clone(),
                expected_sig: format!("{expected_ir_params:?} -> {expected_ir_ret:?}"),
                found_sig: format!("{ir_params:?} -> {ir_ret:?}"),
            });
        }
    }

    let functypes = parse_wasm_asm_functypes(wasm_asm);
    for (sym, (w_params, w_ret)) in &functypes {
        if let Some(rust_sig) = rt_sigs.get(sym) {
            let exp_w_params: Vec<String> = rust_sig
                .params
                .iter()
                .map(|c| String::from(c.expected_wasm_valtype(ptr_width)))
                .collect();
            let exp_w_ret = rust_sig
                .ret
                .map(|c| String::from(c.expected_wasm_valtype(ptr_width)));
            assert_eq!(w_params, &exp_w_params, "WASM .functype mismatch on {sym}");
            assert_eq!(w_ret, &exp_w_ret, "WASM .functype return mismatch on {sym}");
        }
    }
    Ok(())
}

/// Cross-checks all 182 MLIR-emitted runtime declarations against `coblang-rt-abi` across `wasm32` and `wasm64`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_abi_declarations_match_rt_abi_across_wasm32_and_wasm64() -> Result<()> {
    let rt_abi_src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("coblang-rt-abi")
        .join("src");
    let rt_sigs = collect_rt_abi_extern_signatures(&rt_abi_src)?;
    assert!(rt_sigs.contains_key("coblang_rt_register_static_entry"));
    assert!(rt_sigs.contains_key("coblang_rt_unstring_byte_fast"));
    assert!(rt_sigs.contains_key("coblang_rt_get_call_param"));
    assert!(rt_sigs.contains_key("coblang_rt_edit_i128_fast"));

    for triple in [
        "wasm32-wasip1",
        "wasm32-unknown-unknown",
        "wasm64-unknown-unknown",
    ] {
        verify_target_abi_parity(triple, &rt_sigs)?;
    }
    Ok(())
}

/// Exercises `decode_upper_hex_nibble`, `decode_mangled_cobol_prog_suffix`, and `build_global_ctors_attrs` (`V20` & `V23`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn mangled_prog_decoder_and_dual_llvm_global_ctors_attrs() -> Result<()> {
    assert_eq!(decode_upper_hex_nibble(b'0'), Some(0));
    assert_eq!(decode_upper_hex_nibble(b'9'), Some(9));
    assert_eq!(decode_upper_hex_nibble(b'A'), Some(10));
    assert_eq!(decode_upper_hex_nibble(b'F'), Some(15));
    assert_eq!(decode_upper_hex_nibble(b'g'), None);

    assert_eq!(decode_mangled_cobol_prog_suffix(""), None);
    assert_eq!(
        decode_mangled_cobol_prog_suffix("SUB_2D_1"),
        Some(String::from("SUB-1"))
    );
    assert_eq!(decode_mangled_cobol_prog_suffix("SUB_u1"), None);
    assert_eq!(decode_mangled_cobol_prog_suffix("SUB_2"), None);
    assert_eq!(decode_mangled_cobol_prog_suffix("SUB_2G_"), None);
    assert_eq!(decode_mangled_cobol_prog_suffix("SUB_2DX"), None);

    let ctx = CobolMlirContext::new();
    let attrs_v20 = build_global_ctors_attrs(
        ctx.raw(),
        "__coblang_register_tu",
        LlvmToolchainVersion::V20,
    );
    assert_eq!(attrs_v20.len(), 2);
    let attrs_v23 = build_global_ctors_attrs(
        ctx.raw(),
        "__coblang_register_tu",
        LlvmToolchainVersion::V23,
    );
    assert_eq!(attrs_v23.len(), 3);
    core::hint::black_box(Ok(()))
}
