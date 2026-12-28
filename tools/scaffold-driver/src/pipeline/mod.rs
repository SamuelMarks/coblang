//! Incremental compiler pipeline execution for `coblang` (`-E` preprocessor & `-t`/`-T` listings).

/// Submodule `cli_flags` of `pipeline`.
mod cli_flags;

/// Submodule `cobcrun_loader` of `pipeline`.
mod cobcrun_loader;

/// Submodule `cobcrun_loader_part2` of `pipeline`.
mod cobcrun_loader_part2;

/// Submodule `compile_units` of `pipeline`.
mod compile_units;

/// Submodule `native_link_and_shims` of `pipeline`.
mod native_link_and_shims;

/// Submodule `preprocess_and_listing` of `pipeline`.
mod preprocess_and_listing;

/// Submodule `wasm_sysroot_and_link` of `pipeline`.
mod wasm_sysroot_and_link;

use crate::ParsedDriverInvocation;

use coblang_common::LtoMode;

use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};

use coblang_hir::ResolvedHirModule;

use coblang_pp::{CdfValue, DebugLinePolicy, ListingOptions, PreprocessConfig};

use std::path::{Path, PathBuf};

pub use self::cli_flags::{
    execute_compiler_driver, execute_compiler_driver_typed,
    execute_compiler_driver_typed_with_stdin, execute_compiler_driver_with_stdin,
};

pub use self::cobcrun_loader::execute_cobcrun_driver;

pub use self::compile_units::{
    is_prebuilt_link_input, resolve_unix_cross_cc, resolve_wasi_c_sysroot_with_headers,
    resolve_wasi_c_sysroot_with_headers_from, resolve_wasm_companion_clang_bin,
    synthesize_wasm_c_companion_registration_tail,
};

pub use self::native_link_and_shims::{
    build_wasm_exported_symbols, prepend_dir_to_search_path, resolve_runtime_link_strategy,
};

pub use self::preprocess_and_listing::read_bounded_source_bytes;

pub use self::wasm_sysroot_and_link::{
    build_msvc_cl_companion_args, format_portable_ctor_shim_c_source,
    wrap_command_with_runner_wrapper,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';

/// Horizontal tab character (`0x09`).
const TAB: char = '\u{0009}';

/// Backslash character (`0x5C`).
const BS: char = '\u{005c}';

/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';

/// Sentinel header written to intermediate `.c` files emitted by `cobc -C`.
const C_INTERMEDIATE_HEADER: &str = "/* COBLANG_C_INTERMEDIATE */";

/// Outcome of validating input paths and reading optional `stdin` bytes.
enum ValidatedInputOutcome {
    /// Input validation failed (diagnostic already written to `stderr`).
    ValidationFailed,
    /// All input paths validated; holds `Some(bytes)` if `stdin` (`-`) was read.
    Ready(Option<Vec<u8>>),
}

/// Active `-t` / `-T` listing file destination and options.
struct ListingRequest {
    /// Destination path relative to `cwd`.
    path: PathBuf,
    /// Listing formatting options.
    options: ListingOptions,
}

/// Resolved dialect, warning, listing, `-D`, debug-line, and `EXEC` precompiler configurations for a driver run.
struct ResolvedDriverConfigs {
    /// Active dialect configuration.
    dialect_cfg: DialectConfig,
    /// Active warning policy.
    warning_policy: WarningPolicy,
    /// Optional `-t` / `-T` listing request.
    listing_req: Option<ListingRequest>,
    /// Pre-populated `-D` CDF definitions.
    defines: Vec<(String, CdfValue)>,
    /// Policy governing column-7 `'D'` lines.
    debug_policy: DebugLinePolicy,
    /// Clean-room `EXEC SQL` precompiler backend (`-fexec-sql=`).
    sql_backend: coblang_pp::exec_block::ExecSqlBackend,
    /// Clean-room `EXEC CICS` precompiler backend (`-fexec-cics=`).
    cics_backend: coblang_pp::exec_block::ExecCicsBackend,
}

/// Mutable references updated while folding `parsed.extra_flags` into [`ResolvedDriverConfigs`].
struct DriverFlagAccum<'a> {
    /// Dialect configuration accumulator.
    dialect_cfg: &'a mut DialectConfig,
    /// Warning policy accumulator.
    warning_policy: &'a mut WarningPolicy,
    /// Listing options accumulator.
    listing_opts: &'a mut ListingOptions,
    /// Optional listing destination path.
    listing_path: &'a mut Option<PathBuf>,
    /// CDF `-D` variable definitions.
    defines: &'a mut Vec<(String, CdfValue)>,
    /// Debug-line policy.
    debug_policy: &'a mut DebugLinePolicy,
    /// `EXEC SQL` precompiler backend accumulator.
    sql_backend: &'a mut coblang_pp::exec_block::ExecSqlBackend,
    /// `EXEC CICS` precompiler backend accumulator.
    cics_backend: &'a mut coblang_pp::exec_block::ExecCicsBackend,
}

