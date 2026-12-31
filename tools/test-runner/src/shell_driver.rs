//! Sandboxed GNU Autotest (`.at`) CLI shell-driver transpiler and executor for `cobc` / `cobcrun` tests.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use coblang_common::{
    PointerByteWidth, Result, SuiteId, TargetOsFamily, TestManifest, WasmTargetTripleKind,
};

use crate::engine::{CompilerBackend, RawStepDisposition, RunnerConfig};
use crate::process::{CommandSpec, run_command_with_timeout};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';
/// Carriage-return character (`0x0D`).
const CR: char = '\u{000d}';
/// Horizontal tab character (`0x09`).
const TAB: char = '\u{0009}';
/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';
/// Double-quote character (`0x22`).
const DQ: char = '\u{0022}';
/// Backslash character (`0x5C`).
const BS: char = '\u{005c}';

/// Outcome of executing a sandboxed `.at` shell-driver test group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellDriverOutcome {
    /// No matching `.at` test group was applicable or available; fall back to `manifest.steps`.
    NotApplicable,
    /// Autotest returned status `77` (`AT_SKIP_IF` or platform skip).
    Skipped(String),
    /// Executed with a terminal [`RawStepDisposition`].
    Completed(RawStepDisposition),
}

/// Default wall-clock timeout in milliseconds for an entire `.at` CLI shell-driver group (`180 s`).
const SHELL_DRIVER_TIMEOUT_MS: u64 = 180_000;

/// Checks whether `manifest` targets the CLI shell-driver harness (`_driver_stub.cob`,
/// `used_binaries` CLI driver tests, or multi-step static-link `run_misc` tests).
///
/// # Arguments
///
/// * `manifest` - Declarative [`TestManifest`] under evaluation.
#[must_use]
pub fn is_shell_driver_candidate(manifest: &TestManifest) -> bool {
    if manifest.suite != SuiteId::GnuCobol {
        return false;
    }
    if manifest
        .files
        .iter()
        .any(|f| f.relative_path == "_driver_stub.cob")
    {
        return true;
    }
    if manifest.provenance.source_file == "tests/testsuite.src/used_binaries.at" {
        return manifest.id != "gnucobol/used_binaries/0002_compiler_warnings";
    }
    matches!(
        manifest.id.as_str(),
        "gnucobol/syn_misc/0064_copy_replacing_with_nothing"
            | "gnucobol/syn_misc/0146_error_handling_in_conditional_directives"
            | "gnucobol/run_misc/0032_dynamic_call_with_static_linking"
            | "gnucobol/run_misc/0033_static_call_with_static_linking"
            | "gnucobol/run_misc/0035_static_call_with_on_exception"
            | "gnucobol/run_misc/0101_resolve_execution_in_parallel_threads"
            | "gnucobol/run_misc/0149_stack_and_dump_feature"
            | "gnucobol/run_misc/0155_call_with_directory"
            | "gnucobol/run_file/0021_assign_with_cob_file_path"
            | "gnucobol/run_file/0046_system_routines_for_files_filename_mapping"
            | "gnucobol/run_file/0121_indexed_file_with_collation_on_group_key"
    )
}

/// Attempts to locate the `.upstream-cache/gnucobol/<source_file>` path for `manifest`.
///
/// # Arguments
///
/// * `manifest` - Test manifest carrying upstream provenance.
/// * `cache_root_override` - Optional explicit `.upstream-cache/gnucobol` directory for testing.
#[must_use]
pub fn resolve_upstream_at_path(
    manifest: &TestManifest,
    cache_root_override: Option<&Path>,
) -> Option<PathBuf> {
    let rel = manifest.provenance.source_file.as_str();
    if rel.is_empty()
        || !Path::new(rel)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("at"))
    {
        return None;
    }
    let root = cache_root_override.map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.upstream-cache/gnucobol"),
        Path::to_path_buf,
    );
    let full = root.join(rel);
    full.is_file().then_some(full)
}

/// Executes `manifest` via its upstream `.at` shell-driver group inside `sandbox` when applicable.
///
/// # Arguments
///
/// * `manifest` - Test manifest to execute.
/// * `config` - Active [`RunnerConfig`].
/// * `sandbox` - Isolated temporary directory for this test.
/// * `cache_root_override` - Optional override for `.upstream-cache/gnucobol`.
///
/// # Errors
///
/// Propagates filesystem or process-spawning errors.
pub fn try_execute_shell_driver(
    manifest: &TestManifest,
    config: &RunnerConfig,
    sandbox: &Path,
    cache_root_override: Option<&Path>,
) -> Result<ShellDriverOutcome> {
    let detected_rt = detect_workspace_runtime_lib_dir();
    try_execute_shell_driver_with_rt(
        manifest,
        config,
        sandbox,
        cache_root_override,
        detected_rt.as_deref(),
    )
}

/// Executes `manifest` via its `.at` shell-driver group with an explicit optional runtime library directory.
///
/// # Arguments
///
/// * `manifest` - Test manifest to execute.
/// * `config` - Active [`RunnerConfig`].
/// * `sandbox` - Isolated temporary directory for this test.
/// * `cache_root_override` - Optional override for `.upstream-cache/gnucobol`.
/// * `rt_lib_dir` - Optional directory containing `libcoblang_rt.{dylib,so}`.
///
/// # Errors
///
/// Propagates filesystem or process-spawning errors.
pub fn try_execute_shell_driver_with_rt(
    manifest: &TestManifest,
    config: &RunnerConfig,
    sandbox: &Path,
    cache_root_override: Option<&Path>,
    rt_lib_dir: Option<&Path>,
) -> Result<ShellDriverOutcome> {
    if matches!(config.backend, CompilerBackend::InProcessScaffold)
        || !is_shell_driver_candidate(manifest)
    {
        return Ok(ShellDriverOutcome::NotApplicable);
    }
    let Some(at_path) = resolve_upstream_at_path(manifest, cache_root_override) else {
        return Ok(ShellDriverOutcome::NotApplicable);
    };
    let at_text = std::fs::read_to_string(&at_path)?;
    let Some(group_body) = extract_at_setup_body(
        &at_text,
        &manifest.provenance.original_test_name,
        manifest.provenance.source_line,
    ) else {
        return Ok(ShellDriverOutcome::NotApplicable);
    };

    prepare_sandbox_shims_and_configs(sandbox, &config.backend, rt_lib_dir)?;
    let eff_cc = maybe_stage_cross_target_cc_shim(sandbox, &config.c_compiler, &config.backend)?;

    let mut state = AtTranspilerState {
        sandbox,
        next_id: 0,
    };
    let host_os = current_host_os_family();
    let is_wasm_target = is_wasm_cross_backend(&config.backend);
    let (ptr_width, direct_runner) = match &config.backend {
        CompilerBackend::InProcessCrossTarget {
            target_triple,
            runner_wrapper,
            ..
        } => (
            PointerByteWidth::from_target_triple(target_triple),
            runner_wrapper
                .as_ref()
                .map(crate::engine::RunnerWrapper::to_command_string),
        ),
        _ => (PointerByteWidth::default(), None),
    };
    let mut script = build_shell_preamble_for_target_mode(
        &eff_cc,
        host_os,
        is_wasm_target,
        ptr_width,
        direct_runner.as_deref(),
    );
    transpile_at_fragment(&group_body, &mut state, &mut script)?;
    let _ignored = write!(script, "{LF}exit 0{LF}");

    let script_path = sandbox.join("_coblang_at_driver.sh");
    std::fs::write(&script_path, script.as_bytes())?;

    let env_vars = build_sandbox_env(sandbox, rt_lib_dir, &config.backend);
    let sh_prog = resolve_host_posix_shell();
    let sh_args = vec![String::from("_coblang_at_driver.sh")];
    let out = run_command_with_timeout(
        &CommandSpec {
            program: &sh_prog,
            args: &sh_args,
            cwd: sandbox,
            env: &env_vars,
            stdin_bytes: &[],
            timeout_ms: SHELL_DRIVER_TIMEOUT_MS,
            use_pty: false,
        },
        &manifest.id,
    )?;

    Ok(classify_shell_driver_output(&out))
}

/// Returns the compile-time [`TargetOsFamily`] of the host platform.
#[must_use]
const fn current_host_os_family() -> TargetOsFamily {
    crate::HOST_OS_FAMILY
}

/// Resolves the host POSIX shell binary (`/bin/sh` on Unix, Git for Windows / MSYS2 `sh.exe` on Windows).
#[must_use]
pub(crate) fn resolve_host_posix_shell() -> PathBuf {
    let ov = std::env::var("COBLANG_SH_BIN").ok();
    let path_os = std::env::var_os("PATH");
    resolve_posix_shell_from(
        ov.as_deref(),
        path_os.as_deref(),
        current_host_os_family(),
        &Path::is_file,
    )
}

