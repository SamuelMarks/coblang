//! MLIR/LLVM 20 & 23 compiler CLI driver and compatibility shims (`coblang`, `cobc`, `cobcrun`, `gcobol`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use coblang_common::{
    CoblangError, CompilationMode, DebugInfoFormat, Dialect, LtoMode, OptimizationLevel, Result,
    SourceFormat, StackReserveBytes, TargetCpuSpec, TargetObjectFormat, TextEncoding,
    WasmFeatureProfile, WasmFeatureSet, WasmMemoryPages, WasmOptMode, WasmTargetTripleKind,
};
pub use coblang_common::{CobolExitCode, DriverFlavor};

/// Pure-safe target linker directive planner for `tools/scaffold-driver/build.rs`.
pub mod build_directives;
/// CLI informational queries, Makefile dependency generation, C header validation,
///
/// and caret formatting.
pub mod cli_features;
/// Real MLIR/LLVM 20 & 23 compiler pipeline runner (`-E`, `-fsyntax-only`, `-S`, `-c`, `-m`, `-x`, `-g`, `-O0`..`-Os`).
pub mod pipeline;
/// `cobcrun` runtime `.cfg` and `cobc` `.conf` configuration validation and `--runtime-conf` reporter.
pub mod runtime_conf;
/// WebAssembly WIT/ESM sidecar emission, WASI P2 component wrapping,
///
/// and `wasmtime` runner support.
pub mod wasm_runtime;

pub use coblang_codegen::active_llvm_toolchain_version;
#[cfg(unix)]
pub use coblang_dynload::open_raw_pty_pair;
#[cfg(windows)]
pub use coblang_dynload::{WinConPtySession, open_conpty_session};
pub use pipeline::{
    execute_cobcrun_driver, execute_compiler_driver, execute_compiler_driver_typed,
    execute_compiler_driver_with_stdin,
};

/// Canonical strongly-typed compiler CLI invocation alias (`DriverInvocation`).
pub type DriverInvocation = ParsedDriverInvocation;

/// Deterministic exit status (`78`) emitted when compilation or module loading is unimplemented.
pub const EXIT_UNIMPLEMENTED: u8 = 78;

/// Deterministic exit status (`2`) emitted on invalid CLI flag usage.
pub const EXIT_CLI_USAGE: u8 = 2;

/// Deterministic exit status (`1`) emitted when an input source file is missing on disk.
pub const EXIT_INPUT_ERROR: u8 = 1;

/// Line-feed character (`0x0A`) used when formatting diagnostics.
const LF: char = '\u{000a}';

/// Informational CLI query short-circuiting compilation (`--version`, `--help`, `--info`, `--list-*`, `--gentable=`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverQuery {
    /// Print compiler version banner and exit `0` (`--version`, `-V`).
    Version,
    /// Print bare numeric compiler version (`--dumpversion`).
    DumpVersion,
    /// Print CLI usage summary and exit `0` (`--help`, `-h`).
    Help,
    /// Print detailed build and capability configuration (`--info`, `-i`).
    Info,
    /// Print active dialect reserved words (`--list-reserved`).
    ListReserved,
    /// Print special registers (`--list-registers`).
    ListRegisters,
    /// Print intrinsic functions (`--list-intrinsics`).
    ListIntrinsics,
    /// Print `SPECIAL-NAMES` device/switch mnemonics (`--list-mnemonics`).
    ListMnemonics,
    /// Print built-in `C$*` / `CBL_*` system routines (`--list-system`).
    ListSystem,
    /// Print `EC-*` standard exception names (`--list-exceptions`).
    ListExceptions,
    /// Generate a `.ttbl` EBCDIC/ASCII translation table (`--gentable=<spec>` / `--generate-ebcdic-table=<spec>`).
    GenerateEbcdicTable(String),
}

/// Primary mode for Makefile dependency rule generation (`-M` vs `-MD`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DependencyEmissionMode {
    /// Preprocess-only dependency output (`-M`, `-MM`): suppresses object/binary generation.
    PreprocessOnlyM,
    /// Side-effect dependency output (`-MD`, `-MMD`): compiles normally while writing `.d` rules.
    SideEffectMd,
}

/// Target rule entry specified via `-MT` (verbatim) or `-MQ` (Make-quoted).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DependencyTarget {
    /// Verbatim target string (`-MT <target>`).
    Literal(String),
    /// Make-escaped target string (`-MQ <target>`, quoting `$`, `#`, and spaces).
    Quoted(String),
}

/// Strongly-typed Makefile dependency output configuration (`-M`, `-MD`, `-MF`, `-MT`, `-MQ`, `-MP`, `-MG`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyOutputSpec {
    /// Whether dependency generation replaces compilation (`-M`) or accompanies it (`-MD`).
    pub mode: DependencyEmissionMode,
    /// Explicit output file path from `-MF <file>`.
    pub output_file: Option<String>,
    /// Custom Make target names from `-MT` / `-MQ` (empty uses default `<stem>.o`).
    pub targets: Vec<DependencyTarget>,
    /// Emit empty phony rules `<dep>:` for every included copybook (`-MP`).
    pub emit_phony_targets: bool,
    /// Treat missing copybooks as generated files rather than fatal errors (`-MG`).
    pub assume_missing_generated: bool,
}

/// Symbol binding strategy for COBOL `CALL` targets (`-static`, `-fstatic-call`, `-K <entry>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LinkBindingMode {
    /// Standard dynamic `CALL` dispatch unless `CALL STATIC` is written in source.
    #[default]
    DefaultDynamic,
    /// Statically bind specific entry symbols passed via `-K <entry>`.
    SelectiveStatic,
    /// Statically bind all literal `CALL` targets (`-static` / `-fstatic-call`).
    ForceStaticAll,
}

/// Post-compilation job execution request (`-j` / `-jd` / `--job=<args>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JobRunSpec {
    /// Optional whitespace-delimited CLI argument string forwarded to the compiled program.
    pub raw_args: Option<String>,
}

/// Tracks whether the active compilation stage came from the flavor default or an explicit CLI switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StageSelectionOrigin {
    /// Default stage selected from [`DriverFlavor`] (`-m` for `cobc`, `-x` for `coblang`/`gcobol`).
    #[default]
    FlavorDefault,
    /// Explicit CLI flag (`-E`, `-fsyntax-only`, `-S`, `-C`, `-c`, `-m`, `-b`, `-x`, `-emit-llvm`).
    ExplicitFlag,
}

/// Whether `-C` intermediate C translation output was requested on the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CIntermediateMode {
    /// Standard MLIR/LLVM compilation without `-C` C translation output.
    #[default]
    Disabled,
    /// `-C` intermediate C translation output requested.
    EmitCTranslation,
}

impl CIntermediateMode {
    /// Returns `true` when `-C` intermediate C translation output was requested.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::EmitCTranslation)
    }
}

