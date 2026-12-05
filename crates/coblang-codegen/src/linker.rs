//! Pure-safe system linker invocation builder for `-x` executables and `-m` shared modules.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use coblang_common::{
    CoblangError, LinkerFlavor, OptimizationLevel, Result, RuntimeLinkStrategy, StackReserveBytes,
    TargetArch,
};

/// Candidate filenames identifying a built `coblang_rt` runtime directory on Unix and Windows MSVC.
const RUNTIME_LIB_FILENAMES: [&str; 6] = [
    "libcoblang_rt.dylib",
    "libcoblang_rt.so",
    "libcoblang_rt.a",
    "coblang_rt.dll.lib",
    "coblang_rt.dll",
    "coblang_rt.lib",
];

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
                args.push(format!("/IMPLIB:{}.lib", self.output_path.display()));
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

/// Checks whether `dir` contains a built `libcoblang_rt` dynamic or static library.
///
/// # Arguments
///
/// * `dir` - Candidate directory path.
#[must_use]
pub fn has_runtime_lib(dir: &Path) -> bool {
    RUNTIME_LIB_FILENAMES
        .iter()
        .any(|name| dir.join(name).is_file())
}

/// Resolves the directory containing `libcoblang_rt.{dylib,so,a}`.
///
/// Searches `override_dir` (e.g. `COBLANG_RT_LIB_DIR`), then `exe_path`'s parent and grandparent
/// (`target/<profile>` vs `target/<profile>/deps`), then `fallback_dirs`.
///
/// # Arguments
///
/// * `override_dir` - Optional explicit directory from `COBLANG_RT_LIB_DIR`.
/// * `exe_path` - Optional current executable path (`std::env::current_exe().ok()`).
/// * `fallback_dirs` - Additional candidate directories (e.g. workspace `target/debug`).
///
/// # Errors
///
/// Returns [`CoblangError::LinkerInvocation`] if no candidate directory contains `libcoblang_rt`.
pub fn locate_runtime_lib_dir(
    override_dir: Option<&Path>,
    exe_path: Option<&Path>,
    fallback_dirs: &[PathBuf],
) -> Result<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(ov) = override_dir
        && has_runtime_lib(ov)
    {
        return Ok(ov.to_path_buf());
    }
    if let Some(ov) = override_dir {
        candidates.push(ov.to_path_buf());
    }
    if let Some(exe) = exe_path {
        for anc in exe.ancestors().skip(1).take(5) {
            candidates.push(anc.to_path_buf());
            candidates.push(anc.join("deps"));
            candidates.push(anc.join("lib"));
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
        for name in RUNTIME_LIB_FILENAMES {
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
        linker_bin: String::from("coblang-rt-locator"),
        exit_code: None,
        stderr: format!(
            "could not locate `libcoblang_rt` in: {}",
            searched.join(", ")
        ),
    })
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
pub fn invoke_system_linker(spec: &LinkerInvocationSpec) -> Result<()> {
    let _ = std::fs::remove_file(&spec.output_path);
    let args = spec.build_args();
    let output = Command::new(&spec.linker_bin)
        .args(&args)
        .output()
        .map_err(|err| CoblangError::LinkerInvocation {
            linker_bin: spec.linker_bin.clone(),
            exit_code: None,
            stderr: err.to_string(),
        })?;

    if !output.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: spec.linker_bin.clone(),
            exit_code: output.status.code(),
            stderr: format_combined_command_error(&output.stdout, &output.stderr),
        });
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("codesign")
            .args(["-f", "-s", "-"])
            .arg(&spec.output_path)
            .output();
    }
    Ok(())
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
    let _ = std::fs::remove_file(&spec.output_path);
    let args = spec.build_args();
    let output = Command::new(&spec.linker_bin)
        .args(&args)
        .output()
        .map_err(|err| CoblangError::LinkerInvocation {
            linker_bin: spec.linker_bin.clone(),
            exit_code: None,
            stderr: err.to_string(),
        })?;
    if !output.status.success() {
        return Err(CoblangError::LinkerInvocation {
            linker_bin: spec.linker_bin.clone(),
            exit_code: output.status.code(),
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