/// Pure cross-platform POSIX shell discovery helper (`COBLANG_SH_BIN`, Git Bash / MSYS2 `sh.exe`, `PATH`, or `/bin/sh`).
///
/// # Arguments
///
/// * `env_override` - Optional `COBLANG_SH_BIN` override string.
/// * `path_var` - Optional `PATH` environment string.
/// * `host_os` - Target [`TargetOsFamily`].
/// * `is_file_fn` - Predicate checking regular file existence.
#[must_use]
pub fn resolve_posix_shell_from(
    env_override: Option<&str>,
    path_var: Option<&OsStr>,
    host_os: TargetOsFamily,
    is_file_fn: &dyn Fn(&Path) -> bool,
) -> PathBuf {
    if let Some(ov) = env_override.filter(|s| !s.is_empty()) {
        let p = PathBuf::from(ov);
        if is_file_fn(&p) {
            return p;
        }
    }
    if host_os == TargetOsFamily::Windows {
        for cand in [
            r"C:\Program Files\Git\usr\bin\sh.exe",
            r"C:\Program Files\Git\bin\sh.exe",
            r"C:\Program Files (x86)\Git\usr\bin\sh.exe",
            r"C:\Program Files (x86)\Git\bin\sh.exe",
            r"C:\msys64\usr\bin\sh.exe",
        ] {
            let p = PathBuf::from(cand);
            if is_file_fn(&p) {
                return p;
            }
        }
        if let Some(raw_p) = path_var {
            for dir in std::env::split_paths(raw_p) {
                let cand = dir.join("sh.exe");
                if is_file_fn(&cand) {
                    return cand;
                }
            }
        }
        return PathBuf::from("sh.exe");
    }
    PathBuf::from("/bin/sh")
}

/// Appends `shell_prog`'s parent directory to a Windows `';'`-delimited `base_path` when
/// `shell_prog` is a POSIX shell (`sh.exe`, `bash.exe`, `sh`, or `bash`) with a non-empty directory.
///
/// Appending `/usr/bin` (`C:\Program Files\Git\usr\bin`) at the **end** of `PATH` ensures POSIX
/// utilities (`sleep`, `dd`, `sed`, `grep`, `cygpath`) resolve under Windows PowerShell CI
/// without shadowing Visual Studio's PE/COFF `link.exe` earlier in `PATH`.
///
/// # Arguments
///
/// * `shell_prog` - Executable path passed to `Command::new`.
/// * `base_path` - Existing Windows `PATH` string.
#[must_use]
pub fn append_windows_posix_shell_dir_to_path(shell_prog: &Path, base_path: &str) -> String {
    let raw = shell_prog.to_string_lossy();
    let sep_idx = raw.rfind(['/', BS]);
    let file_part = sep_idx.map_or_else(|| raw.as_ref(), |idx| raw.get(idx + 1..).unwrap_or(""));
    let is_posix_sh = file_part.eq_ignore_ascii_case("sh.exe")
        || file_part.eq_ignore_ascii_case("bash.exe")
        || file_part.eq_ignore_ascii_case("sh")
        || file_part.eq_ignore_ascii_case("bash");
    let Some(dir_part) = sep_idx
        .and_then(|idx| raw.get(..idx))
        .filter(|dir| is_posix_sh && !dir.is_empty())
    else {
        return String::from(base_path);
    };
    if base_path.is_empty() {
        String::from(dir_part)
    } else {
        format!("{base_path};{dir_part}")
    }
}

/// Maps the `/bin/sh` subprocess [`crate::process::ProcessOutput`] into [`ShellDriverOutcome`].
///
/// # Arguments
///
/// * `out` - Captured shell driver process output.
#[must_use]
pub fn classify_shell_driver_output(out: &crate::process::ProcessOutput) -> ShellDriverOutcome {
    if out.timed_out {
        return ShellDriverOutcome::Completed(RawStepDisposition::HardCrashOrTimeout(
            String::from("CLI shell-driver timed out"),
        ));
    }
    if let Some(sig) = out.signal {
        return ShellDriverOutcome::Completed(RawStepDisposition::HardCrashOrTimeout(format!(
            "CLI shell-driver terminated by signal {sig}"
        )));
    }
    match out.exit_code {
        Some(0) => ShellDriverOutcome::Completed(RawStepDisposition::Passed),
        Some(77) => {
            let note = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let reason = if note.is_empty() {
                String::from("Autotest group skipped (exit 77)")
            } else {
                note
            };
            ShellDriverOutcome::Skipped(reason)
        }
        code => {
            let err_txt = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            let msg = if err_txt.is_empty() {
                format!("CLI shell-driver failed with exit {code:?}")
            } else {
                err_txt
            };
            ShellDriverOutcome::Completed(RawStepDisposition::AssertionFailed(msg))
        }
    }
}

/// Clean-room `dlmopen` compatibility header staged for non-glibc POSIX platforms.
const DLMOPEN_COMPAT_SHIM_H: &str = concat!(
    "/* Clean-room dlmopen compatibility shim for non-glibc POSIX platforms. */\n",
    "#if !defined(__GLIBC__)\n",
    "#include <dlfcn.h>\n",
    "#include <pthread.h>\n",
    "#ifndef LM_ID_NEWLM\n",
    "#define LM_ID_NEWLM (-1L)\n",
    "#endif\n",
    "static pthread_mutex_t __coblang_dlm_mtx = PTHREAD_MUTEX_INITIALIZER;\n",
    "static inline void *__coblang_dlmopen(long lmid, const char *path, int flags) {\n",
    "    (void)lmid;\n",
    "    pthread_mutex_lock(&__coblang_dlm_mtx);\n",
    "    void *h = dlopen(path, flags);\n",
    "    if (!h) { pthread_mutex_unlock(&__coblang_dlm_mtx); }\n",
    "    return h;\n",
    "}\n",
    "static inline int __coblang_dlmclose(void *h) {\n",
    "    int rc = dlclose(h);\n",
    "    pthread_mutex_unlock(&__coblang_dlm_mtx);\n",
    "    return rc;\n",
    "}\n",
    "#define dlmopen __coblang_dlmopen\n",
    "#define dlclose __coblang_dlmclose\n",
    "#endif\n",
);

/// Clean-room Win32 `unistd.h` stub staged for `GnuCOBOL` autotest companion C sources.
const WIN_POSIX_UNISTD_H: &str =
    "/* Clean-room Win32 unistd.h stub for GnuCOBOL autotest companion C sources. */\n";

/// Clean-room Win32 `pthread.h` shim mapping `pthread_create`/`pthread_join` onto Win32 threads.
const WIN_POSIX_PTHREAD_H: &str = concat!(
    "#ifndef COBLANG_WIN_POSIX_PTHREAD_H\n",
    "#define COBLANG_WIN_POSIX_PTHREAD_H\n",
    "#ifndef WIN32_LEAN_AND_MEAN\n",
    "#define WIN32_LEAN_AND_MEAN\n",
    "#endif\n",
    "#include <windows.h>\n",
    "#include <stdlib.h>\n",
    "typedef HANDLE pthread_t;\n",
    "struct __cob_win_pt_ctx { void *(*start_fn)(void *); void *arg; };\n",
    "static DWORD WINAPI __cob_win_pt_tramp(LPVOID raw) {\n",
    "    struct __cob_win_pt_ctx *ctx = (struct __cob_win_pt_ctx *)raw;\n",
    "    void *(*fn)(void *) = ctx->start_fn;\n",
    "    void *a = ctx->arg;\n",
    "    free(ctx);\n",
    "    (void)fn(a);\n",
    "    return 0;\n",
    "}\n",
    "static inline long pthread_self(void) { return (long)GetCurrentThreadId(); }\n",
    "static inline int pthread_create(pthread_t *t, const void *at, void *(*fn)(void *), void *a) {\n",
    "    (void)at;\n",
    "    struct __cob_win_pt_ctx *ctx = (struct __cob_win_pt_ctx *)malloc(sizeof(*ctx));\n",
    "    if (!ctx) { return 11; }\n",
    "    ctx->start_fn = fn;\n",
    "    ctx->arg = a;\n",
    "    HANDLE h = CreateThread(NULL, 0, __cob_win_pt_tramp, ctx, 0, NULL);\n",
    "    if (!h) { free(ctx); return 11; }\n",
    "    *t = h;\n",
    "    return 0;\n",
    "}\n",
    "static inline int pthread_join(pthread_t t, void **rv) {\n",
    "    (void)rv;\n",
    "    WaitForSingleObject(t, INFINITE);\n",
    "    CloseHandle(t);\n",
    "    return 0;\n",
    "}\n",
    "#endif\n",
);

