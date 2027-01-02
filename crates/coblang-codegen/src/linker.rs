//! Pure-safe system linker invocation builder for `-x` executables and `-m` shared modules.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use coblang_common::{
    CoblangError, LinkerFlavor, LtoMode, OptimizationLevel, Result, RuntimeLinkStrategy,
    SanitizerSet, StackReserveBytes, TargetArch,
};

/// Candidate link-time library filenames identifying a `coblang_rt` link directory (`-L` / `/LIBPATH:`).
const RUNTIME_LIB_FILENAMES: [&str; 5] = [
    "libcoblang_rt.dylib",
    "libcoblang_rt.so",
    "libcoblang_rt.a",
    "coblang_rt.dll.lib",
    "coblang_rt.lib",
];

/// Candidate dynamic shared-object / DLL filenames identifying a loadable `coblang_rt` directory (`dlopen` / `LoadLibraryExW`).
const RUNTIME_DSO_FILENAMES: [&str; 3] =
    ["libcoblang_rt.dylib", "libcoblang_rt.so", "coblang_rt.dll"];

/// Output binary kind produced by the system linker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkArtifactKind {
    /// Standalone native executable (`-x`).
    Executable,
    /// Dynamically loadable shared module (`-m` / `-shared`).
    SharedModule,
}

/// Complete specification for invoking the host C/system linker (`cc`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkerInvocationSpec {
    /// Linker executable name or path (defaults to `"cc"`).
    pub linker_bin: String,
    /// Executable vs shared-module mode.
    pub kind: LinkArtifactKind,
    /// Input `.o`, `.a`, or companion `.so`/`.dylib` files.
    pub object_inputs: Vec<PathBuf>,
    /// Final linked output file path.
    pub output_path: PathBuf,
    /// Directory containing `libcoblang_rt.{dylib,so,a}`.
    pub runtime_lib_dir: PathBuf,
    /// Extra `-L` library search directories.
    pub extra_lib_dirs: Vec<PathBuf>,
    /// Extra `-l` library names.
    pub extra_libs: Vec<String>,
}

impl LinkerInvocationSpec {
    /// Builds the exact command-line argument vector passed to `self.linker_bin`.
    #[must_use]
    pub fn build_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.kind == LinkArtifactKind::SharedModule {
            args.push(String::from("-shared"));
            #[cfg(target_os = "macos")]
            args.push(String::from("-Wl,-undefined,dynamic_lookup"));
        }
        for obj in &self.object_inputs {
            args.push(obj.to_string_lossy().into_owned());
        }
        args.push(format!("-L{}", self.runtime_lib_dir.display()));
        args.push(format!("-Wl,-rpath,{}", self.runtime_lib_dir.display()));
        for dir in &self.extra_lib_dirs {
            args.push(format!("-L{}", dir.display()));
            args.push(format!("-Wl,-rpath,{}", dir.display()));
        }
        args.push(String::from("-lcoblang_rt"));
        for lib in &self.extra_libs {
            args.push(format!("-l{lib}"));
        }
        args.push(String::from("-o"));
        args.push(self.output_path.to_string_lossy().into_owned());
        args
    }
}

/// Cross-compilation, LTO, and sanitizer extension wrapper around [`LinkerInvocationSpec`] for Unix/ELF/Mach-O targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnixLinkerSpec {
    /// Core Unix linker inputs, runtime paths, and output specification.
    pub base: LinkerInvocationSpec,
    /// Optional explicit target triple (`--target=s390x-unknown-linux-gnu`, `--target=riscv64gc-unknown-linux-gnu`, etc.).
    pub target_triple: Option<String>,
    /// Optional cross-compilation sysroot directory (`--sysroot=<dir>`).
    pub sysroot: Option<PathBuf>,
    /// Optional explicit linker driver (`-fuse-ld=lld`).
    pub fuse_ld: Option<String>,
    /// Active runtime sanitizer set (`-fsanitize=address,undefined`).
    pub sanitizers: SanitizerSet,
    /// Active link-time optimization mode (`-flto=thin` / `-flto`).
    pub lto_mode: LtoMode,
}