/// Maximum bytes read from a single COBOL source input (`16 MiB`).
const MAX_DRIVER_SOURCE_BYTES: u32 = 16 * 1024 * 1024;

/// Maximum files tracked in a single driver [`SourceMap`] (`512`).
const MAX_DRIVER_FILES: u32 = 512;

/// Maximum preprocessor expansion frames tracked in a single driver [`SourceMap`] (`4_096`).
const MAX_DRIVER_EXPANSIONS: u32 = 4_096;

/// Maximum distinct symbols interned per compilation invocation (`250_000`).
const MAX_DRIVER_SYMBOLS: u32 = 250_000;

/// Mutable accumulators shared across single-unit `-fsyntax-only` analysis.
struct SyntaxOnlyAccum<'a> {
    /// Active preprocessor configuration.
    pp_cfg: &'a PreprocessConfig<'a>,
    /// Shared [`SourceMap`] across input units.
    source_map: &'a mut SourceMap,
    /// Shared [`SymbolInterner`] across input units.
    interner: &'a mut SymbolInterner,
    /// Shared [`DiagnosticSink`] across input units.
    sink: &'a mut DiagnosticSink,
    /// Optional `(file_path, eof_line)` recorded for an empty/comment-only input.
    empty_eof: &'a mut Option<(String, u32)>,
}

/// Ambient environment variables, working directory, and optional `stdin` bytes for `-fsyntax-only`.
#[derive(Debug, Clone, Copy)]
struct SyntaxOnlyEnv<'a> {
    /// Ambient `(KEY, VALUE)` environment overrides.
    env_vars: &'a [(String, String)],
    /// Working directory.
    cwd: &'a Path,
    /// Optional `stdin` buffer.
    stdin_buf: Option<&'a [u8]>,
}

/// Explicit `-x <lang>` and C-standard policy for companion `.c` / `.s` / `.asm` compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompanionCcLanguage {
    /// Companion C source (`.c`): defaults to `-std=gnu17` unless `-std=...` is supplied so
    /// legacy K&R unprototyped declarations (`extern int FOO();`) compile under GCC 15+ (C23 default).
    CSource,
    /// Portable assembly source (`.s`, `.S`) inferred from its filename suffix without `-std=`.
    AssemblyInferred,
    /// Force preprocessed assembly (`-x assembler-with-cpp`) for `.asm` inputs,
    /// which GCC otherwise treats as unused linker inputs under `-c`.
    AssemblerWithCpp,
}

/// Scalar argument marshaling class for a WebAssembly companion-C function parameter (`Phase G7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WasmCParamKind {
    /// 32-bit pointer, `int`, `long`, `short`, `char`, or `size_t` on `wasm32` (`__UINTPTR_TYPE__`).
    Word32,
    /// 64-bit integer (`long long`, `int64_t`, `uint64_t`, `cob_s64_t`, `cob_u64_t`).
    I64,
    /// 32-bit IEEE `float`.
    F32,
    /// 64-bit IEEE `double`.
    F64,
}