/// Clean-room Win32 `dlfcn.h` shim serializing `dlmopen`/`dlsym`/`dlclose` onto `coblang_rt.dll`.
const WIN_POSIX_DLFCN_H: &str = concat!(
    "#ifndef COBLANG_WIN_POSIX_DLFCN_H\n",
    "#define COBLANG_WIN_POSIX_DLFCN_H\n",
    "#ifndef WIN32_LEAN_AND_MEAN\n",
    "#define WIN32_LEAN_AND_MEAN\n",
    "#endif\n",
    "#include <windows.h>\n",
    "#include <stdint.h>\n",
    "#include <string.h>\n",
    "#define LM_ID_NEWLM (-1L)\n",
    "#define RTLD_NOW 2\n",
    "static SRWLOCK __coblang_dlm_srw = SRWLOCK_INIT;\n",
    "static inline const char *dlerror(void) { return \"Win32 dynamic loader error\"; }\n",
    "static inline void *dlmopen(long lmid, const char *path, int flags) {\n",
    "    (void)lmid;\n",
    "    (void)flags;\n",
    "    AcquireSRWLockExclusive(&__coblang_dlm_srw);\n",
    "    const char *actual = (path && strcmp(path, \"libcob.dll\") == 0 &&\n",
    "        GetFileAttributesA(\"coblang_rt.dll\") != INVALID_FILE_ATTRIBUTES)\n",
    "        ? \"coblang_rt.dll\" : path;\n",
    "    HMODULE h = LoadLibraryA(actual);\n",
    "    if (h) {\n",
    "        HMODULE pinned = NULL;\n",
    "        (void)GetModuleHandleExA(0x00000001U, actual, &pinned);\n",
    "    } else {\n",
    "        ReleaseSRWLockExclusive(&__coblang_dlm_srw);\n",
    "    }\n",
    "    return (void *)h;\n",
    "}\n",
    "static inline void *dlsym(void *handle, const char *symbol) {\n",
    "    return (void *)(uintptr_t)GetProcAddress((HMODULE)handle, symbol);\n",
    "}\n",
    "static inline int dlclose(void *handle) {\n",
    "    BOOL ok = FreeLibrary((HMODULE)handle);\n",
    "    ReleaseSRWLockExclusive(&__coblang_dlm_srw);\n",
    "    return ok ? 0 : -1;\n",
    "}\n",
    "#endif\n",
);

/// Writes `_coblang_bin/{cobc,cobcrun}` wrapper scripts and `_coblang_cfg/{runtime.cfg,runtime_empty.cfg}`.
///
/// # Arguments
///
/// * `sandbox` - Sandbox directory.
/// * `backend` - Active [`CompilerBackend`].
/// * `rt_lib_dir` - Optional directory containing `libcoblang_rt.{dylib,so}`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::Io`] on filesystem write failure.
fn prepare_sandbox_shims_and_configs(
    sandbox: &Path,
    backend: &CompilerBackend,
    rt_lib_dir: Option<&Path>,
) -> Result<()> {
    let bin_dir = sandbox.join("_coblang_bin");
    std::fs::create_dir_all(&bin_dir)?;
    let cfg_dir = sandbox.join("_coblang_cfg");
    std::fs::create_dir_all(cfg_dir.join("win_posix"))?;
    let empty_cfg = format!("# empty runtime cfg{LF}");
    for preset in [
        "runtime_empty.cfg",
        "runtime.cfg",
        "default.conf",
        "cobol85.conf",
        "cobol2002.conf",
        "cobol2014.conf",
        "ibm.conf",
        "mf.conf",
        "bs2000.conf",
        "acu.conf",
        "xopen.conf",
        "rm.conf",
        "mvs.conf",
        "ibm-strict.conf",
        "mf-strict.conf",
        "acu-strict.conf",
        "bs2000-strict.conf",
        "rm-strict.conf",
        "mvs-strict.conf",
        "strict.conf",
        "lax.conf-inc",
    ] {
        std::fs::write(cfg_dir.join(preset), empty_cfg.as_bytes())?;
    }
    for (rel_hdr, hdr_text) in [
        ("dlmopen_compat.h", DLMOPEN_COMPAT_SHIM_H),
        ("win_posix/unistd.h", WIN_POSIX_UNISTD_H),
        ("win_posix/pthread.h", WIN_POSIX_PTHREAD_H),
        ("win_posix/dlfcn.h", WIN_POSIX_DLFCN_H),
    ] {
        std::fs::write(cfg_dir.join(rel_hdr), hdr_text.as_bytes())?;
    }
    write_sandbox_compiler_shims(&bin_dir, &cfg_dir, backend)?;
    if let Some(rt_dir) = rt_lib_dir {
        stage_runtime_aliases(rt_dir, sandbox);
    }
    Ok(())
}

/// Emits `_coblang_bin/cobc` and `_coblang_bin/cobcrun` wrapper scripts inside a shell-driver sandbox.
///
/// # Arguments
///
/// * `bin_dir` - Sandbox `_coblang_bin` directory.
/// * `cfg_dir` - Sandbox `_coblang_cfg` directory.
/// * `backend` - Active [`CompilerBackend`].
///
/// # Errors
///
/// Propagates wrapper script write errors.
fn write_sandbox_compiler_shims(
    bin_dir: &Path,
    cfg_dir: &Path,
    backend: &CompilerBackend,
) -> Result<()> {
    let (cobc_exec, cobcrun_exec) = resolve_shim_exec_lines(backend);
    if let CompilerBackend::InProcessCrossTarget {
        target_triple,
        wasm_sysroot,
        ..
    } = backend
        && WasmTargetTripleKind::parse_triple(target_triple).is_ok()
    {
        let sysroot_str = wasm_sysroot
            .as_ref()
            .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
        std::fs::write(
            cfg_dir.join("wasm_target.txt"),
            format!("{target_triple}{LF}{sysroot_str}{LF}").as_bytes(),
        )?;
        let wasm_exec_path = bin_dir.join("coblang-wasm-exec");
        write_executable_script(
            &wasm_exec_path,
            &format!("#!/bin/sh{LF}exec {cobcrun_exec} --wasm-run-cmd {DQ}$@{DQ}{LF}"),
        )?;
        let q_triple = shell_single_quote(target_triple);
        let q_sysroot = shell_single_quote(&sysroot_str);
        let q_exec = shell_single_quote(&wasm_exec_path.to_string_lossy());
        write_executable_script(
            &bin_dir.join("cobc"),
            &format!(
                "#!/bin/sh{LF}exec {cobc_exec} --wasm-shell-wrapper {q_triple} {q_sysroot} {q_exec} {DQ}$@{DQ}{LF}"
            ),
        )?;
    } else if let CompilerBackend::InProcessCrossTarget { target_triple, .. } = backend {
        let q_triple = shell_single_quote(target_triple);
        write_executable_script(
            &bin_dir.join("cobc"),
            &format!("#!/bin/sh{LF}exec {cobc_exec} --target={q_triple} {DQ}$@{DQ}{LF}"),
        )?;
    } else {
        write_executable_script(
            &bin_dir.join("cobc"),
            &format!("#!/bin/sh{LF}exec {cobc_exec} {DQ}$@{DQ}{LF}"),
        )?;
    }
    write_executable_script(
        &bin_dir.join("cobcrun"),
        &format!("#!/bin/sh{LF}exec {cobcrun_exec} {DQ}$@{DQ}{LF}"),
    )
}

/// Emits `_coblang_bin/target-cc` when `backend` targets a non-WASM cross-ISA triple and `c_compiler`
/// is a multi-target `clang`/`cc` driver requiring `--target=<triple>`.
///
/// # Arguments
///
/// * `sandbox` - Per-test sandbox directory.
/// * `c_compiler` - Configured C compiler executable path.
/// * `backend` - Active [`CompilerBackend`].
///
/// # Errors
///
/// Propagates wrapper script write errors.
pub fn maybe_stage_cross_target_cc_shim(
    sandbox: &Path,
    c_compiler: &Path,
    backend: &CompilerBackend,
) -> Result<PathBuf> {
    if let CompilerBackend::InProcessCrossTarget { target_triple, .. } = backend
        && WasmTargetTripleKind::parse_triple(target_triple).is_err()
        && let Some(tflag) = crate::process::c_compiler_target_flag(c_compiler, Some(target_triple))
    {
        let shim_path = sandbox.join("_coblang_bin").join("target-cc");
        let q_cc = shell_single_quote(&c_compiler.to_string_lossy());
        let q_flag = shell_single_quote(&tflag);
        write_executable_script(
            &shim_path,
            &format!("#!/bin/sh{LF}exec {q_cc} {q_flag} {DQ}$@{DQ}{LF}"),
        )?;
        return Ok(shim_path);
    }
    Ok(c_compiler.to_path_buf())
}