/// Strongly-typed representation of a parsed compiler CLI invocation (`coblang`, `cobc`, `gcobol`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDriverInvocation {
    /// Driver CLI personality (`coblang`, `cobc`, or `gcobol`).
    pub flavor: DriverFlavor,
    /// Optional informational query (`--version`, `--help`, `--info`, `--list-*`, `--gentable=`).
    pub query: Option<DriverQuery>,
    /// Requested compilation stage.
    pub mode: CompilationMode,
    /// Whether `mode` came from a flavor default or an explicit CLI stage flag.
    pub stage_origin: StageSelectionOrigin,
    /// Whether `-x` was requested (preserved even when `-c` or `-C` follows `-x`).
    pub executable_requested: bool,
    /// Whether `-C` intermediate C translation output was requested.
    pub emit_c_intermediate: CIntermediateMode,
    /// Source reference format override.
    pub format: SourceFormat,
    /// Target COBOL dialect.
    pub dialect: Dialect,
    /// Optimization pipeline level.
    pub optimization: OptimizationLevel,
    /// Runtime display character set.
    pub encoding: TextEncoding,
    /// Positional input source/object files.
    pub inputs: Vec<String>,
    /// Copybook search directories (`-I`).
    pub include_dirs: Vec<String>,
    /// Extra copybook extensions (`-copyext`, `-ext`).
    pub copy_exts: Vec<String>,
    /// Linker search directories (`-L`).
    pub library_dirs: Vec<String>,
    /// Linker library names (`-l`).
    pub libraries: Vec<String>,
    /// Raw passthrough warning/feature/define flags (`-W*`, `-f*`, `-D*`).
    pub extra_flags: Vec<String>,
    /// Whether `-debug` / `-d` / `-fec=...` / `-fcobol-exceptions` enabled runtime exception checks.
    pub exceptions_enabled: bool,
    /// Optional explicit output file path (`-o`).
    pub output_path: Option<String>,
    /// Optional Makefile dependency generation specification (`-M`, `-MD`, `-MF`, `-MT`, `-MQ`, `-MP`, `-MG`).
    pub dependency_spec: Option<DependencyOutputSpec>,
    /// Static vs dynamic `CALL` symbol binding mode (`-static`, `-fstatic-call`, `-K`).
    pub link_binding: LinkBindingMode,
    /// Entry symbols explicitly marked static via `-K <entry>`.
    pub static_entries: Vec<String>,
    /// Extra C compiler flags passed via `-A <cflags>`.
    pub c_compiler_flags: Vec<String>,
    /// Extra system linker flags passed via `-Q <ldflags>`.
    pub linker_flags: Vec<String>,
    /// C header files passed via `--include <hdr>` for static `CALL` prototype checking.
    pub c_include_headers: Vec<String>,
    /// Optional `-j` / `--job` post-compile execution request.
    pub job_run: Option<JobRunSpec>,
}

impl ParsedDriverInvocation {
    /// Returns `true` when DWARF/`CodeView` source-level debug info (`-g`) is enabled and not overridden by `-g0`.
    #[must_use]
    pub fn debug_info_enabled(&self) -> bool {
        self.resolve_debug_info_format(TargetObjectFormat::Elf) != DebugInfoFormat::None
    }

    /// Resolves the active [`DebugInfoFormat`] (`None`, `DwarfV4`, `DwarfV5`, or `CodeViewPdb`) for `obj_format`.
    ///
    /// # Arguments
    ///
    /// * `obj_format` - Active [`TargetObjectFormat`] used when generic `-g` is passed.
    #[must_use]
    pub fn resolve_debug_info_format(&self, obj_format: TargetObjectFormat) -> DebugInfoFormat {
        let mut fmt = DebugInfoFormat::None;
        for flag in &self.extra_flags {
            match flag.as_str() {
                "-g0" => fmt = DebugInfoFormat::None,
                "-gdwarf" | "-gdwarf-4" => fmt = DebugInfoFormat::DwarfV4,
                "-gdwarf-5" => fmt = DebugInfoFormat::DwarfV5,
                "-gcodeview" => fmt = DebugInfoFormat::CodeViewPdb,
                "-g" | "-g1" | "-g2" | "-g3" | "-ggdb" => {
                    fmt = DebugInfoFormat::default_for_object_format(obj_format);
                }
                _ => {}
            }
        }
        fmt
    }