impl UnixLinkerSpec {
    /// Builds the complete command-line argument vector for cross-target / LTO / sanitized Unix linking.
    #[must_use]
    pub fn build_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(triple) = &self.target_triple {
            args.push(format!("--target={triple}"));
        }
        if let Some(sysroot) = &self.sysroot {
            args.push(format!("--sysroot={}", sysroot.display()));
        }
        if let Some(ld) = &self.fuse_ld {
            args.push(format!("-fuse-ld={ld}"));
        }
        match self.lto_mode {
            LtoMode::Disabled => {}
            LtoMode::Thin => args.push(String::from("-flto=thin")),
            LtoMode::Fat => args.push(String::from("-flto")),
        }
        let has_asan = self
            .sanitizers
            .contains(coblang_common::SanitizerKind::Address);
        let has_ubsan = self
            .sanitizers
            .contains(coblang_common::SanitizerKind::Undefined);
        match (has_asan, has_ubsan) {
            (true, true) => args.push(String::from("-fsanitize=address,undefined")),
            (true, false) => args.push(String::from("-fsanitize=address")),
            (false, true) => args.push(String::from("-fsanitize=undefined")),
            (false, false) => {}
        }
        args.extend(self.base.build_args());
        args
    }
}

/// Strongly-typed PE/COFF linker specification for MSVC `link.exe` and `lld-link.exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsvcLinkerSpec {
    /// Linker flavor (`LldLink` or `MsvcLink`).
    pub flavor: LinkerFlavor,
    /// Linker executable path (`lld-link.exe` or `link.exe`).
    pub linker_bin: String,
    /// Target PE architecture (`X86_64` or `Aarch64`).
    pub arch: TargetArch,
    /// Executable (`-x` `.exe`) vs shared module (`-m` `.dll`).
    pub kind: LinkArtifactKind,
    /// Input `.obj` or `.lib` files.
    pub object_inputs: Vec<PathBuf>,
    /// Final `.exe` or `.dll` output path.
    pub output_path: PathBuf,
    /// Directory containing `coblang_rt.dll.lib` / `coblang_rt.lib`.
    pub runtime_lib_dir: PathBuf,
    /// Additional `/LIBPATH:` directories (VC `lib`, Windows SDK `um` + `ucrt`, `-L` dirs).
    pub extra_lib_dirs: Vec<PathBuf>,
    /// Additional library stems (`-l` flags).
    pub extra_libs: Vec<String>,
    /// Runtime linkage strategy (`DynamicRuntime`, `StaticRuntime`, `CrossLangThinLto`).
    pub runtime_strategy: RuntimeLinkStrategy,
    /// Optional `.pdb` output path when `-g` / `CodeViewPdb` debug info is active.
    pub debug_pdb_path: Option<PathBuf>,
    /// Optimization level (`-O1..Os` enables `/OPT:REF`, `/OPT:ICF`, `/INCREMENTAL:NO`).
    pub opt_level: OptimizationLevel,
    /// Validated PE stack reserve bytes (`/STACK:<bytes>`).
    pub stack_reserve: StackReserveBytes,
    /// Explicit `/EXPORT:<sym>` symbol names.
    pub exported_symbols: Vec<String>,
}