/// Stages `libcob.{so,dylib}` / `coblang_rt.dll` aliases inside `sandbox` without requiring privileged Windows symlinks.
///
/// # Arguments
///
/// * `rt_dir` - Directory containing the built `coblang_rt` shared library.
/// * `sandbox` - Per-test sandbox directory.
pub fn stage_runtime_aliases(rt_dir: &Path, sandbox: &Path) {
    for (src_name, dst_name) in [
        ("libcoblang_rt.so", "libcob.so"),
        ("libcoblang_rt.dylib", "libcob.dylib"),
        ("coblang_rt.dll", "coblang_rt.dll"),
        ("coblang_rt.dll", "libcob.dll"),
    ] {
        let src = rt_dir.join(src_name);
        let dst = sandbox.join(dst_name);
        if src.is_file() && !dst.exists() {
            stage_file_link_or_copy(&src, &dst);
        }
    }
}

/// Links `src` to `dst` (`symlink` on Unix, unprivileged `hard_link` with `copy` fallback on Windows / cross-device).
///
/// # Arguments
///
/// * `src` - Existing source file path.
/// * `dst` - Destination alias path.
pub fn stage_file_link_or_copy(src: &Path, dst: &Path) {
    #[cfg(unix)]
    if std::os::unix::fs::symlink(src, dst).is_ok() {
        return;
    }
    stage_hardlink_or_copy(src, dst);
}

/// Stages `src` to `dst` via unprivileged `hard_link` with `copy` fallback.
///
/// # Arguments
///
/// * `src` - Existing source file path.
/// * `dst` - Destination alias path.
pub fn stage_hardlink_or_copy(src: &Path, dst: &Path) {
    if std::fs::hard_link(src, dst).is_err() {
        let _ignored = std::fs::copy(src, dst);
    }
}

/// Writes `content` to `path` and marks it executable (`0o755` on Unix).
///
/// # Arguments
///
/// * `path` - Script path to create.
/// * `content` - Shell script contents.
///
/// # Errors
///
/// Propagates filesystem write or permission errors.
fn write_executable_script(path: &Path, content: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, content.as_bytes())
            .and_then(|()| std::fs::metadata(path))
            .and_then(|meta| {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(path, perms)
            })
            .map_err(From::from)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, content.as_bytes()).map_err(From::from)
    }
}

/// Builds shell `exec` command prefixes for `cobc` and `cobcrun` matching `backend`.
///
/// # Arguments
///
/// * `backend` - Active [`CompilerBackend`].
#[must_use]
pub fn resolve_shim_exec_lines(backend: &CompilerBackend) -> (String, String) {
    match backend {
        CompilerBackend::External {
            compiler_bin,
            cobcrun_bin,
            ..
        } => {
            let c_bin = shell_single_quote(&compiler_bin.to_string_lossy());
            let r_bin = cobcrun_bin.as_ref().map_or_else(
                || String::from("cobcrun"),
                |p| shell_single_quote(&p.to_string_lossy()),
            );
            (c_bin, r_bin)
        }
        CompilerBackend::CoblangCompiled { compiler_bin, .. } => {
            if let Some(dir) = compiler_bin.parent() {
                for ext in ["", ".exe"] {
                    let cobc_s = dir.join(format!("cobc-shim{ext}"));
                    let cobcrun_s = dir.join(format!("cobcrun-shim{ext}"));
                    if cobc_s.is_file() && cobcrun_s.is_file() {
                        return (
                            shell_single_quote(&cobc_s.to_string_lossy()),
                            shell_single_quote(&cobcrun_s.to_string_lossy()),
                        );
                    }
                }
            }
            embedded_current_exe_shims()
        }
        CompilerBackend::InProcessCompiler
        | CompilerBackend::InProcessCrossTarget { .. }
        | CompilerBackend::InProcessScaffold => embedded_current_exe_shims(),
    }
}

/// Resolves sibling `cobc-shim`/`cobcrun-shim` or `coblang-test` binaries from `std::env::current_exe()`.
#[must_use]
fn embedded_current_exe_shims() -> (String, String) {
    let exe = std::env::current_exe().ok();
    resolve_embedded_shims_from(exe.as_deref())
}

/// Resolves sibling `cobc-shim`/`cobcrun-shim` or `coblang-test` binaries relative to `exe`,
/// falling back to `exe __cobc*-shim` or `"cobc-shim"` / `"cobcrun-shim"`.
///
/// # Arguments
///
/// * `exe` - Optional path of the running test/runner executable.
#[must_use]
pub fn resolve_embedded_shims_from(exe: Option<&Path>) -> (String, String) {
    let Some(exe) = exe else {
        return (String::from("cobc-shim"), String::from("cobcrun-shim"));
    };
    for anc in exe.ancestors().skip(1).take(7) {
        for d in [anc.to_path_buf(), anc.join("debug")] {
            for ext in ["", ".exe"] {
                let cobc_s = d.join(format!("cobc-shim{ext}"));
                let cobcrun_s = d.join(format!("cobcrun-shim{ext}"));
                if cobc_s.is_file() && cobcrun_s.is_file() {
                    return (
                        shell_single_quote(&cobc_s.to_string_lossy()),
                        shell_single_quote(&cobcrun_s.to_string_lossy()),
                    );
                }
                let runner_bin = d.join(format!("coblang-test{ext}"));
                if runner_bin.is_file() {
                    let quoted = shell_single_quote(&runner_bin.to_string_lossy());
                    return (
                        format!("{quoted} __cobc-shim"),
                        format!("{quoted} __cobcrun-shim"),
                    );
                }
            }
        }
    }
    let quoted_exe = shell_single_quote(&exe.to_string_lossy());
    (
        format!("{quoted_exe} __cobc-shim"),
        format!("{quoted_exe} __cobcrun-shim"),
    )
}

/// Returns `true` when `backend` cross-compiles to a WebAssembly target triple (`wasm32-*` / `wasm64-*`).
///
/// # Arguments
///
/// * `backend` - Active [`CompilerBackend`].
#[must_use]
pub fn is_wasm_cross_backend(backend: &CompilerBackend) -> bool {
    matches!(
        backend,
        CompilerBackend::InProcessCrossTarget { target_triple, .. }
            if WasmTargetTripleKind::parse_triple(target_triple).is_ok()
    )
}

/// Builds the environment variable vector passed to `/bin/sh` inside `sandbox`.
///
/// # Arguments
///
/// * `sandbox` - Sandbox root directory.
/// * `rt_lib_dir` - Optional directory containing `libcoblang_rt.{dylib,so}`.
/// * `backend` - Active [`CompilerBackend`].
#[must_use]
fn build_sandbox_env(
    sandbox: &Path,
    rt_lib_dir: Option<&Path>,
    backend: &CompilerBackend,
) -> Vec<(String, String)> {
    let fallback_path = String::from("/usr/bin:/bin");
    let ambient_path = std::env::var("PATH").unwrap_or(fallback_path);
    let mut env_vars = build_sandbox_env_for_os_and_target(
        sandbox,
        rt_lib_dir,
        &ambient_path,
        current_host_os_family(),
        is_wasm_cross_backend(backend),
    );
    append_cross_isa_sandbox_env(&mut env_vars, backend, &|k| std::env::var(k).ok());
    env_vars
}

/// Forwards cross-ISA compiler, `target_cobcrun_session`, and QEMU user-mode environment variables
/// into `env_vars` for `.at` shell-driver sandboxes.
///
/// # Arguments
///
/// * `env_vars` - Mutable sandbox environment list.
/// * `backend` - Active [`CompilerBackend`].
/// * `env_lookup` - Ambient environment variable lookup callback.
pub fn append_cross_isa_sandbox_env(
    env_vars: &mut Vec<(String, String)>,
    backend: &CompilerBackend,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) {
    for key in [
        "COBLANG_TARGET_COBCRUN_SESSION",
        "COBLANG_TARGET_CC",
        "COBLANG_RUNNER_WRAPPER",
        "QEMU_LD_PREFIX",
        "COBLANG_WASMTIME",
        "COBLANG_WASM_TOOLS",
        "COBLANG_WASM_OPT",
        "COBLANG_WASI_P2_ADAPTER",
        "COBLANG_CLANG",
        "COBLANG_WASM_LD",
    ] {
        if let Some(val) = env_lookup(key).filter(|s| !s.trim().is_empty()) {
            env_vars.push((String::from(key), val));
        }
    }
    if let CompilerBackend::InProcessCrossTarget {
        runner_wrapper: Some(wrapper),
        ..
    } = backend
    {
        if !env_vars.iter().any(|(k, _)| k == "COBLANG_RUNNER_WRAPPER") {
            env_vars.push((
                String::from("COBLANG_RUNNER_WRAPPER"),
                wrapper.to_command_string(),
            ));
        }
        if let Some(ld_pfx) = wrapper.qemu_ld_prefix()
            && !env_vars.iter().any(|(k, _)| k == "QEMU_LD_PREFIX")
        {
            env_vars.push((String::from("QEMU_LD_PREFIX"), String::from(ld_pfx)));
        }
    }
}