    /// Returns the explicit `--target=<triple>` override if provided on the command line.
    #[must_use]
    pub fn target_triple_override(&self) -> Option<&str> {
        self.extra_flags
            .iter()
            .rev()
            .find_map(|f| f.strip_prefix("--target="))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Returns the explicit `--sysroot=<dir>` override if provided on the command line.
    #[must_use]
    pub fn sysroot_override(&self) -> Option<&str> {
        self.extra_flags
            .iter()
            .rev()
            .find_map(|f| f.strip_prefix("--sysroot="))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Returns the explicit `-fuse-ld=<ld>` override if provided on the command line.
    #[must_use]
    pub fn fuse_ld_override(&self) -> Option<&str> {
        self.extra_flags
            .iter()
            .rev()
            .find_map(|f| f.strip_prefix("-fuse-ld="))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Resolves `-fsanitize=<list>` and `-fno-sanitize=<list>` in command-line order into a [`coblang_common::SanitizerSet`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if an unknown sanitizer name is requested.
    pub fn resolve_sanitizers(&self) -> Result<coblang_common::SanitizerSet> {
        let mut set = coblang_common::SanitizerSet::NONE;
        for flag in &self.extra_flags {
            let _ignored = set.apply_cli_flag(flag)?;
        }
        Ok(set)
    }

    /// Resolves `-march=<cpu>` / `-mcpu=<cpu>` into a [`TargetCpuSpec`].
    #[must_use]
    pub fn resolve_target_cpu_spec(&self) -> TargetCpuSpec {
        let explicit = self.extra_flags.iter().rev().find_map(|f| {
            f.strip_prefix("-march=")
                .or_else(|| f.strip_prefix("-mcpu="))
        });
        match explicit.map(str::trim).filter(|s| !s.is_empty()) {
            None => TargetCpuSpec::BaselineForTriple,
            Some("native") => TargetCpuSpec::NativeHost,
            Some(cpu) => TargetCpuSpec::ExplicitCpu(String::from(cpu)),
        }
    }

    /// Resolves `-flto` / `-flto=thin` / `-flto=full` / `-fno-lto` into an [`LtoMode`].
    #[must_use]
    pub fn resolve_lto_mode(&self) -> LtoMode {
        let mut mode = LtoMode::Disabled;
        for flag in &self.extra_flags {
            match flag.as_str() {
                "-fno-lto" => mode = LtoMode::Disabled,
                "-flto=thin" => mode = LtoMode::Thin,
                "-flto" | "-flto=full" => mode = LtoMode::Fat,
                _ => {}
            }
        }
        mode
    }

    /// Returns `true` when `lld-link` is preferred over `link.exe` (default unless `-fuse-ld=link` or `-fuse-ld=msvc`).
    #[must_use]
    pub fn prefer_lld_linker(&self) -> bool {
        let mut prefer = true;
        for flag in &self.extra_flags {
            if let Some(ld) = flag.strip_prefix("-fuse-ld=") {
                prefer = !matches!(ld.trim(), "link" | "msvc");
            }
        }
        prefer
    }

    /// Resolves the active [`WasmFeatureSet`] for `target_kind`, applying any `-mwasm-profile=`
    /// and `-m<feat>` / `-mno-<feat>` toggles in command-line order.
    ///
    /// # Arguments
    ///
    /// * `target_kind` - Active [`WasmTargetTripleKind`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `-mwasm-profile=` specifies an unrecognized profile name.
    pub fn resolve_wasm_features(
        &self,
        target_kind: WasmTargetTripleKind,
    ) -> Result<WasmFeatureSet> {
        let default_prof = WasmFeatureProfile::default_for_target(target_kind, self.optimization);
        let mut features = WasmFeatureSet::from_profile(default_prof);
        for flag in &self.extra_flags {
            if let Some(raw_prof) = flag.strip_prefix("-mwasm-profile=") {
                let parsed_prof = WasmFeatureProfile::parse_cli_value(raw_prof)?;
                features = WasmFeatureSet::from_profile(parsed_prof);
            } else {
                let _ignored = features.apply_cli_toggle(flag);
            }
        }
        Ok(features)
    }

    /// Resolves `-fwasm-opt` / `-fno-wasm-opt` into a [`WasmOptMode`] (`Auto` by default).
    #[must_use]
    pub fn resolve_wasm_opt_mode(&self) -> WasmOptMode {
        let mut mode = WasmOptMode::Auto;
        for flag in &self.extra_flags {
            match flag.as_str() {
                "-fwasm-opt" => mode = WasmOptMode::Required,
                "-fno-wasm-opt" => mode = WasmOptMode::Disabled,
                _ => {}
            }
        }
        mode
    }

    /// Returns the explicit `--wasm-sysroot=<dir>` override if provided on the command line.
    #[must_use]
    pub fn wasm_sysroot_override(&self) -> Option<&str> {
        self.extra_flags
            .iter()
            .rev()
            .find_map(|f| f.strip_prefix("--wasm-sysroot="))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Returns the explicit `--wasm-ld=<path>` override if provided on the command line.
    #[must_use]
    pub fn wasm_ld_override(&self) -> Option<&str> {
        self.extra_flags
            .iter()
            .rev()
            .find_map(|f| f.strip_prefix("--wasm-ld="))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Resolves `--wasm-stack-size=<bytes>` into a validated [`StackReserveBytes`] (`DEFAULT_8_MIB` when omitted).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] on non-numeric input or [`CoblangError::InvalidDomainValue`] if out of range.
    pub fn resolve_wasm_stack_reserve(&self) -> Result<StackReserveBytes> {
        let Some(raw) = self
            .extra_flags
            .iter()
            .rev()
            .find_map(|f| f.strip_prefix("--wasm-stack-size="))
        else {
            return Ok(StackReserveBytes::DEFAULT_8_MIB);
        };
        let bytes = raw
            .trim()
            .parse::<u64>()
            .map_err(|_err| CoblangError::InvalidCli {
                message: format!("invalid `--wasm-stack-size` integer `{raw}`"),
            })?;
        StackReserveBytes::try_new(bytes)
    }

    /// Resolves `-fwasm-preinit` / `-fno-wasm-preinit` (`false` by default).
    #[must_use]
    pub fn is_wasm_preinit_enabled(&self) -> bool {
        let mut enabled = false;
        for flag in &self.extra_flags {
            match flag.as_str() {
                "-fwasm-preinit" => enabled = true,
                "-fno-wasm-preinit" => enabled = false,
                _ => {}
            }
        }
        enabled
    }

    /// Returns `true` when `--wasm-component` is active on the CLI.
    #[must_use]
    pub fn is_wasm_component_requested(&self) -> bool {
        self.extra_flags.iter().any(|f| f == "--wasm-component")
    }

    /// Resolves `--emit-wit` (`Some(None)`) or `--emit-wit=<path>` (`Some(Some(path))`).
    #[must_use]
    pub fn emit_wit_request(&self) -> Option<Option<&str>> {
        self.extra_flags.iter().rev().find_map(|f| {
            if f == "--emit-wit" {
                Some(None)
            } else {
                f.strip_prefix("--emit-wit=")
                    .map(str::trim)
                    .map(|s| (!s.is_empty()).then_some(s))
            }
        })
    }

    /// Resolves `--emit-js-glue` (`Some(None)`) or `--emit-js-glue=<dir>` (`Some(Some(dir))`).
    #[must_use]
    pub fn emit_js_glue_request(&self) -> Option<Option<&str>> {
        self.extra_flags.iter().rev().find_map(|f| {
            if f == "--emit-js-glue" {
                Some(None)
            } else {
                f.strip_prefix("--emit-js-glue=")
                    .map(str::trim)
                    .map(|s| (!s.is_empty()).then_some(s))
            }
        })
    }

    /// Resolves `--wasm-initial-memory=<bytes>` and `--wasm-max-memory=<bytes>` into validated [`WasmMemoryPages`].
    ///
    /// # Arguments
    ///
    /// * `memory64` - `true` when targeting `wasm64-*`, `false` for `wasm32-*`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if a memory byte value is non-numeric or not a multiple of `65_536`,
    /// or [`CoblangError::InvalidDomainValue`] if page bounds violate `initial <= max <= ceiling`.
    pub fn resolve_wasm_memory_pages(&self, memory64: bool) -> Result<WasmMemoryPages> {
        let defaults = if memory64 {
            WasmMemoryPages::DEFAULT_WASM64
        } else {
            WasmMemoryPages::DEFAULT_WASM32
        };
        let init_pages = match self
            .extra_flags
            .iter()
            .rev()
            .find_map(|f| f.strip_prefix("--wasm-initial-memory="))
        {
            Some(raw) => parse_wasm_memory_bytes_to_pages(raw, "--wasm-initial-memory")?,
            None => defaults.initial_pages(),
        };
        let max_pages = match self
            .extra_flags
            .iter()
            .rev()
            .find_map(|f| f.strip_prefix("--wasm-max-memory="))
        {
            Some(raw) => parse_wasm_memory_bytes_to_pages(raw, "--wasm-max-memory")?,
            None => defaults.max_pages(),
        };
        WasmMemoryPages::try_new(init_pages, max_pages, memory64)
    }
}

/// Parses a CLI byte-size string into `64 KiB` WebAssembly page units.
///
/// # Arguments
///
/// * `raw` - Raw integer byte count string.
/// * `flag_name` - CLI flag name for error diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `raw` is not a valid `u64` multiple of `65_536`.
fn parse_wasm_memory_bytes_to_pages(raw: &str, flag_name: &str) -> Result<u32> {
    let bytes = raw
        .trim()
        .parse::<u64>()
        .map_err(|_err| CoblangError::InvalidCli {
            message: format!("invalid `{flag_name}` integer `{raw}`"),
        })?;
    if !bytes.is_multiple_of(WasmMemoryPages::PAGE_SIZE_BYTES) {
        return Err(CoblangError::InvalidCli {
            message: format!(
                "`{flag_name}={bytes}` must be an exact multiple of 65536 (64 KiB WebAssembly page size)"
            ),
        });
    }
    u32::try_from(bytes / WasmMemoryPages::PAGE_SIZE_BYTES).map_err(|_err| {
        CoblangError::InvalidCli {
            message: format!("`{flag_name}={bytes}` exceeds u32 WebAssembly page count"),
        }
    })
}

/// Strongly-typed representation of a parsed `cobcrun` dynamic runner invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCobcrunInvocation {
    /// Optional informational query (`--version` or `--help`).
    pub query: Option<DriverQuery>,
    /// Module search directories collected from `-M` and `COB_LIBRARY_PATH`.
    pub module_dirs: Vec<String>,
    /// Entry program/module name to load and execute.
    pub module_name: String,
    /// Trailing CLI arguments forwarded to the COBOL program.
    pub program_args: Vec<String>,
}

/// Returns [`EXIT_UNIMPLEMENTED`] (`78`), the canonical scaffold status code.
#[must_use]
pub const fn scaffold_unimplemented_exit_code() -> u8 {
    EXIT_UNIMPLEMENTED
}

/// Parses compiler CLI arguments according to the given [`DriverFlavor`].
///
/// # Arguments
///
/// * `flavor` - Driver personality (`Coblang`, `Cobc`, or `Gcobol`).
/// * `args` - Command-line arguments excluding `argv[0]`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] when an unknown flag, missing flag value, invalid
/// dialect/optimization level, or empty input list (outside `--version`/`--help`/`--info`/`--list-*`/`--gentable=`) is encountered.
pub fn parse_driver_args(flavor: DriverFlavor, args: &[String]) -> Result<ParsedDriverInvocation> {
    let default_mode = match flavor {
        DriverFlavor::Cobc => CompilationMode::CompileModule,
        DriverFlavor::Coblang | DriverFlavor::Gcobol | DriverFlavor::Cobcrun => {
            CompilationMode::BuildExecutable
        }
    };

    let mut inv = ParsedDriverInvocation {
        flavor,
        query: None,
        mode: default_mode,
        stage_origin: StageSelectionOrigin::FlavorDefault,
        executable_requested: default_mode == CompilationMode::BuildExecutable,
        emit_c_intermediate: CIntermediateMode::Disabled,
        format: SourceFormat::Auto,
        dialect: Dialect::Default,
        optimization: OptimizationLevel::O0,
        encoding: TextEncoding::Ascii,
        inputs: Vec::new(),
        include_dirs: Vec::new(),
        copy_exts: Vec::new(),
        library_dirs: Vec::new(),
        libraries: Vec::new(),
        extra_flags: Vec::new(),
        exceptions_enabled: false,
        output_path: None,
        dependency_spec: None,
        link_binding: LinkBindingMode::DefaultDynamic,
        static_entries: Vec::new(),
        c_compiler_flags: Vec::new(),
        linker_flags: Vec::new(),
        c_include_headers: Vec::new(),
        job_run: None,
    };

    let mut idx = 0;
    while let Some(arg) = args.get(idx).map(String::as_str) {
        if let Some((q, new_idx)) = try_parse_query_flag(arg, args, idx)? {
            inv.query = Some(q);
            _ = new_idx;
            return Ok(inv);
        }
        idx = apply_driver_token(&mut inv, arg, args, idx)?;
        idx += 1;
    }

    infer_stage_from_output_extension(&mut inv);

    if inv.inputs.is_empty() {
        return Err(CoblangError::InvalidCli {
            message: String::from("no input files supplied"),
        });
    }

    Ok(inv)
}

/// Infers compilation stage (`-E`, `-C`, `-S`, `-c`) from `-o <file.{i,c,s,o}>` when `cobc` did not receive
/// an explicit intermediate stage switch (`used_binaries/0004` & `0005`).
///
/// # Arguments
///
/// * `inv` - Mutable [`ParsedDriverInvocation`] updated in place.
fn infer_stage_from_output_extension(inv: &mut ParsedDriverInvocation) {
    let stage_locked = inv.emit_c_intermediate.is_enabled()
        || matches!(
            inv.mode,
            CompilationMode::PreprocessOnly
                | CompilationMode::SyntaxOnly
                | CompilationMode::EmitAssembly
                | CompilationMode::EmitLlvmIr
                | CompilationMode::CompileObject
        )
        || (inv.stage_origin == StageSelectionOrigin::ExplicitFlag
            && inv.mode == CompilationMode::CompileModule);
    if stage_locked {
        return;
    }
    let Some(raw_out) = inv.output_path.as_deref() else {
        return;
    };
    let clean = raw_out
        .trim()
        .trim_end_matches(')')
        .trim_end_matches('"')
        .trim_end_matches('\'');
    if clean.ends_with(".$COB_OBJECT_EXT") {
        inv.mode = CompilationMode::CompileObject;
        return;
    }
    let Some(ext) = Path::new(clean).extension().and_then(|e| e.to_str()) else {
        return;
    };
    if ext.eq_ignore_ascii_case("i") {
        inv.mode = CompilationMode::PreprocessOnly;
    } else if ext.eq_ignore_ascii_case("c") && inv.flavor == DriverFlavor::Cobc {
        inv.emit_c_intermediate = CIntermediateMode::EmitCTranslation;
    } else if ext.eq_ignore_ascii_case("s") || ext.eq_ignore_ascii_case("asm") {
        inv.mode = CompilationMode::EmitAssembly;
    } else if ext.eq_ignore_ascii_case("o") || ext.eq_ignore_ascii_case("obj") {
        inv.mode = CompilationMode::CompileObject;
    }
}

/// Recognizes informational query flags (`--version`, `--help`, `--info`, `--list-*`, `--gentable=`).
///
/// # Arguments
///
/// * `arg` - Current CLI argument token.
/// * `args` - Full CLI argument slice.
/// * `idx` - Current index in `args`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] when `--gentable` lacks its `<from>,<to>` argument.
fn try_parse_query_flag(
    arg: &str,
    args: &[String],
    idx: usize,
) -> Result<Option<(DriverQuery, usize)>> {
    let simple = match arg {
        "--version" | "-V" => Some(DriverQuery::Version),
        "--dumpversion" | "-dumpversion" => Some(DriverQuery::DumpVersion),
        "--help" | "-h" => Some(DriverQuery::Help),
        "--info" | "-i" => Some(DriverQuery::Info),
        "--list-reserved" => Some(DriverQuery::ListReserved),
        "--list-registers" => Some(DriverQuery::ListRegisters),
        "--list-intrinsics" => Some(DriverQuery::ListIntrinsics),
        "--list-mnemonics" => Some(DriverQuery::ListMnemonics),
        "--list-system" => Some(DriverQuery::ListSystem),
        "--list-exceptions" => Some(DriverQuery::ListExceptions),
        _ => None,
    };
    if let Some(q) = simple {
        return Ok(Some((q, idx)));
    }
    if matches!(arg, "--gentable" | "--generate-ebcdic-table" | "-gentable") {
        let spec = next_value(args, idx + 1, arg)?;
        return Ok(Some((DriverQuery::GenerateEbcdicTable(spec), idx + 1)));
    }
    if let Some(spec) = arg
        .strip_prefix("--gentable=")
        .or_else(|| arg.strip_prefix("--generate-ebcdic-table="))
        .or_else(|| arg.strip_prefix("-gentable="))
    {
        return Ok(Some((
            DriverQuery::GenerateEbcdicTable(String::from(spec)),
            idx,
        )));
    }
    Ok(None)
}

/// Ensures `inv.dependency_spec` is initialized and returns a mutable reference to it.
///
/// # Arguments
///
/// * `inv` - Mutable driver invocation.
/// * `default_mode` - Emission mode assigned when creating a fresh [`DependencyOutputSpec`].
fn ensure_dep_spec(
    inv: &mut ParsedDriverInvocation,
    default_mode: DependencyEmissionMode,
) -> &mut DependencyOutputSpec {
    inv.dependency_spec
        .get_or_insert_with(|| DependencyOutputSpec {
            mode: default_mode,
            output_file: None,
            targets: Vec::new(),
            emit_phony_targets: false,
            assume_missing_generated: false,
        })
}

/// Applies a single non-query CLI token (consuming an extra token when two-part) at `idx`.
///
/// # Arguments
///
/// * `inv` - Mutable invocation accumulator.
/// * `arg` - Current CLI token at `idx`.
/// * `args` - Full CLI argument slice.
/// * `idx` - Current index in `args`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if a required value is missing or invalid.
fn apply_driver_token(
    inv: &mut ParsedDriverInvocation,
    arg: &str,
    args: &[String],
    mut idx: usize,
) -> Result<usize> {
    match arg {
        "-" => inv.inputs.push(String::from("-")),
        "-E" => {
            inv.mode = CompilationMode::PreprocessOnly;
            inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
        }
        "-fsyntax-only" => {
            inv.mode = CompilationMode::SyntaxOnly;
            inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
        }
        "-S" => {
            inv.mode = CompilationMode::EmitAssembly;
            inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
        }
        "-emit-llvm" => {
            inv.mode = CompilationMode::EmitLlvmIr;
            inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
        }
        "-C" => {
            inv.emit_c_intermediate = CIntermediateMode::EmitCTranslation;
            inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
        }
        "-c" => {
            inv.mode = CompilationMode::CompileObject;
            inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
        }
        "-m" | "-shared" | "-b" => {
            inv.mode = CompilationMode::CompileModule;
            inv.executable_requested = false;
            inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
        }
        "-x" => {
            inv.mode = CompilationMode::BuildExecutable;
            inv.executable_requested = true;
            inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
        }
        "-free" | "--free" | "-ffree-form" | "-F" => inv.format = SourceFormat::Free,
        "-fixed" | "--fixed" | "-ffixed-form" => inv.format = SourceFormat::Fixed,
        "-finternal-ebcdic" => inv.encoding = TextEncoding::Ebcdic,
        "-debug" | "--debug" | "-d" | "-fcobol-exceptions" | "-ftraceall" => {
            inv.exceptions_enabled = true;
            inv.extra_flags.push(String::from(arg));
        }
        "-static" | "-fstatic-call" => {
            inv.link_binding = LinkBindingMode::ForceStaticAll;
            inv.extra_flags.push(String::from(arg));
        }
        "-fno-static-call" => {
            inv.link_binding = if inv.static_entries.is_empty() {
                LinkBindingMode::DefaultDynamic
            } else {
                LinkBindingMode::SelectiveStatic
            };
            inv.extra_flags.push(String::from(arg));
        }
        "-j" | "--job" | "--run" => {
            inv.job_run = Some(JobRunSpec { raw_args: None });
        }
        _ => idx = apply_two_token_or_attached(inv, arg, args, idx)?,
    }
    Ok(idx)
}

/// Applies two-token flags (`-o`, `-I`, `-L`, `-l`, `-K`, `-A`, `-Q`, `-M*`, `--include`, `--copy`) or attached options.
///
/// # Arguments
///
/// * `inv` - Mutable invocation accumulator.
/// * `arg` - Current CLI token at `idx`.
/// * `args` - Full CLI argument slice.
/// * `idx` - Current index in `args`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if a required value is missing or invalid.
fn apply_two_token_or_attached(
    inv: &mut ParsedDriverInvocation,
    arg: &str,
    args: &[String],
    mut idx: usize,
) -> Result<usize> {
    match arg {
        "-o" => {
            idx += 1;
            inv.output_path = Some(next_value(args, idx, "-o")?);
        }
        "-I" => {
            idx += 1;
            inv.include_dirs.push(next_value(args, idx, "-I")?);
        }
        "-L" => {
            idx += 1;
            inv.library_dirs.push(next_value(args, idx, "-L")?);
        }
        "-l" => {
            idx += 1;
            inv.libraries.push(next_value(args, idx, "-l")?);
        }
        "-K" => {
            idx += 1;
            let entry = next_value(args, idx, "-K")?;
            inv.static_entries.push(entry);
            if inv.link_binding == LinkBindingMode::DefaultDynamic {
                inv.link_binding = LinkBindingMode::SelectiveStatic;
            }
        }
        "-A" => {
            idx += 1;
            inv.c_compiler_flags.push(next_value(args, idx, "-A")?);
        }
        "-Q" => {
            idx += 1;
            inv.linker_flags.push(next_value(args, idx, "-Q")?);
        }
        "--include" | "-include" => {
            idx += 1;
            inv.c_include_headers.push(next_value(args, idx, arg)?);
        }
        "-copyext" | "-ext" => {
            idx += 1;
            inv.copy_exts.push(next_value(args, idx, arg)?);
        }
        "--copy" | "-copy" => {
            idx += 1;
            let book = next_value(args, idx, arg)?;
            inv.extra_flags.push(format!("--copy={book}"));
        }
        "-dialect" | "-std" => {
            idx += 1;
            let val = next_value(args, idx, arg)?;
            inv.dialect = Dialect::from_cli_name(&val)?;
            apply_std_variant_extra_flags(&mut inv.extra_flags, &val);
        }
        "-conf" | "--conf" => {
            idx += 1;
            let val = next_value(args, idx, arg)?;
            inv.extra_flags.push(format!("-conf={val}"));
        }
        "--target"
        | "--sysroot"
        | "--wasm-sysroot"
        | "--wasm-ld"
        | "--wasm-stack-size"
        | "--wasm-initial-memory"
        | "--wasm-max-memory" => {
            idx += 1;
            let val = next_value(args, idx, arg)?;
            inv.extra_flags.push(format!("{arg}={val}"));
        }
        "-t" | "-T" => {
            idx += 1;
            let listing = next_value(args, idx, arg)?;
            inv.extra_flags.push(format!("{arg}={listing}"));
        }
        "-D" => {
            if args.get(idx + 1).is_some_and(|cand| {
                idx + 2 == args.len()
                    && inv.inputs.is_empty()
                    && Path::new(cand.as_str()).extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("cob")
                            || ext.eq_ignore_ascii_case("cbl")
                            || ext.eq_ignore_ascii_case("cpy")
                            || ext.eq_ignore_ascii_case("pco")
                    })
            }) {
                // Guard against malformed single-token `-D` preceding the sole `.cob` source path.
            } else {
                idx += 1;
                let def = next_value(args, idx, "-D")?;
                inv.extra_flags.push(format!("-D{def}"));
            }
        }
        "-M" | "-MM" | "-MD" | "-MMD" | "-MP" | "-MG" | "-MF" | "-MT" | "-MQ" => {
            idx = apply_dependency_flag(inv, arg, args, idx)?;
        }
        _ => parse_attached_or_positional(inv, arg)?,
    }
    Ok(idx)
}

/// Applies Makefile dependency generation flags (`-M`, `-MD`, `-MP`, `-MG`, `-MF`, `-MT`, `-MQ`).
///
/// # Arguments
///
/// * `inv` - Mutable invocation accumulator.
/// * `arg` - Dependency flag token.
/// * `args` - Full CLI argument slice.
/// * `idx` - Current index in `args`.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `-MF`, `-MT`, or `-MQ` lacks its operand.
fn apply_dependency_flag(
    inv: &mut ParsedDriverInvocation,
    arg: &str,
    args: &[String],
    mut idx: usize,
) -> Result<usize> {
    match arg {
        "-M" | "-MM" => {
            let spec = ensure_dep_spec(inv, DependencyEmissionMode::PreprocessOnlyM);
            spec.mode = DependencyEmissionMode::PreprocessOnlyM;
        }
        "-MD" | "-MMD" => {
            let spec = ensure_dep_spec(inv, DependencyEmissionMode::SideEffectMd);
            spec.mode = DependencyEmissionMode::SideEffectMd;
        }
        "-MP" => {
            let spec = ensure_dep_spec(inv, DependencyEmissionMode::PreprocessOnlyM);
            spec.emit_phony_targets = true;
        }
        "-MG" => {
            let spec = ensure_dep_spec(inv, DependencyEmissionMode::PreprocessOnlyM);
            spec.assume_missing_generated = true;
        }
        "-MF" => {
            idx += 1;
            let file = next_value(args, idx, "-MF")?;
            let spec = ensure_dep_spec(inv, DependencyEmissionMode::PreprocessOnlyM);
            spec.output_file = Some(file);
        }
        "-MT" => {
            idx += 1;
            let tgt = next_value(args, idx, "-MT")?;
            let spec = ensure_dep_spec(inv, DependencyEmissionMode::PreprocessOnlyM);
            spec.targets.push(DependencyTarget::Literal(tgt));
        }
        _ => {
            idx += 1;
            let tgt = next_value(args, idx, "-MQ")?;
            let spec = ensure_dep_spec(inv, DependencyEmissionMode::PreprocessOnlyM);
            spec.targets.push(DependencyTarget::Quoted(tgt));
        }
    }
    Ok(idx)
}

/// Appends secondary `-f*` flags implied by `-std=<name>` sub-variants (`*-strict`, `gcos`).
///
/// # Arguments
///
/// * `extra_flags` - Mutable extra-flag accumulator.
/// * `val` - Raw `-std=` dialect name.
fn apply_std_variant_extra_flags(extra_flags: &mut Vec<String>, val: &str) {
    let low = val.trim().to_ascii_lowercase();
    if low.ends_with("-strict") {
        extra_flags.push(String::from("-fno-relax-syntax-checks"));
    }
    if low == "gcos" || low == "gcos-strict" {
        extra_flags.push(String::from("-fformat=cobol85"));
        extra_flags.push(String::from("-fmissing-period=warning"));
        extra_flags.push(String::from("-fcontrol-division=ok"));
    }
}

/// Parses attached prefix flags (`-std=...`, `-I...`, `-O*`, `-W*`, `-f*`) or positional inputs.
///
/// # Arguments
///
/// * `inv` - Mutable invocation accumulator.
/// * `arg` - Single CLI token to classify.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] for unrecognized `-` flags or invalid attached values.
fn parse_attached_or_positional(inv: &mut ParsedDriverInvocation, arg: &str) -> Result<()> {
    if let Some(val) = arg
        .strip_prefix("-std=")
        .or_else(|| arg.strip_prefix("-dialect="))
    {
        inv.dialect = Dialect::from_cli_name(val)?;
        apply_std_variant_extra_flags(&mut inv.extra_flags, val);
    } else if let Some(val) = arg
        .strip_prefix("-copyext=")
        .or_else(|| arg.strip_prefix("-ext="))
    {
        inv.copy_exts.push(String::from(val));
    } else if let Some(hdr) = arg
        .strip_prefix("--include=")
        .or_else(|| arg.strip_prefix("-include="))
    {
        inv.c_include_headers.push(String::from(hdr));
    } else if let Some(book) = arg.strip_prefix("-copy=") {
        inv.extra_flags.push(format!("--copy={book}"));
    } else if let Some(j_args) = arg
        .strip_prefix("--job=")
        .or_else(|| arg.strip_prefix("--run="))
        .or_else(|| arg.strip_prefix("-j="))
    {
        inv.job_run = Some(JobRunSpec {
            raw_args: (!j_args.is_empty()).then(|| String::from(j_args)),
        });
    } else if let Some(j_tail) = arg.strip_prefix("-j") {
        apply_short_job_or_bundled(inv, j_tail);
    } else if let Some(cp) = arg.strip_prefix("-fexec-charset=") {
        if cp.is_empty() {
            return Err(CoblangError::InvalidCli {
                message: String::from("empty charset in -fexec-charset="),
            });
        }
        inv.encoding = TextEncoding::Codepage(String::from(cp));
    } else if parse_attached_short_option(inv, arg) {
        return Ok(());
    } else if arg.starts_with("-O") {
        let norm_opt = if arg == "-O" { "-O2" } else { arg };
        inv.optimization = OptimizationLevel::parse_flag(norm_opt, 0).map_err(|_err| {
            CoblangError::InvalidCli {
                message: format!("unrecognized option '{arg}'"),
            }
        })?;
    } else if matches!(arg, "--emit-mlir" | "--emit-mlir-llvm") {
        inv.mode = CompilationMode::EmitLlvmIr;
        inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
        inv.extra_flags.push(String::from(arg));
    } else if is_passthrough_driver_flag(arg) {
        if arg.starts_with("-fec=") {
            inv.exceptions_enabled = true;
        }
        inv.extra_flags.push(String::from(arg));
    } else if arg.starts_with('-') {
        return Err(CoblangError::InvalidCli {
            message: format!("unrecognized option '{arg}'"),
        });
    } else {
        inv.inputs.push(String::from(arg));
    }
    Ok(())
}

/// Unpacks bundled short switches following `-j` (`-jdg` -> `-j -d -g`) or records an attached job argument.
///
/// # Arguments
///
/// * `inv` - Mutable invocation accumulator.
/// * `tail` - Non-empty characters following `-j` when no `=` delimiter was present.
fn apply_short_job_or_bundled(inv: &mut ParsedDriverInvocation, tail: &str) {
    let all_short_flags = tail
        .chars()
        .all(|c| matches!(c, 'd' | 'g' | 'x' | 'm' | 'b' | 'c' | 'v' | 'q' | 'w' | 'F'));
    if all_short_flags {
        inv.job_run = Some(JobRunSpec { raw_args: None });
        for ch in tail.chars() {
            match ch {
                'd' => {
                    inv.exceptions_enabled = true;
                    inv.extra_flags.push(String::from("-debug"));
                }
                'g' => inv.extra_flags.push(String::from("-g")),
                'x' => {
                    inv.mode = CompilationMode::BuildExecutable;
                    inv.executable_requested = true;
                    inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
                }
                'm' | 'b' => {
                    inv.mode = CompilationMode::CompileModule;
                    inv.executable_requested = false;
                    inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
                }
                'c' => {
                    inv.mode = CompilationMode::CompileObject;
                    inv.stage_origin = StageSelectionOrigin::ExplicitFlag;
                }
                'F' => inv.format = SourceFormat::Free,
                'q' => inv.extra_flags.push(String::from("-q")),
                'w' => inv.extra_flags.push(String::from("-w")),
                _ => {}
            }
        }
    } else {
        inv.job_run = Some(JobRunSpec {
            raw_args: Some(String::from(tail)),
        });
    }
}

/// Handles attached single-letter options (`-I<dir>`, `-L<dir>`, `-l<lib>`, `-o<out>`, `-K<sym>`, `-A<c>`, `-Q<l>`, `-MF<f>`, `-MT<t>`, `-MQ<t>`).
///
/// # Arguments
///
/// * `inv` - Mutable invocation accumulator.
/// * `arg` - Candidate CLI token.
fn parse_attached_short_option(inv: &mut ParsedDriverInvocation, arg: &str) -> bool {
    if let Some(file) = arg.strip_prefix("-MF") {
        let spec = ensure_dep_spec(inv, DependencyEmissionMode::PreprocessOnlyM);
        spec.output_file = Some(String::from(file));
        return true;
    }
    if let Some(tgt) = arg.strip_prefix("-MT") {
        let spec = ensure_dep_spec(inv, DependencyEmissionMode::PreprocessOnlyM);
        spec.targets
            .push(DependencyTarget::Literal(String::from(tgt)));
        return true;
    }
    if let Some(tgt) = arg.strip_prefix("-MQ") {
        let spec = ensure_dep_spec(inv, DependencyEmissionMode::PreprocessOnlyM);
        spec.targets
            .push(DependencyTarget::Quoted(String::from(tgt)));
        return true;
    }
    if let Some(dir) = arg.strip_prefix("-I") {
        inv.include_dirs.push(String::from(dir));
        return true;
    }
    if let Some(dir) = arg.strip_prefix("-L") {
        inv.library_dirs.push(String::from(dir));
        return true;
    }
    if let Some(lib) = arg.strip_prefix("-l") {
        inv.libraries.push(String::from(lib));
        return true;
    }
    if let Some(out) = arg.strip_prefix("-o") {
        inv.output_path = Some(String::from(out));
        return true;
    }
    if let Some(sym) = arg.strip_prefix("-K") {
        inv.static_entries.push(String::from(sym));
        if inv.link_binding == LinkBindingMode::DefaultDynamic {
            inv.link_binding = LinkBindingMode::SelectiveStatic;
        }
        return true;
    }
    if let Some(cf) = arg.strip_prefix("-A") {
        inv.c_compiler_flags.push(String::from(cf));
        return true;
    }
    if let Some(lf) = arg.strip_prefix("-Q") {
        inv.linker_flags.push(String::from(lf));
        return true;
    }
    false
}

/// Checks whether `arg` is a passthrough compiler flag validated during `build_driver_configs`.
///
/// # Arguments
///
/// * `arg` - Candidate CLI flag.
#[must_use]
fn is_passthrough_driver_flag(arg: &str) -> bool {
    arg.starts_with("-W")
        || arg.starts_with("-f")
        || arg.starts_with("-D")
        || arg.starts_with("-g")
        || matches!(
            arg,
            "-w" | "-v"
                | "-vv"
                | "-vvv"
                | "-q"
                | "-save-temps"
                | "-rdynamic"
                | "-pthread"
                | "-main"
                | "--save-temps"
                | "--wasm-component"
                | "--emit-wit"
                | "--emit-js-glue"
        )
        || arg.starts_with("--save-temps=")
        || arg.starts_with("-save-temps=")
        || arg.starts_with("--target=")
        || arg.starts_with("--sysroot=")
        || arg.starts_with("--wasm-sysroot=")
        || arg.starts_with("--wasm-ld=")
        || arg.starts_with("--wasm-stack-size=")
        || arg.starts_with("--wasm-initial-memory=")
        || arg.starts_with("--wasm-max-memory=")
        || arg.starts_with("--emit-wit=")
        || arg.starts_with("--emit-js-glue=")
        || arg.starts_with("-mwasm-profile=")
        || WasmFeatureSet::empty().apply_cli_toggle(arg)
        || arg.starts_with("-march=")
        || arg.starts_with("-mcpu=")
        || arg.starts_with("-conf=")
        || arg.starts_with("--conf=")
        || arg.starts_with("-cb_conf=")
        || arg.starts_with("--tlines=")
        || arg.starts_with("-tlines=")
        || arg.starts_with("--copy=")
        || arg.starts_with("-t=")
        || arg.starts_with("-T=")
}

/// Extracts the mandatory value token following a two-token CLI option.
///
/// # Arguments
///
/// * `args` - Full argument slice.
/// * `idx` - Index of the value token.
/// * `flag` - Option name used for error messages.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `idx >= args.len()`.
fn next_value(args: &[String], idx: usize, flag: &str) -> Result<String> {
    args.get(idx)
        .cloned()
        .ok_or_else(|| CoblangError::InvalidCli {
            message: format!("missing argument after `{flag}`"),
        })
}

/// Parses `cobcrun` dynamic module runner CLI arguments and `COB_LIBRARY_PATH`.
///
/// # Arguments
///
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `cob_library_path` - Optional value of the `COB_LIBRARY_PATH` environment variable.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] when `-M` lacks a directory, an unknown flag is given,
/// or no module name is supplied.
pub fn parse_cobcrun_args(
    args: &[String],
    cob_library_path: Option<&str>,
) -> Result<ParsedCobcrunInvocation> {
    let mut module_dirs = Vec::new();
    if let Some(env_dirs) = cob_library_path {
        for part in coblang_dynload::split_cobol_search_path_list(env_dirs) {
            module_dirs.push(part.to_string_lossy().into_owned());
        }
    }

    let mut idx = 0;
    let mut module_name: Option<String> = None;
    let mut program_args = Vec::new();

    while let Some(arg) = args.get(idx).map(String::as_str) {
        if module_name.is_some() {
            program_args.push(String::from(arg));
            idx += 1;
            continue;
        }
        match arg {
            "--version" | "-V" => {
                return Ok(ParsedCobcrunInvocation {
                    query: Some(DriverQuery::Version),
                    module_dirs,
                    module_name: String::new(),
                    program_args,
                });
            }
            "--help" | "-h" => {
                return Ok(ParsedCobcrunInvocation {
                    query: Some(DriverQuery::Help),
                    module_dirs,
                    module_name: String::new(),
                    program_args,
                });
            }
            "-M" | "--module" => {
                idx += 1;
                module_dirs.push(next_value(args, idx, arg)?);
            }
            _ if arg.starts_with("-M") => {
                module_dirs.push(String::from(arg.trim_start_matches("-M")));
            }
            _ if arg.starts_with('-') => {
                return Err(CoblangError::InvalidCli {
                    message: format!("unrecognized cobcrun option `{arg}`"),
                });
            }
            _ => {
                module_name = Some(String::from(arg));
            }
        }
        idx += 1;
    }

    let Some(module_name) = module_name else {
        return Err(CoblangError::InvalidCli {
            message: String::from("cobcrun requires a <PROGRAM> module name"),
        });
    };

    Ok(ParsedCobcrunInvocation {
        query: None,
        module_dirs,
        module_name,
        program_args,
    })
}

/// Executes a compiler invocation (`coblang`, `cobc`, or `gcobol`) in zero-compiler scaffold mode.
///
/// # Arguments
///
/// * `flavor` - Driver personality (`Coblang`, `Cobc`, or `Gcobol`).
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `cwd` - Working directory used to resolve relative input file paths.
/// * `stdout` - Output stream receiving `--version` or `--help` banners.
/// * `stderr` - Error stream receiving CLI diagnostics or structured `UNIMPLEMENTED` messages.
///
/// # Returns
///
/// Process status code (`0`, [`EXIT_INPUT_ERROR`], [`EXIT_CLI_USAGE`], or [`EXIT_UNIMPLEMENTED`]).
pub fn execute_driver<W1: Write, W2: Write>(
    flavor: DriverFlavor,
    args: &[String],
    cwd: &Path,
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    let label = flavor_label(flavor);
    let parsed = match parse_driver_args(flavor, args) {
        Ok(inv) => inv,
        Err(err) => {
            let _ignored = write!(stderr, "{label}: error: {err}{LF}");
            return EXIT_CLI_USAGE;
        }
    };

    if let Some(query) = &parsed.query {
        if matches!(query, DriverQuery::Help) {
            let _ignored = write!(
                stdout,
                "Usage: {label} [-E|-fsyntax-only|-S|-emit-llvm|-c|-m|-x] [-std=<dialect>] [-free|-fixed] [-O0..-Os] [-I <dir>] [-o <out>] <inputs...>{LF}"
            );
        } else {
            let _ignored = write!(
                stdout,
                "{label} (coblang scaffold driver) 0.0.2 [zero-compiler mode]{LF}"
            );
        }
        return 0;
    }

    for input in &parsed.inputs {
        let candidate = cwd.join(input);
        if !candidate.exists() {
            let _ignored = write!(stderr, "{label}: error: input file not found: {input}{LF}");
            return EXIT_INPUT_ERROR;
        }
    }

    let _ignored = write!(
        stderr,
        "coblang-scaffold [{label}]: UNIMPLEMENTED: mode={} dialect={} format={} opt={} encoding={} inputs={}{LF}",
        parsed.mode.as_str(),
        parsed.dialect.as_str(),
        parsed.format.as_str(),
        parsed.optimization.as_flag(),
        parsed.encoding.to_token(),
        parsed.inputs.join(","),
    );
    EXIT_UNIMPLEMENTED
}

/// Executes a `cobcrun` dynamic module invocation in zero-compiler scaffold mode.
///
/// # Arguments
///
/// * `args` - Command-line arguments excluding `argv[0]`.
/// * `cob_library_path` - Optional `COB_LIBRARY_PATH` environment variable value.
/// * `stdout` - Output stream receiving `--version` or `--help` banners.
/// * `stderr` - Error stream receiving CLI diagnostics or structured `UNIMPLEMENTED` messages.
///
/// # Returns
///
/// Process status code (`0`, [`EXIT_CLI_USAGE`], or [`EXIT_UNIMPLEMENTED`]).
pub fn execute_cobcrun<W1: Write, W2: Write>(
    args: &[String],
    cob_library_path: Option<&str>,
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    let parsed = match parse_cobcrun_args(args, cob_library_path) {
        Ok(inv) => inv,
        Err(err) => {
            let _ignored = write!(stderr, "cobcrun: error: {err}{LF}");
            return EXIT_CLI_USAGE;
        }
    };

    if let Some(query) = &parsed.query {
        if matches!(query, DriverQuery::Help) {
            let _ignored = write!(stdout, "Usage: cobcrun [-M <dir>] <PROGRAM> [args...]{LF}");
        } else {
            let _ignored = write!(
                stdout,
                "cobcrun (coblang scaffold runtime) 0.0.2 [zero-compiler mode]{LF}"
            );
        }
        return 0;
    }

    let _ignored = write!(
        stderr,
        "coblang-scaffold [cobcrun]: UNIMPLEMENTED: module={} dirs={} argc={}{LF}",
        parsed.module_name,
        parsed.module_dirs.len(),
        parsed.program_args.len()
    );
    EXIT_UNIMPLEMENTED
}

/// Returns the short binary display name for a [`DriverFlavor`].
///
/// # Arguments
///
/// * `flavor` - Driver personality enum value.
#[must_use]
pub const fn flavor_label(flavor: DriverFlavor) -> &'static str {
    match flavor {
        DriverFlavor::Coblang => "coblang",
        DriverFlavor::Cobc => "cobc",
        DriverFlavor::Cobcrun => "cobcrun",
        DriverFlavor::Gcobol => "gcobol",
    }
}

/// Process entry helper shared by the four binary shims (`coblang`, `cobc`, `cobcrun`, `gcobol`).
///
/// # Arguments
///
/// * `flavor` - CLI personality to execute using `std::env::args` and `std::env::current_dir`.
///
/// # Returns
///
/// Process [`ExitCode`] corresponding to the driver's numeric return code.
pub fn main_entry(flavor: DriverFlavor) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env_vars: Vec<(String, String)> = std::env::vars().collect();
    let mut stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let code = if flavor == DriverFlavor::Cobcrun {
        execute_cobcrun_driver(&args, &env_vars, Path::new("."), &mut stdout, &mut stderr)
    } else {
        execute_compiler_driver_with_stdin(
            flavor,
            &args,
            &env_vars,
            Path::new("."),
            &mut stdin,
            &mut stdout,
            &mut stderr,
        )
    };
    let _ignored = stdout.flush();
    let _ignored = stderr.flush();
    ExitCode::from(code)
}