impl MsvcLinkerSpec {
    /// Builds the complete MSVC `link.exe` / `lld-link.exe` argument vector.
    #[must_use]
    pub fn build_args(&self) -> Vec<String> {
        let mut args = vec![
            String::from("/NOLOGO"),
            String::from("/BREPRO"),
            String::from(self.arch.msvc_machine_flag()),
        ];
        match self.kind {
            LinkArtifactKind::Executable => {
                args.push(String::from("/SUBSYSTEM:CONSOLE"));
                args.push(self.stack_reserve.to_msvc_link_arg());
                args.push(format!("/OUT:{}", self.output_path.display()));
                if !self.exported_symbols.is_empty() {
                    args.push(format!("/IMPLIB:{}.lib", self.output_path.display()));
                }
            }
            LinkArtifactKind::SharedModule => {
                args.push(String::from("/DLL"));
                args.push(format!("/OUT:{}", self.output_path.display()));
                args.push(format!(
                    "/IMPLIB:{}",
                    self.output_path.with_extension("lib").display()
                ));
            }
        }
        for sym in &self.exported_symbols {
            args.push(format!("/EXPORT:{sym}"));
        }
        if self.opt_level != OptimizationLevel::O0 {
            args.extend([
                String::from("/OPT:REF"),
                String::from("/OPT:ICF"),
                String::from("/INCREMENTAL:NO"),
            ]);
        }
        args.extend([
            String::from("/DYNAMICBASE"),
            String::from("/HIGHENTROPYVA"),
            String::from("/NXCOMPAT"),
        ]);
        if self.arch == TargetArch::X86_64 {
            args.push(String::from("/CETCOMPAT"));
        }
        if let Some(pdb) = &self.debug_pdb_path {
            args.push(String::from("/DEBUG:FULL"));
            args.push(format!("/PDB:{}", pdb.display()));
        }
        args.push(format!("/LIBPATH:{}", self.runtime_lib_dir.display()));
        for dir in &self.extra_lib_dirs {
            args.push(format!("/LIBPATH:{}", dir.display()));
        }
        for obj in &self.object_inputs {
            args.push(obj.to_string_lossy().into_owned());
        }
        append_msvc_runtime_libs(
            &mut args,
            self.flavor,
            self.runtime_strategy,
            self.opt_level,
        );
        for lib in &self.extra_libs {
            if lib.to_ascii_lowercase().ends_with(".lib") {
                args.push(lib.clone());
            } else {
                args.push(format!("{lib}.lib"));
            }
        }
        args
    }
}

/// Appends `coblang_rt`, CRT, Win32 import libraries, and `lld-link` LTO flags to `args`.
///
/// # Arguments
///
/// * `args` - Mutable linker argument list.
/// * `flavor` - Active [`LinkerFlavor`].
/// * `strategy` - Active [`RuntimeLinkStrategy`].
/// * `opt_level` - Active [`OptimizationLevel`].
fn append_msvc_runtime_libs(
    args: &mut Vec<String>,
    flavor: LinkerFlavor,
    strategy: RuntimeLinkStrategy,
    opt_level: OptimizationLevel,
) {
    match strategy {
        RuntimeLinkStrategy::DynamicRuntime => {
            for lib in [
                "coblang_rt.dll.lib",
                "msvcrt.lib",
                "vcruntime.lib",
                "ucrt.lib",
                "kernel32.lib",
                "legacy_stdio_definitions.lib",
            ] {
                args.push(String::from(lib));
            }
        }
        RuntimeLinkStrategy::StaticRuntime | RuntimeLinkStrategy::CrossLangThinLto => {
            let rt_archive = if strategy == RuntimeLinkStrategy::CrossLangThinLto {
                if flavor == LinkerFlavor::LldLink {
                    let lto_lvl = if opt_level == OptimizationLevel::O3 {
                        "/opt:lldlto=3"
                    } else {
                        "/opt:lldlto=2"
                    };
                    args.push(String::from(lto_lvl));
                    args.push(String::from("/opt:lldltojobs=all"));
                }
                "coblang_rt_lto.lib"
            } else {
                "coblang_rt.lib"
            };
            args.push(String::from(rt_archive));
            for lib in [
                "ws2_32.lib",
                "userenv.lib",
                "bcrypt.lib",
                "ntdll.lib",
                "advapi32.lib",
                "synchronization.lib",
                "shell32.lib",
                "ole32.lib",
                "msvcrt.lib",
                "vcruntime.lib",
                "ucrt.lib",
                "kernel32.lib",
                "legacy_stdio_definitions.lib",
            ] {
                args.push(String::from(lib));
            }
        }
    }
}

/// Checks whether `dir` contains at least one regular file listed in `filenames`.
///
/// # Arguments
///
/// * `dir` - Candidate directory path.
/// * `filenames` - Candidate runtime artifact basenames to probe inside `dir`.
#[must_use]
fn dir_has_any_runtime_file(dir: &Path, filenames: &[&str]) -> bool {
    filenames.iter().any(|name| dir.join(name).is_file())
}

/// Checks whether `dir` contains a link-time `coblang_rt` library (`libcoblang_rt.{dylib,so,a}` or `coblang_rt{.dll,}.lib`).
///
/// # Arguments
///
/// * `dir` - Candidate directory path.
#[must_use]
pub fn has_runtime_lib(dir: &Path) -> bool {
    dir_has_any_runtime_file(dir, &RUNTIME_LIB_FILENAMES)
}