/// Pure cross-platform environment builder for `.at` shell-driver sandboxes.
///
/// # Arguments
///
/// * `sandbox` - Sandbox root directory.
/// * `rt_lib_dir` - Optional directory containing `libcoblang_rt.{dylib,so}` or `coblang_rt.dll`.
/// * `ambient_path` - Ambient `PATH` string.
/// * `host_os` - Target [`TargetOsFamily`].
#[must_use]
pub fn build_sandbox_env_for_os(
    sandbox: &Path,
    rt_lib_dir: Option<&Path>,
    ambient_path: &str,
    host_os: TargetOsFamily,
) -> Vec<(String, String)> {
    build_sandbox_env_for_os_and_target(sandbox, rt_lib_dir, ambient_path, host_os, false)
}

/// Pure cross-platform environment builder for `.at` shell-driver sandboxes parameterized by
/// host [`TargetOsFamily`] and whether the target uses WebAssembly/POSIX artifact extensions.
///
/// # Arguments
///
/// * `sandbox` - Sandbox root directory.
/// * `rt_lib_dir` - Optional directory containing `libcoblang_rt.{dylib,so}` or `coblang_rt.dll`.
/// * `ambient_path` - Ambient `PATH` string.
/// * `host_os` - Host [`TargetOsFamily`].
/// * `is_wasm_target` - `true` when cross-compiling to WebAssembly (`COB_EXE_EXT=""`, `COB_MODULE_EXT="so"`).
#[must_use]
pub fn build_sandbox_env_for_os_and_target(
    sandbox: &Path,
    rt_lib_dir: Option<&Path>,
    ambient_path: &str,
    host_os: TargetOsFamily,
    is_wasm_target: bool,
) -> Vec<(String, String)> {
    let bin_dir = sandbox.join("_coblang_bin");
    let cfg_dir = sandbox.join("_coblang_cfg");
    let path_sep = if host_os == TargetOsFamily::Windows {
        ';'
    } else {
        ':'
    };
    let path_val = if host_os == TargetOsFamily::Windows {
        rt_lib_dir.map_or_else(
            || {
                format!(
                    "{}{path_sep}{}{path_sep}{ambient_path}",
                    bin_dir.display(),
                    sandbox.display()
                )
            },
            |rt_dir| {
                format!(
                    "{}{path_sep}{}{path_sep}{}{path_sep}{ambient_path}",
                    bin_dir.display(),
                    sandbox.display(),
                    rt_dir.display()
                )
            },
        )
    } else {
        format!("{}{path_sep}{ambient_path}", bin_dir.display())
    };
    let mut env_vars = vec![
        (String::from("PATH"), path_val),
        (
            String::from("COB_CONFIG_DIR"),
            cfg_dir.to_string_lossy().into_owned(),
        ),
        (
            String::from("COB_RUNTIME_CONFIG"),
            cfg_dir
                .join("runtime_empty.cfg")
                .to_string_lossy()
                .into_owned(),
        ),
        (String::from("LC_ALL"), String::from("C")),
    ];
    if host_os == TargetOsFamily::Windows && !is_wasm_target {
        env_vars.push((String::from("COB_EXE_EXT"), String::from(".exe")));
        env_vars.push((String::from("COB_MODULE_EXT"), String::from("dll")));
        env_vars.push((String::from("COB_OBJECT_EXT"), String::from("obj")));
    }
    if let Some(rt_dir) = rt_lib_dir {
        let rt_s = rt_dir.to_string_lossy().into_owned();
        let lib_search = format!("{}{path_sep}{rt_s}", sandbox.display());
        env_vars.push((String::from("COBLANG_RT_LIB_DIR"), rt_s));
        env_vars.push((String::from("DYLD_LIBRARY_PATH"), lib_search.clone()));
        env_vars.push((String::from("LD_LIBRARY_PATH"), lib_search));
    }
    env_vars.push((
        String::from("GLIBC_TUNABLES"),
        String::from("glibc.rtld.optional_static_tls=4096"),
    ));
    env_vars.push((String::from("COB_STACKTRACE"), String::from("0")));
    env_vars
}

/// Locates the directory containing `libcoblang_rt.{dylib,so}` / `coblang_rt.dll` from ambient environment and executable ancestors.
#[must_use]
pub(crate) fn detect_workspace_runtime_lib_dir() -> Option<PathBuf> {
    let env_ov = std::env::var("COBLANG_RT_LIB_DIR").ok();
    let exe = std::env::current_exe().ok();
    detect_runtime_lib_dir_from(
        env_ov.as_deref(),
        exe.as_deref(),
        Path::new(env!("CARGO_MANIFEST_DIR")),
    )
}

/// Pure helper locating `libcoblang_rt.{dylib,so}` across `env_override`, `exe` ancestors, and `manifest_dir`.
///
/// # Arguments
///
/// * `env_override` - Optional `COBLANG_RT_LIB_DIR` value.
/// * `exe` - Optional current executable path.
/// * `manifest_dir` - Crate manifest directory.
#[must_use]
pub fn detect_runtime_lib_dir_from(
    env_override: Option<&str>,
    exe: Option<&Path>,
    manifest_dir: &Path,
) -> Option<PathBuf> {
    if let Some(ov) = env_override {
        let p = PathBuf::from(ov);
        if p.is_dir() {
            return Some(p);
        }
    }
    let mut candidates = Vec::new();
    if let Some(exe_path) = exe {
        for anc in exe_path.ancestors().skip(1).take(7) {
            candidates.push(anc.to_path_buf());
            candidates.push(anc.join("debug"));
            for entry in std::fs::read_dir(anc.join("build").join("coblang-rt-abi"))
                .into_iter()
                .flatten()
                .flatten()
            {
                candidates.push(entry.path().join("out"));
            }
        }
    }
    let root = manifest_dir.join("../..");
    candidates.push(root.join("target/debug"));
    candidates.push(root.join("target/release"));
    candidates.push(root.join("target/llvm-cov-target/debug"));
    candidates.into_iter().find(|d| {
        d.join("libcoblang_rt.dylib").is_file()
            || d.join("libcoblang_rt.so").is_file()
            || d.join("coblang_rt.dll").is_file()
            || d.join("coblang_rt.dll.lib").is_file()
    })
}

/// Emits the Autotest-compatible POSIX shell preamble defining `$COBC`, `$COBCRUN`, `$COMPILE*`, etc.
///
/// # Arguments
///
/// * `c_compiler` - Host C compiler path.
/// * `host_os` - Target [`TargetOsFamily`].
#[must_use]
pub fn build_shell_preamble_for_os(c_compiler: &Path, host_os: TargetOsFamily) -> String {
    build_shell_preamble_for_target(c_compiler, host_os, PointerByteWidth::default())
}

/// Emits the Autotest-compatible POSIX shell preamble parameterized by target [`PointerByteWidth`].
///
/// # Arguments
///
/// * `c_compiler` - Host C compiler path.
/// * `host_os` - Target [`TargetOsFamily`].
/// * `ptr_width` - Target machine [`PointerByteWidth`] (`Bytes4` or `Bytes8`).
#[must_use]
pub fn build_shell_preamble_for_target(
    c_compiler: &Path,
    host_os: TargetOsFamily,
    ptr_width: PointerByteWidth,
) -> String {
    build_shell_preamble_for_target_with_runner(c_compiler, host_os, ptr_width, None)
}

/// Emits the Autotest-compatible POSIX shell preamble parameterized by target [`PointerByteWidth`]
/// and optional cross-ISA `COBCRUN_DIRECT` execution wrapper.
///
/// # Arguments
///
/// * `c_compiler` - Host or target-shim C compiler path.
/// * `host_os` - Target [`TargetOsFamily`].
/// * `ptr_width` - Target machine [`PointerByteWidth`] (`Bytes4` or `Bytes8`).
/// * `direct_runner` - Optional `COBCRUN_DIRECT` command prefix (e.g. `"qemu-s390x -L /usr/s390x-linux-gnu"`).
#[must_use]
pub fn build_shell_preamble_for_target_with_runner(
    c_compiler: &Path,
    host_os: TargetOsFamily,
    ptr_width: PointerByteWidth,
    direct_runner: Option<&str>,
) -> String {
    build_shell_preamble_for_target_mode(c_compiler, host_os, false, ptr_width, direct_runner)
}