/// Return-value marshaling class for a WebAssembly companion-C function (`Phase G7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WasmCReturnKind {
    /// `void` return (`f(...); return 0;`).
    Void,
    /// Pointer return (`void *`, `char *`, etc.) zero-extended via `__UINTPTR_TYPE__`.
    Pointer,
    /// Signed or unsigned integer / scalar (`int`, `long`, `int64_t`, `size_t`) widened directly to `__INT64_TYPE__`.
    Scalar,
}

/// Resolved Unix C compiler / linker executable and target flags for native or cross-ISA compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedUnixCrossCc {
    /// Compiler or linker driver executable (`"cc"`, `clang`, or `COBLANG_TARGET_CC`).
    pub bin: PathBuf,
    /// Optional `--target=<triple>` value (set for `clang` cross builds; omitted for `*-gcc` cross drivers).
    pub clang_target: Option<String>,
    /// Effective [`LtoMode`] forwarded to the C compiler / linker (`Disabled` for `*-gcc` cross drivers).
    pub effective_lto: LtoMode,
}

/// C header and async-signal-safe `SIGTERM` / `COB_STACKTRACE` state declarations for `cobc -x` binaries.
const SIGTERM_SHIM_C_PREFIX: &str = include_str!("../sigterm_shim_prefix.c");

/// C implementation of async-signal-safe `SIGTERM` handler and `coblang_rt_m13_debug_prepare` frame tracker.
const SIGTERM_SHIM_C_CORE: &str = include_str!("../sigterm_shim_core.c");

/// Monotonic counter disambiguating temporary C constructor shim files across parallel threads.
static CTOR_SHIM_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether `-fimplicit-init` registration should be emitted into the portable constructor C shim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImplicitInitRegistration {
    /// Omit `coblang_rt_set_implicit_init(1)`.
    Disabled,
    /// Emit `coblang_rt_set_implicit_init(1)` in `__coblang_ctor_shim`.
    Enabled,
}

/// Frontend bundle returned for one successfully analyzed COBOL compilation unit.
struct FrontendUnitBundle {
    /// Populated source map.
    source_map: SourceMap,
    /// Populated symbol interner.
    interner: SymbolInterner,
    /// Typechecked HIR module.
    resolved_hir: ResolvedHirModule,
    /// Ordered copybooks included during preprocessing (for `-MD`).
    copybooks: Vec<String>,
    /// `(file_basename, line)` pairs for `CONTINUE AFTER` statements.
    continue_after_lines: Vec<(String, u32)>,
}

/// Shared driver, preprocessor, and ambient environment context for lowering a COBOL unit to HIR.
#[derive(Clone, Copy)]
struct FrontendLoweringEnv<'a> {
    /// Parsed driver CLI options.
    parsed: &'a ParsedDriverInvocation,
    /// Preprocessor configuration.
    pp_cfg: &'a PreprocessConfig<'a>,
    /// Resolved driver configs.
    configs: &'a ResolvedDriverConfigs,
    /// Ambient `(KEY, VALUE)` environment variables for `>>DEFINE ... AS PARAMETER`.
    env_vars: &'a [(String, String)],
    /// Working directory.
    cwd: &'a Path,
    /// Optional `stdin` bytes.
    stdin_buf: Option<&'a [u8]>,
}

/// Staged object files, temporary scratch `.o` paths, and exported WASM C-ABI symbols accumulated across `run_codegen_mode`.
#[derive(Default)]
struct LinkStagingState {
    /// Ordered linker object/archive inputs.
    link_objects: Vec<PathBuf>,
    /// Temporary `.o` paths removed after linking unless `-save-temps` is active.
    scratch_objects: Vec<PathBuf>,
    /// Defined user-facing C-ABI function symbols collected from translated LLVM modules for WASM reactor `--export`.
    wasm_c_exports: Vec<String>,
    /// Whether targeting `wasm{32,64}-unknown-unknown` (without `--emit-js-glue`) with `crt1-command.o` staged.
    has_freestanding_crt1_cmd: bool,
}