/// Checks whether `dir` contains a dynamically loadable `coblang_rt` shared binary (`libcoblang_rt.{dylib,so}` or `coblang_rt.dll`).
///
/// # Arguments
///
/// * `dir` - Candidate directory path.
#[must_use]
pub fn has_runtime_dso(dir: &Path) -> bool {
    dir_has_any_runtime_file(dir, &RUNTIME_DSO_FILENAMES)
}

/// Resolves the directory containing a `coblang_rt` artifact matching `filenames`.
///
/// Searches `override_dir` (including `<override>/{lib,bin}` and sibling `../{lib,bin}` when
/// `override_dir` points at an unpacked SDK `bin` or `lib` folder), then `exe_path` ancestors,
/// and finally `fallback_dirs`.
///
/// # Arguments
///
/// * `override_dir` - Optional explicit directory from `COBLANG_RT_LIB_DIR`.
/// * `exe_path` - Optional current executable path (`std::env::current_exe().ok()`).
/// * `fallback_dirs` - Additional candidate directories (e.g. workspace `target/debug`).
/// * `filenames` - Acceptable runtime artifact basenames (`RUNTIME_LIB_FILENAMES` or `RUNTIME_DSO_FILENAMES`).
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if no candidate directory contains a matching file.
fn locate_runtime_artifact_dir(
    override_dir: Option<&Path>,
    exe_path: Option<&Path>,
    fallback_dirs: &[PathBuf],
    filenames: &[&str],
) -> Result<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(ov) = override_dir {
        if dir_has_any_runtime_file(ov, filenames) {
            return Ok(ov.to_path_buf());
        }
        candidates.push(ov.to_path_buf());
        candidates.push(ov.join("lib"));
        candidates.push(ov.join("bin"));
        if ov.file_name().is_some_and(|name| {
            name.eq_ignore_ascii_case("lib") || name.eq_ignore_ascii_case("bin")
        }) {
            candidates.push(ov.with_file_name("lib"));
            candidates.push(ov.with_file_name("bin"));
        }
    }
    if let Some(exe) = exe_path {
        for anc in exe.ancestors().skip(1).take(5) {
            candidates.push(anc.to_path_buf());
            candidates.push(anc.join("deps"));
            candidates.push(anc.join("lib"));
            candidates.push(anc.join("bin"));
            let rt_pkg_dir = anc.join("build").join("coblang-rt-abi");
            if let Ok(entries) = std::fs::read_dir(rt_pkg_dir) {
                for entry in entries.flatten() {
                    candidates.push(entry.path().join("out"));
                }
            }
        }
    }
    candidates.extend_from_slice(fallback_dirs);

    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for dir in &candidates {
        for name in filenames {
            let p = dir.join(name);
            if let Ok(meta) = std::fs::metadata(&p)
                && meta.is_file()
            {
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                if best.as_ref().is_none_or(|(prev_t, _)| mtime > *prev_t) {
                    best = Some((mtime, dir.clone()));
                }
            }
        }
    }
    if let Some((_, chosen)) = best {
        return Ok(chosen);
    }

    let searched: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
    Err(CoblangError::LinkerInvocation {
        linker_bin: PathBuf::from("coblang-rt-locator"),
        exit_code: coblang_common::ProcessExitStatus::Unavailable,
        stderr: format!(
            "could not locate `libcoblang_rt` in: {}",
            searched.join(", ")
        ),
    })
}

/// Resolves the directory containing link-time `libcoblang_rt.{dylib,so,a}` or `coblang_rt{.dll,}.lib`.
///
/// Searches `override_dir` (e.g. `COBLANG_RT_LIB_DIR`), then `exe_path`'s parent and grandparent
/// (`target/<profile>`, `target/<profile>/deps`, or `<sdk>/lib`), then `fallback_dirs`.
///
/// # Arguments
///
/// * `override_dir` - Optional explicit directory from `COBLANG_RT_LIB_DIR`.
/// * `exe_path` - Optional current executable path (`std::env::current_exe().ok()`).
/// * `fallback_dirs` - Additional candidate directories (e.g. workspace `target/debug`).
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if no candidate directory contains a linkable `coblang_rt` library.
pub fn locate_runtime_lib_dir(
    override_dir: Option<&Path>,
    exe_path: Option<&Path>,
    fallback_dirs: &[PathBuf],
) -> Result<PathBuf> {
    locate_runtime_artifact_dir(
        override_dir,
        exe_path,
        fallback_dirs,
        &RUNTIME_LIB_FILENAMES,
    )
}