/// Emits the Autotest-compatible POSIX shell preamble parameterized by host [`TargetOsFamily`],
/// WebAssembly cross-target mode, [`PointerByteWidth`], and optional `COBCRUN_DIRECT` wrapper.
///
/// # Arguments
///
/// * `c_compiler` - Host or target-shim C compiler path.
/// * `host_os` - Host [`TargetOsFamily`].
/// * `is_wasm_target` - `true` when targeting WebAssembly (keeps POSIX `.o`/`.so`/extensionless launchers on Windows hosts).
/// * `ptr_width` - Target machine [`PointerByteWidth`] (`Bytes4` or `Bytes8`).
/// * `direct_runner` - Optional `COBCRUN_DIRECT` command prefix (e.g. `"qemu-s390x -L /usr/s390x-linux-gnu"`).
#[must_use]
pub fn build_shell_preamble_for_target_mode(
    c_compiler: &Path,
    host_os: TargetOsFamily,
    is_wasm_target: bool,
    ptr_width: PointerByteWidth,
    direct_runner: Option<&str>,
) -> String {
    let cc_quoted = shell_single_quote(&c_compiler.to_string_lossy());
    let direct_quoted = shell_single_quote(direct_runner.unwrap_or(""));
    let inc_raw = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../crates/coblang-rt-abi/include"
    );
    let inc_quoted = shell_single_quote(inc_raw);
    let ret_path_fn = if host_os == TargetOsFamily::Windows {
        format!(
            "_return_path() {{ cygpath -m -l {DQ}$1{DQ} 2>/dev/null || cygpath -m {DQ}$1{DQ} 2>/dev/null || printf {SQ}%s{BS}n{SQ} {DQ}$1{DQ}; }}"
        )
    } else {
        format!("_return_path() {{ printf {SQ}%s{BS}n{SQ} {DQ}$1{DQ}; }}")
    };
    let target_is_windows = host_os == TargetOsFamily::Windows && !is_wasm_target;
    let (obj_ext, mod_ext, exe_ext, pathsep, on_win, cmpile_cmd, cmpile_fn) = if target_is_windows {
        (
            "obj",
            "dll",
            ".exe",
            ";",
            "yes",
            String::from("_coblang_cmpile"),
            format!(
                "_coblang_cmpile() {{ _n=$#; while [ $_n -gt 0 ]; do case {DQ}$1{DQ} in -ldl|-lpthread|-lcob|-L.) ;; *.c) sed -i {SQ}s/const int numThreads = \\([0-9][0-9]*\\);/enum {{ numThreads = \\1 }};/{SQ} {DQ}$1{DQ} 2>/dev/null || true; set -- {DQ}$@{DQ} {DQ}$1{DQ} ;; *) set -- {DQ}$@{DQ} {DQ}$1{DQ} ;; esac; shift; _n=$((_n - 1)); done; cobc -x -I _coblang_cfg/win_posix -o caller.exe {DQ}$@{DQ}; }}{LF}"
            ),
        )
    } else {
        (
            "o",
            "so",
            "",
            ":",
            "no",
            String::from("_coblang_cmpile"),
            format!(
                "_coblang_cmpile() {{ if [ -f _coblang_cfg/wasm_target.txt ]; then _n=$#; while [ $_n -gt 0 ]; do case {DQ}$1{DQ} in -ldl|-lpthread|-lcob|-L.) ;; *) set -- {DQ}$@{DQ} {DQ}$1{DQ} ;; esac; shift; _n=$((_n - 1)); done; cobc -x -o caller {DQ}$@{DQ}; return $?; fi; _dlm_inc={SQ}{SQ}; if [ -f _coblang_cfg/dlmopen_compat.h ]; then _dlm_inc={SQ}-include _coblang_cfg/dlmopen_compat.h{SQ}; fi; {cc_quoted} -std=gnu11 -w $_dlm_inc -o caller {DQ}$@{DQ}; }}{LF}"
            ),
        )
    };
    let mut pre = String::with_capacity(1536);
    let _ignored = writeln!(pre, "#!/bin/sh");
    if host_os == TargetOsFamily::Windows {
        let _ignored = writeln!(pre, "export PATH={DQ}$PATH:/usr/bin:/bin{DQ}");
        let _ignored = writeln!(
            pre,
            "kill() {{ if [ {DQ}$1{DQ} = {DQ}-15{DQ} ] || [ {DQ}$1{DQ} = {DQ}-TERM{DQ} ]; then : > _coblang_sigterm.req; _w=0; while [ -f _coblang_sigterm.req ] && [ $_w -lt 80 ]; do sleep 0.05 2>/dev/null || sleep 1; _w=$((_w + 1)); done; sleep 0.1 2>/dev/null || true; return 0; fi; command kill {DQ}$@{DQ}; }}"
        );
    } else {
        let _ignored = writeln!(
            pre,
            "kill() {{ if [ -f _coblang_cfg/wasm_target.txt ] && ( [ {DQ}$1{DQ} = {DQ}-15{DQ} ] || [ {DQ}$1{DQ} = {DQ}-TERM{DQ} ] ); then : > _coblang_sigterm.req; _w=0; while [ -f _coblang_sigterm.req ] && [ $_w -lt 80 ]; do sleep 0.05 2>/dev/null || sleep 1; _w=$((_w + 1)); done; sleep 0.1 2>/dev/null || true; return 0; fi; command kill {DQ}$@{DQ}; }}"
        );
    }
    let _ignored = writeln!(pre, "cd {DQ}$(pwd -P){DQ}");
    let _ignored = write!(pre, "{cmpile_fn}");
    let _ignored = writeln!(pre, "COBC={SQ}cobc{SQ}");
    let _ignored = writeln!(pre, "COBCRUN={SQ}cobcrun{SQ}");
    let _ignored = writeln!(pre, "COBCRUN_DIRECT={direct_quoted}");
    let _ignored = writeln!(
        pre,
        "FLAGS={SQ}-debug -Wall -fdiagnostics-plain-output -fno-diagnostics-show-option{SQ}"
    );
    let _ignored = writeln!(
        pre,
        "COMPILE={SQ}cobc -x -Wall -debug -fdiagnostics-plain-output -fno-diagnostics-show-option{SQ}"
    );
    let _ignored = writeln!(
        pre,
        "COMPILE_ONLY={SQ}cobc -fsyntax-only -Wall -debug -fdiagnostics-plain-output -fno-diagnostics-show-option -Wno-unsupported{SQ}"
    );
    let _ignored = writeln!(
        pre,
        "COMPILE_MODULE={SQ}cobc -m -Wall -debug -fdiagnostics-plain-output -fno-diagnostics-show-option{SQ}"
    );
    let _ignored = writeln!(pre, "CC={cc_quoted}");
    let _ignored = writeln!(pre, "COB_CFLAGS={inc_quoted}");
    let _ignored = writeln!(pre, "COB_LIBS={SQ}-L. -lcob{SQ}");
    let _ignored = writeln!(pre, "LIBCOB_LIBS={SQ}-L. -lcob{SQ}");
    let _ignored = writeln!(pre, "CMPILE={DQ}{cmpile_cmd}{DQ}");
    let _ignored = writeln!(pre, "COB_OBJECT_EXT={SQ}{obj_ext}{SQ}");
    let _ignored = writeln!(pre, "COB_MODULE_EXT={SQ}{mod_ext}{SQ}");
    let _ignored = writeln!(pre, "COB_EXE_EXT={SQ}{exe_ext}{SQ}");
    let _ignored = writeln!(pre, "PATHSEP={SQ}{pathsep}{SQ}");
    let _ignored = writeln!(pre, "COB_ON_WINDOWS={SQ}{on_win}{SQ}");
    let has_64bit_ptr = match ptr_width {
        PointerByteWidth::Bytes8 => "yes",
        PointerByteWidth::Bytes4 => "no",
    };
    let _ignored = writeln!(pre, "COB_HAS_64_BIT_POINTER={SQ}{has_64bit_ptr}{SQ}");
    let _ignored = writeln!(
        pre,
        "_coblang_grep() {{ case {DQ}$1{DQ} in *{BS}{BS}) case {DQ}$1{DQ} in *{BS}{BS}{BS}{BS}) grep {DQ}$@{DQ} ;; *) _p={DQ}${{1}}{BS}{BS}{DQ}; shift; grep {DQ}$_p{DQ} {DQ}$@{DQ} ;; esac ;; *) grep {DQ}$@{DQ} ;; esac; }}"
    );
    let _ignored = writeln!(pre, "GREP={SQ}_coblang_grep{SQ}");
    let _ignored = writeln!(pre, "SED={SQ}sed{SQ}");
    let _ignored = writeln!(pre, "DIFF={SQ}diff{SQ}");
    let _ignored = writeln!(pre, "{ret_path_fn}");
    pre
}