/// Per-unit working directory, source path, ordinal, and target triple context for `emit_or_stage_llvm_artifact`.
#[derive(Debug, Clone, Copy)]
struct LlvmArtifactUnitCtx<'a> {
    /// Working directory.
    cwd: &'a Path,
    /// Input file path.
    input: &'a str,
    /// 1-based COBOL unit ordinal.
    cobol_idx: usize,
    /// Target triple.
    triple: &'a str,
}

/// Parsed `cobcrun` configuration ready for dynamic execution.
struct CobcrunReadyPlan {
    /// Modules/DSOs to preload with `RTLD_GLOBAL`.
    preloads: Vec<String>,
    /// Ordered module search directories.
    search_dirs: Vec<PathBuf>,
    /// Explicit `-c <file>` / `--config=<file>` path if supplied on CLI.
    explicit_cfg: Option<String>,
    /// Whether `--runtime-conf` / `-r` was requested.
    show_runtime_conf: bool,
    /// Optional primary target program or DSO name.
    target: Option<String>,
    /// Trailing program arguments.
    trailing_args: Vec<String>,
}

/// Result of parsing `cobcrun` CLI flags.
enum CobcrunParseOutcome {
    /// Immediate short-circuit exit code (`0` for `--version`/`--help`/`--info`, `1` for CLI error).
    ShortCircuit(u8),
    /// Parsed options ready for runtime config validation and execution.
    Ready(CobcrunReadyPlan),
}

/// Formats a Makefile dependency rule (`<targets>:` + prerequisites + optional `-MP` phonies)
/// using the object file extension of `target_triple_override` (or the host default when `None`).
///
/// # Arguments
///
/// * `spec` - [`crate::DependencyOutputSpec`] (`-MT`, `-MQ`, `-MP`).
/// * `input_display` - Root COBOL source path displayed as the first prerequisite.
/// * `copybooks` - Ordered list of copybook prerequisites.
/// * `target_triple_override` - Optional `--target=<triple>` override (`wasm32-*` -> `"o"`, `*-windows-msvc` -> `"obj"`).
#[must_use]
pub fn format_makefile_rule_for_target(
    spec: &crate::DependencyOutputSpec,
    input_display: &str,
    copybooks: &[String],
    target_triple_override: Option<&str>,
) -> String {
    use std::fmt::Write as _;

    let target_header = if spec.targets.is_empty() {
        let obj_ext = target_triple_override.map_or_else(
            || {
                cobcrun_loader::default_object_extension(
                    &coblang_codegen::host_default_target_triple(),
                )
            },
            cobcrun_loader::default_object_extension,
        );
        let stem = Path::new(input_display)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("a");
        format!("{stem}.{obj_ext}")
    } else {
        spec.targets
            .iter()
            .map(|t| match t {
                crate::DependencyTarget::Literal(s) => s.clone(),
                crate::DependencyTarget::Quoted(s) => crate::cli_features::quote_makefile_target(s),
            })
            .collect::<Vec<_>>()
            .join(" ")
    };

    let mut all_prereqs = Vec::with_capacity(1 + copybooks.len());
    all_prereqs.push(input_display.replace(BS, "/"));
    all_prereqs.extend(copybooks.iter().cloned());

    let mut out = format!("{target_header}:");
    for item in &all_prereqs {
        let _ignored = write!(out, " {BS}{LF} {item}");
    }
    out.push(LF);
    out.push(LF);

    if spec.emit_phony_targets {
        for dep in copybooks {
            let _ignored = write!(out, "{dep}:{LF}{LF}");
        }
    }
    out
}