/// Resolves the directory containing the dynamically loadable `libcoblang_rt.{dylib,so}` or `coblang_rt.dll`.
///
/// Handles split Windows SDK layouts where `coblang_rt.dll` resides in `<sdk>/bin` while import
/// libraries (`coblang_rt.dll.lib`, `coblang_rt.lib`) reside in `<sdk>/lib`.
///
/// # Arguments
///
/// * `override_dir` - Optional explicit directory from `COBLANG_RT_LIB_DIR`.
/// * `exe_path` - Optional current executable path (`std::env::current_exe().ok()`).
/// * `fallback_dirs` - Additional candidate directories (e.g. workspace `target/debug`).
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if no candidate directory contains a loadable `coblang_rt` shared binary.
pub fn locate_runtime_dso_dir(
    override_dir: Option<&Path>,
    exe_path: Option<&Path>,
    fallback_dirs: &[PathBuf],
) -> Result<PathBuf> {
    locate_runtime_artifact_dir(
        override_dir,
        exe_path,
        fallback_dirs,
        &RUNTIME_DSO_FILENAMES,
    )
}

/// Computes the concrete output file path for `-o` (handling directory `-o .` targets and default extensions).
///
/// # Arguments
///
/// * `cwd` - Working directory.
/// * `primary_input` - First input source path (used to derive stem).
/// * `explicit_output` - Optional `-o <path>` argument.
/// * `default_ext` - Extension without leading dot (`""` for `-x`, `"so"` for `-m`, `"o"` for `-c`, `"s"` for `-S`, `"ll"` for `-emit-llvm`).
#[must_use]
pub fn resolve_output_path(
    cwd: &Path,
    primary_input: &Path,
    explicit_output: Option<&str>,
    default_ext: &str,
) -> PathBuf {
    let stem = primary_input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("a.out");
    let default_filename = if default_ext.is_empty() {
        String::from(stem)
    } else {
        format!("{stem}.{default_ext}")
    };

    if let Some(out_str) = explicit_output {
        let candidate = Path::new(out_str);
        let resolved = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            cwd.join(candidate)
        };
        if resolved.is_dir() {
            return resolved.join(default_filename);
        }
        return resolved;
    }

    cwd.join(default_filename)
}