/// Wraps `s` in POSIX single quotes (`'...'`), escaping embedded single quotes.
///
/// # Arguments
///
/// * `s` - Raw string to quote.
#[must_use]
pub fn shell_single_quote(s: &str) -> String {
    let esc = format!("{SQ}{BS}{SQ}{SQ}");
    format!("{SQ}{}{SQ}", s.replace(SQ, &esc))
}

/// Extracts the raw body between `AT_SETUP([title])` and its matching `AT_CLEANUP`.
///
/// # Arguments
///
/// * `at_text` - Full `.at` file text.
/// * `expected_title` - Unquoted `AT_SETUP` title from `manifest.provenance.original_test_name`.
/// * `approx_line` - 1-based line hint from `manifest.provenance.source_line`.
#[must_use]
pub fn extract_at_setup_body(
    at_text: &str,
    expected_title: &str,
    approx_line: u32,
) -> Option<String> {
    let mut matches: Vec<(u32, String)> = Vec::new();
    let bytes = at_text.as_bytes();
    let mut pos = 0_usize;
    let mut line_no = 1_u32;

    while let Some(rel_idx) = at_text.get(pos..).unwrap_or("").find("AT_SETUP(") {
        for &b in bytes.get(pos..pos + rel_idx).unwrap_or(&[]) {
            if b == 0x0A_u8 {
                line_no = line_no.saturating_add(1);
            }
        }
        let macro_start = pos + rel_idx;
        let open_paren = macro_start + "AT_SETUP".len();
        let (args, after_setup) = parse_m4_call_args(at_text, open_paren)?;
        for &b in bytes.get(macro_start..after_setup).unwrap_or(&[]) {
            if b == 0x0A_u8 {
                line_no = line_no.saturating_add(1);
            }
        }
        let title = args
            .first()
            .map_or_else(String::new, |a| unquote_m4_value(a));
        let cleanup_rel = at_text
            .get(after_setup..)
            .unwrap_or("")
            .find("AT_CLEANUP")?;
        let body_end = after_setup + cleanup_rel;
        if title.trim() == expected_title.trim() {
            let body = at_text.get(after_setup..body_end).unwrap_or("").to_owned();
            matches.push((line_no, body));
        }
        let next_pos = body_end + "AT_CLEANUP".len();
        for &b in bytes.get(after_setup..next_pos).unwrap_or(&[]) {
            if b == 0x0A_u8 {
                line_no = line_no.saturating_add(1);
            }
        }
        pos = next_pos;
    }

    matches
        .into_iter()
        .min_by_key(|(ln, _)| ln.abs_diff(approx_line))
        .map(|(_, body)| body)
}

/// Mutable state for generating numbered sidecar expectation/data files inside `sandbox`.
struct AtTranspilerState<'a> {
    /// Target sandbox directory.
    sandbox: &'a Path,
    /// Monotonic counter for `_at_*` sidecar files.
    next_id: usize,
}

/// Transpiles an Autotest fragment (`AT_DATA`, `AT_CHECK`, `AT_SKIP_IF`, raw shell) into POSIX `sh`.
///
/// # Arguments
///
/// * `fragment` - Raw `.at` fragment inside `AT_SETUP ... AT_CLEANUP` (or `run-if-fail`/`run-if-pass`).
/// * `state` - Sidecar file counter and sandbox directory.
/// * `out` - Output POSIX shell script buffer.
///
/// # Errors
///
/// Propagates sidecar file write errors.
fn transpile_at_fragment(
    fragment: &str,
    state: &mut AtTranspilerState<'_>,
    out: &mut String,
) -> Result<()> {
    let mut pos = 0_usize;
    while pos < fragment.len() {
        let rest = fragment.get(pos..).unwrap_or("");
        let next_comment = rest.find('#');
        let next_at = rest.find("AT_");

        if let Some(c_rel) = next_comment
            && next_at.is_none_or(|a_rel| c_rel < a_rel)
        {
            let comment_start = pos + c_rel;
            let comment_end = fragment
                .get(comment_start..)
                .and_then(|s| s.find(LF))
                .map_or(fragment.len(), |nl| comment_start + nl + 1);
            let prefix = fragment.get(pos..comment_start).unwrap_or("");
            out.push_str(&replace_quadrigraphs(&strip_top_m4_brackets(prefix)));
            out.push_str(fragment.get(comment_start..comment_end).unwrap_or(""));
            pos = comment_end;
            continue;
        }

        let Some(rel) = next_at else {
            let tail = fragment.get(pos..).unwrap_or("");
            out.push_str(&replace_quadrigraphs(&strip_top_m4_brackets(tail)));
            break;
        };
        let macro_pos = pos + rel;
        let boundary_ok = macro_pos
            .checked_sub(1)
            .and_then(|prev| fragment.as_bytes().get(prev))
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_');
        if !boundary_ok {
            out.push_str(fragment.get(pos..macro_pos + 3).unwrap_or(""));
            pos = macro_pos + 3;
            continue;
        }
        let prefix = fragment.get(pos..macro_pos).unwrap_or("");
        out.push_str(&replace_quadrigraphs(&strip_top_m4_brackets(prefix)));
        let name_end = scan_ident_end(fragment, macro_pos);
        let macro_name = fragment.get(macro_pos..name_end).unwrap_or("");
        if fragment.as_bytes().get(name_end) != Some(&b'(') {
            out.push_str(macro_name);
            pos = name_end;
            continue;
        }
        let Some((args, after_call)) = parse_m4_call_args(fragment, name_end) else {
            out.push_str(macro_name);
            pos = name_end;
            continue;
        };
        emit_at_macro(macro_name, &args, state, out)?;
        pos = after_call;
    }
    Ok(())
}

/// Dispatches a parsed `AT_*` macro call into `out`.
///
/// # Arguments
///
/// * `name` - Macro name (e.g., `"AT_DATA"`, `"AT_CHECK"`, `"AT_SKIP_IF"`).
/// * `args` - Raw comma-separated M4 argument slices.
/// * `state` - Sidecar generator state.
/// * `out` - Output POSIX shell buffer.
///
/// # Errors
///
/// Propagates sidecar file write errors.
fn emit_at_macro(
    name: &str,
    args: &[String],
    state: &mut AtTranspilerState<'_>,
    out: &mut String,
) -> Result<()> {
    match name {
        "AT_SKIP_IF" => {
            let cond = unquote_m4_value(args.first().map_or("", String::as_str));
            let trimmed = cond.trim();
            if !trimmed.is_empty() && trimmed != "test \"$COB_ON_WINDOWS\" = \"yes\"" {
                let _ignored = writeln!(out, "{LF}if ( {cond} ) >/dev/null 2>&1; then exit 77; fi");
            }
        }
        "AT_DATA" => {
            if let Some(c_raw) = args.get(1) {
                let f_raw = args.first().map_or("", String::as_str);
                state.next_id += 1;
                let id = state.next_id;
                let target_rel = unquote_m4_value(f_raw);
                let body = unquote_m4_value(c_raw);
                let sidecar_name = format!("_at_data_{id}");
                std::fs::write(state.sandbox.join(&sidecar_name), body.as_bytes())?;
                let quoted_rel = shell_single_quote(target_rel.trim());
                let _ignored = writeln!(
                    out,
                    "{LF}mkdir -p {DQ}$(dirname {quoted_rel}){DQ} && cp {sidecar_name} {quoted_rel}"
                );
            }
        }
        "AT_CHECK" => emit_at_check_macro(args, state, out)?,
        _ => {}
    }
    Ok(())
}

/// Emits POSIX shell verification commands for one `AT_CHECK(...)` invocation.
///
/// # Arguments
///
/// * `args` - Raw M4 arguments `([cmd], [status], [stdout], [stderr], [run-if-fail], [run-if-pass])`.
/// * `state` - Sidecar generator state.
/// * `out` - Output POSIX shell buffer.
///
/// # Errors
///
/// Propagates sidecar file write errors.
fn emit_at_check_macro(
    args: &[String],
    state: &mut AtTranspilerState<'_>,
    out: &mut String,
) -> Result<()> {
    let cmd_raw = args.first().map_or("", String::as_str);
    state.next_id += 1;
    let id = state.next_id;
    let cmd = unquote_m4_value(cmd_raw);
    let status_spec = args
        .get(1)
        .map_or_else(|| String::from("0"), |s| unquote_m4_value(s));
    let status_trimmed = status_spec.trim();
    let exp_status = if status_trimmed.is_empty() {
        "0"
    } else {
        status_trimmed
    };

    let stdout_spec = args
        .get(2)
        .map_or_else(String::new, |s| unquote_m4_value(s));
    let stderr_spec = args
        .get(3)
        .map_or_else(String::new, |s| unquote_m4_value(s));

    let _ignored = writeln!(out, "{LF}( {cmd}{LF}) >_at_out_{id} 2>_at_err_{id}");
    let _ignored = writeln!(out, "_at_rc=$?");
    if cmd.contains("kill -15") {
        let _ignored = writeln!(out, "sleep 1");
    }
    let _ignored = writeln!(out, "if [ {DQ}$_at_rc{DQ} -eq 77 ]; then exit 77; fi");
    let _ignored = writeln!(out, "_at_ok=1");
    let mut fail_diag = format!("step {id} failed");
    if exp_status != "ignore" {
        let _ignored = writeln!(
            out,
            "if [ {DQ}$_at_rc{DQ} -ne {exp_status} ]; then _at_ok=0; fi"
        );
        let _ignored = write!(fail_diag, " (expected exit {exp_status})");
    }

    append_stream_check(out, state.sandbox, id, "out", &stdout_spec)?;
    append_stream_check(out, state.sandbox, id, "err", &stderr_spec)?;

    let run_if_fail = args
        .get(4)
        .map_or_default(|s| strip_outer_m4_quotes(s.trim()));
    let run_if_pass = args
        .get(5)
        .map_or_default(|s| strip_outer_m4_quotes(s.trim()));

    let _ignored = writeln!(out, "if [ {DQ}$_at_ok{DQ} -eq 0 ]; then");
    if run_if_fail.trim().is_empty() {
        let quoted_diag = shell_single_quote(&fail_diag);
        let _ignored = writeln!(
            out,
            "  printf {SQ}%s (got exit %s){BS}n{SQ} {quoted_diag} {DQ}$_at_rc{DQ} >&2"
        );
        let _ignored = writeln!(out, "  cat _at_err_{id} >&2");
        let _ignored = writeln!(out, "  exit 1");
    } else {
        let _ignored = writeln!(out, "  :");
        transpile_at_fragment(&run_if_fail, state, out)?;
        out.push(LF);
    }
    if !run_if_pass.trim().is_empty() {
        let _ignored = writeln!(out, "else");
        let _ignored = writeln!(out, "  :");
        transpile_at_fragment(&run_if_pass, state, out)?;
        out.push(LF);
    }
    let _ignored = writeln!(out, "fi");
    Ok(())
}

/// Appends stdout/stderr comparison commands for `AT_CHECK` (`ignore`, `stdout`, `stderr`, `expout`, `experr`, or literal).
///
/// # Arguments
///
/// * `out` - Output shell buffer.
/// * `sandbox` - Sandbox directory for sidecar expectation files.
/// * `id` - Step ordinal.
/// * `tag` - `"out"` or `"err"`.
/// * `spec` - Unquoted expectation string.
///
/// # Errors
///
/// Propagates sidecar file write errors.
fn append_stream_check(
    out: &mut String,
    sandbox: &Path,
    id: usize,
    tag: &str,
    spec: &str,
) -> Result<()> {
    let trimmed = spec.trim();
    if trimmed == "ignore" {
        return Ok(());
    }
    if (tag == "out" && trimmed == "stdout") || (tag == "err" && trimmed == "stderr") {
        let dest = if tag == "out" { "stdout" } else { "stderr" };
        let _ignored = writeln!(out, "cp _at_{tag}_{id} {dest}");
        return Ok(());
    }
    if (tag == "out" && trimmed == "expout") || (tag == "err" && trimmed == "experr") {
        let ref_file = if tag == "out" { "expout" } else { "experr" };
        let _ignored = writeln!(
            out,
            "tr -d {SQ}{BS}r{SQ} <{ref_file} >_at_norm_ref_{tag}_{id} && tr -d {SQ}{BS}r{SQ} <_at_{tag}_{id} >_at_norm_act_{tag}_{id} && if ! cmp -s _at_norm_ref_{tag}_{id} _at_norm_act_{tag}_{id}; then _at_ok=0; fi"
        );
        return Ok(());
    }
    let exp_name = format!("_at_exp_{tag}_{id}");
    std::fs::write(sandbox.join(&exp_name), spec.as_bytes())?;
    let _ignored = writeln!(
        out,
        "tr -d {SQ}{BS}r{SQ} <{exp_name} >_at_norm_ref_{tag}_{id} && tr -d {SQ}{BS}r{SQ} <_at_{tag}_{id} >_at_norm_act_{tag}_{id} && if ! cmp -s _at_norm_ref_{tag}_{id} _at_norm_act_{tag}_{id}; then _at_ok=0; fi"
    );
    Ok(())
}

/// Scans an ASCII identifier `[A-Za-z0-9_]*` starting at `start`.
///
/// # Arguments
///
/// * `text` - Input string.
/// * `start` - Starting byte offset.
#[must_use]
fn scan_ident_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = start;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_alphanumeric() || b == b'_' {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Parses balanced M4 macro call arguments starting at `(` at `open_paren_idx`.
///
/// # Arguments
///
/// * `text` - Source `.at` text.
/// * `open_paren_idx` - Byte offset of `(`.
#[must_use]
pub fn parse_m4_call_args(text: &str, open_paren_idx: usize) -> Option<(Vec<String>, usize)> {
    if text.as_bytes().get(open_paren_idx) != Some(&b'(') {
        return None;
    }
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut bracket_depth = 0_usize;
    let mut paren_depth = 1_usize;
    let mut idx = open_paren_idx + 1;

    while let Some(ch) = text.get(idx..).and_then(|s| s.chars().next()) {
        idx += ch.len_utf8();
        if bracket_depth == 0 {
            match ch {
                '#' => {
                    while let Some(nc) = text.get(idx..).and_then(|s| s.chars().next()) {
                        idx += nc.len_utf8();
                        if nc == LF {
                            break;
                        }
                    }
                }
                '[' => {
                    bracket_depth = 1;
                    cur.push(ch);
                }
                '(' => {
                    paren_depth += 1;
                    cur.push(ch);
                }
                ')' => {
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        args.push(cur);
                        return Some((args, idx));
                    }
                    cur.push(ch);
                }
                ',' if paren_depth == 1 => {
                    args.push(std::mem::take(&mut cur));
                }
                _ => cur.push(ch),
            }
        } else {
            if ch == '[' {
                bracket_depth += 1;
            } else if ch == ']' {
                bracket_depth -= 1;
            }
            cur.push(ch);
        }
    }
    None
}

/// Unquotes an M4 macro value argument (two-level M4 bracket stripping + Autotest quadrigraphs).
///
/// # Arguments
///
/// * `raw` - Raw M4 argument token.
#[must_use]
pub fn unquote_m4_value(raw: &str) -> String {
    let trimmed = raw.trim_start_matches([' ', TAB, CR, LF]);
    let trimmed = trimmed.trim_end_matches([' ', TAB, CR, LF]);
    let pass1 = strip_outer_m4_quotes(trimmed);
    let pass2 = strip_top_m4_brackets(&pass1);
    replace_quadrigraphs(&pass2)
}

/// Strips a single outer `[` ... `]` quote pair when `s` is wrapped as a single balanced `[...]`.
///
/// # Arguments
///
/// * `s` - Trimmed M4 argument text.
#[must_use]
fn strip_outer_m4_quotes(s: &str) -> String {
    if s.starts_with('[') && s.ends_with(']') {
        let mut depth = 0_usize;
        let mut closed_early = false;
        for (byte_idx, ch) in s.char_indices() {
            if ch == '[' {
                depth += 1;
            } else if ch == ']' {
                depth = depth.saturating_sub(1);
                if depth == 0 && byte_idx + 1 < s.len() {
                    closed_early = true;
                    break;
                }
            }
        }
        if !closed_early && depth == 0 {
            return String::from(s.get(1..s.len() - 1).unwrap_or(""));
        }
    }
    strip_top_m4_brackets(s)
}

/// Strips one layer of top-level M4 `[` ... `]` brackets across `s` (turning `[[x]]` into `[x]`).
///
/// # Arguments
///
/// * `s` - Text to unquote by one M4 pass.
#[must_use]
fn strip_top_m4_brackets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0_usize;
    for ch in s.chars() {
        if ch == '[' {
            if depth > 0 {
                out.push('[');
            }
            depth += 1;
        } else if ch == ']' {
            if depth > 0 {
                depth -= 1;
                if depth > 0 {
                    out.push(']');
                }
            } else {
                out.push(']');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Replaces GNU Autotest M4 quadrigraphs (`@%:@`, `@S|@`, `@<:@`, `@:>@`, `@&t@`).
///
/// # Arguments
///
/// * `s` - Input string containing optional quadrigraphs.
#[must_use]
fn replace_quadrigraphs(s: &str) -> String {
    s.replace("@%:@", "#")
        .replace("@S|@", "$")
        .replace("@<:@", "[")
        .replace("@:>@", "]")
        .replace("@&t@", "")
}