/// Executes `spec` using `std::process::Command` and returns `Ok(())` when exit status is `0`.
///
/// # Arguments
///
/// * `spec` - Complete [`LinkerInvocationSpec`].
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if spawning `spec.linker_bin` fails or exits non-zero.
/// Overrides `TMPDIR`, `TMP`, and `TEMP` on `cmd` with `fallback_dir` whenever `lookup_env` reports no existing directory.
///
/// # Arguments
///
/// * `cmd` - Child process [`Command`] to sanitize.
/// * `fallback_dir` - Valid scratch directory used when ambient temp variables are empty or invalid.
/// * `lookup_env` - Environment lookup callback for `"TMPDIR"`, `"TMP"`, and `"TEMP"`.
pub fn ensure_valid_child_temp_env_with(
    cmd: &mut Command,
    fallback_dir: &Path,
    lookup_env: &dyn Fn(&str) -> Option<String>,
) {
    let has_valid = ["TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .find_map(|key| lookup_env(key).filter(|v| !v.is_empty()))
        .is_some_and(|val| Path::new(&val).is_dir());
    if !has_valid {
        cmd.env("TMPDIR", fallback_dir)
            .env("TMP", fallback_dir)
            .env("TEMP", fallback_dir);
    }
}

/// Overrides `TMPDIR`, `TMP`, and `TEMP` on `cmd` with `fallback_dir` when the process environment points to an invalid directory.
///
/// # Arguments
///
/// * `cmd` - Child process [`Command`] to sanitize.
/// * `fallback_dir` - Valid scratch directory used when ambient temp variables are empty or invalid.
pub fn ensure_valid_child_temp_env(cmd: &mut Command, fallback_dir: &Path) {
    ensure_valid_child_temp_env_with(cmd, fallback_dir, &|k| std::env::var(k).ok());
}

/// Spawns `linker_bin` with `args` producing `output_path` (ad-hoc codesigning on macOS).
///
/// # Arguments
///
/// * `linker_bin` - Linker driver executable (`"cc"` or `"clang"`).
/// * `args` - Complete linker command-line arguments.
/// * `output_path` - Linked binary or shared module path.
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if spawning `linker_bin` fails or exits non-zero.
fn run_unix_cc_driver(linker_bin: &str, args: &[String], output_path: &Path) -> Result<()> {
    let _ignored = std::fs::remove_file(output_path);
    let dot = Path::new(".");
    let fallback_dir = output_path.parent().unwrap_or(dot);
    let mut cmd = Command::new(linker_bin);
    cmd.args(args);
    ensure_valid_child_temp_env(&mut cmd, fallback_dir);
    let output = cmd.output().map_err(|err| CoblangError::LinkerInvocation {
        linker_bin: PathBuf::from(linker_bin),
        exit_code: coblang_common::ProcessExitStatus::Unavailable,
        stderr: err.to_string(),
    })?;

    if !output.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: PathBuf::from(linker_bin),
            exit_code: coblang_common::ProcessExitStatus::from_option(output.status.code()),
            stderr: format_combined_command_error(&output.stdout, &output.stderr),
        });
    }
    #[cfg(target_os = "macos")]
    {
        run_macos_codesign_with_bin("codesign", output_path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}

/// Ad-hoc signs a Mach-O output binary or dylib via `codesign_bin -f -s - <output_path>`,
/// propagating spawn or non-zero exit failures as [`CoblangError::LinkerInvocation`].
///
/// # Arguments
///
/// * `codesign_bin` - `codesign` executable name or path.
/// * `output_path` - Linked Mach-O binary or dynamic library path.
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if `codesign_bin` fails to spawn or exits non-zero.
pub fn run_macos_codesign_with_bin(codesign_bin: &str, output_path: &Path) -> Result<()> {
    let cs_out = Command::new(codesign_bin)
        .args(["-f", "-s", "-"])
        .arg(output_path)
        .output()
        .map_err(|err| CoblangError::LinkerInvocation {
            linker_bin: PathBuf::from(codesign_bin),
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
            stderr: err.to_string(),
        })?;
    if !cs_out.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: PathBuf::from(codesign_bin),
            exit_code: coblang_common::ProcessExitStatus::from_option(cs_out.status.code()),
            stderr: format_combined_command_error(&cs_out.stdout, &cs_out.stderr),
        });
    }
    Ok(())
}

/// Executes a [`LinkerInvocationSpec`], mapping spawn or non-zero exit errors to [`CoblangError::LinkerInvocation`].
///
/// # Arguments
///
/// * `spec` - Complete [`LinkerInvocationSpec`].
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if spawning `spec.linker_bin` fails or exits non-zero.
pub fn invoke_system_linker(spec: &LinkerInvocationSpec) -> Result<()> {
    run_unix_cc_driver(&spec.linker_bin, &spec.build_args(), &spec.output_path)
}

/// Executes a cross-target / LTO / sanitized [`UnixLinkerSpec`], mapping errors to [`CoblangError::LinkerInvocation`].
///
/// # Arguments
///
/// * `spec` - Complete [`UnixLinkerSpec`].
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if spawning `spec.base.linker_bin` fails or exits non-zero.
pub fn invoke_unix_linker(spec: &UnixLinkerSpec) -> Result<()> {
    run_unix_cc_driver(
        &spec.base.linker_bin,
        &spec.build_args(),
        &spec.base.output_path,
    )
}

/// Executes an [`MsvcLinkerSpec`] (`lld-link.exe` or `link.exe`), preserving combined `stdout + stderr` on failure.
///
/// # Arguments
///
/// * `spec` - Complete [`MsvcLinkerSpec`].
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if spawning `spec.linker_bin` fails or exits non-zero.
pub fn invoke_msvc_linker(spec: &MsvcLinkerSpec) -> Result<()> {
    let _ignored = std::fs::remove_file(&spec.output_path);
    let args = spec.build_args();
    let dot = Path::new(".");
    let fallback_dir = spec.output_path.parent().unwrap_or(dot);
    let mut cmd = Command::new(&spec.linker_bin);
    cmd.args(&args);
    ensure_valid_child_temp_env(&mut cmd, fallback_dir);
    let output = cmd.output().map_err(|err| CoblangError::LinkerInvocation {
        linker_bin: PathBuf::from(spec.linker_bin.clone()),
        exit_code: coblang_common::ProcessExitStatus::Unavailable,
        stderr: err.to_string(),
    })?;
    if !output.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: PathBuf::from(spec.linker_bin.clone()),
            exit_code: coblang_common::ProcessExitStatus::from_option(output.status.code()),
            stderr: format_combined_command_error(&output.stdout, &output.stderr),
        });
    }
    Ok(())
}

/// Combines non-empty `stdout` and `stderr` command streams so `link.exe` / `cl.exe` `stdout` diagnostics are never lost.
///
/// # Arguments
///
/// * `stdout` - Raw process standard output bytes.
/// * `stderr` - Raw process standard error bytes.
#[must_use]
pub fn format_combined_command_error(stdout: &[u8], stderr: &[u8]) -> String {
    let out_s = String::from_utf8_lossy(stdout);
    let err_s = String::from_utf8_lossy(stderr);
    let out_t = out_s.trim();
    let err_t = err_s.trim();
    if out_t.is_empty() {
        err_s.into_owned()
    } else if err_t.is_empty() {
        out_s.into_owned()
    } else {
        format!("{out_t}\n{err_t}")
    }
}

/// PE/COFF `x86_64` object machine identifier (`IMAGE_FILE_MACHINE_AMD64`).
const COFF_MACHINE_AMD64: u16 = 0x8664;
/// PE/COFF `aarch64` object machine identifier (`IMAGE_FILE_MACHINE_ARM64`).
const COFF_MACHINE_ARM64: u16 = 0xAA64;
/// COFF external symbol storage class (`IMAGE_SYM_CLASS_EXTERNAL`).
const COFF_STORAGE_CLASS_EXTERNAL: u8 = 2;
/// COFF symbol derived-type bitmask (`N_TMASK` = `0x0030`).
const COFF_DTYPE_MASK: u16 = 0x0030;
/// COFF function symbol derived-type bits (`IMAGE_SYM_DTYPE_FUNCTION << 4` = `0x0020`).
const COFF_DTYPE_FUNCTION: u16 = 0x0020;

/// Decodes an 8-byte COFF symbol name field against the trailing COFF string table.
///
/// # Arguments
///
/// * `name_field` - Raw 8-byte `Name` / `Zeroes+Offset` field from an 18-byte COFF symbol entry.
/// * `strtab` - Trailing COFF string table slice beginning with its 4-byte byte-length prefix.
fn decode_coff_symbol_name<'a>(name_field: &'a [u8; 8], strtab: &'a [u8]) -> Option<&'a str> {
    let [z0, z1, z2, z3, o0, o1, o2, o3] = *name_field;
    let raw_bytes = if [z0, z1, z2, z3] == [0, 0, 0, 0] {
        let off = u32::from_le_bytes([o0, o1, o2, o3]) as usize;
        let tail = strtab.get(off..).unwrap_or(&[]);
        tail.split(|&b| b == 0).next().unwrap_or(&[])
    } else {
        name_field.split(|&b| b == 0).next().unwrap_or(&[])
    };
    std::str::from_utf8(raw_bytes).ok()
}

/// Returns `true` when a defined external COFF function `name` is a user C symbol eligible for `/EXPORT:`
///
/// so COBOL dynamic/static `CALL` (`GetProcAddress`) resolves companion C functions without `__declspec(dllexport)`.
///
/// # Arguments
///
/// * `name` - Decoded UTF-8 COFF symbol name.
#[must_use]
fn is_auto_exportable_coff_c_function(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['?', '@', '.'])
        && !name.starts_with("__")
        && !name.starts_with("coblang_rt_")
        && !matches!(
            name,
            "main" | "wmain" | "WinMain" | "wWinMain" | "DllMain" | "_DllMainCRTStartup"
        )
}

/// Extracts sorted, deduplicated user C function names defined in an `x86_64` or `aarch64` COFF `.obj` buffer.
///
/// Pure-COBOL COFF objects already carry `dllexport` directives on `__coblang_prog_*` symbols and have their
/// `__*` / `main` symbols excluded here, whereas companion `.c` objects compiled without `__declspec(dllexport)`
/// have their defined external function symbols surfaced for `/EXPORT:<sym>` linker forwarding (matching ELF
/// `-Wl,--export-dynamic` in-process `CALL` visibility and preventing `/OPT:REF` dead-stripping at `-O1..-Os`).
///
/// # Arguments
///
/// * `obj_bytes` - Raw `.obj` / `.o` file contents (non-COFF, archive, or bitcode buffers return an empty `Vec`).
#[must_use]
pub fn extract_coff_defined_c_exports(obj_bytes: &[u8]) -> Vec<String> {
    let Some((hdr, _)) = obj_bytes.split_first_chunk::<20>() else {
        return Vec::new();
    };
    let [
        m0,
        m1,
        _,
        _,
        _,
        _,
        _,
        _,
        p0,
        p1,
        p2,
        p3,
        n0,
        n1,
        n2,
        n3,
        _,
        _,
        _,
        _,
    ] = *hdr;
    let machine = u16::from_le_bytes([m0, m1]);
    if !matches!(machine, COFF_MACHINE_AMD64 | COFF_MACHINE_ARM64) {
        return Vec::new();
    }
    let symtab_off = u32::from_le_bytes([p0, p1, p2, p3]) as usize;
    let num_syms = u32::from_le_bytes([n0, n1, n2, n3]) as usize;
    let symtab_bytes_len = num_syms.saturating_mul(18);
    let Some(symtab_and_tail) = obj_bytes.get(symtab_off..) else {
        return Vec::new();
    };
    let Some((symtab_slice, tail)) = symtab_and_tail.split_at_checked(symtab_bytes_len) else {
        return Vec::new();
    };
    let strtab_slice = if let Some((sz_bytes, _)) = tail.split_first_chunk::<4>() {
        let sz = u32::from_le_bytes(*sz_bytes) as usize;
        tail.get(..sz).unwrap_or(tail)
    } else {
        &[]
    };

    let mut rest = symtab_slice;
    let mut skip_aux = 0usize;
    let mut exports = BTreeSet::new();
    while let Some((rec, next)) = rest.split_first_chunk::<18>() {
        rest = next;
        if skip_aux > 0 {
            skip_aux -= 1;
            continue;
        }
        let [
            s0,
            s1,
            s2,
            s3,
            s4,
            s5,
            s6,
            s7,
            _,
            _,
            _,
            _,
            sec0,
            sec1,
            ty0,
            ty1,
            storage_class,
            num_aux,
        ] = *rec;
        skip_aux = usize::from(num_aux);
        let section_number = i16::from_le_bytes([sec0, sec1]);
        let sym_type = u16::from_le_bytes([ty0, ty1]);
        if section_number <= 0
            || storage_class != COFF_STORAGE_CLASS_EXTERNAL
            || (sym_type & COFF_DTYPE_MASK) != COFF_DTYPE_FUNCTION
        {
            continue;
        }
        let name_bytes = [s0, s1, s2, s3, s4, s5, s6, s7];
        if let Some(sym_name) = decode_coff_symbol_name(&name_bytes, strtab_slice)
            && is_auto_exportable_coff_c_function(sym_name)
        {
            let _ignored = exports.insert(String::from(sym_name));
        }
    }
    exports.into_iter().collect()
}

/// Scans `object_paths` on disk and collects deduplicated user C function symbols from any COFF `.obj`/`.o` inputs.
///
/// # Arguments
///
/// * `object_paths` - Candidate object or library input paths passed to the Windows PE/COFF linker.
#[must_use]
pub fn collect_coff_object_c_exports(object_paths: &[PathBuf]) -> Vec<String> {
    let mut merged = BTreeSet::new();
    for path in object_paths {
        if let Ok(bytes) = std::fs::read(path) {
            for sym in extract_coff_defined_c_exports(&bytes) {
                let _ignored = merged.insert(sym);
            }
        }
    }
    merged.into_iter().collect()
}
