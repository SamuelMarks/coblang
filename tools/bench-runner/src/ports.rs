//! Hexagonal filesystem, subprocess, and binary-discovery ports for `coblang-bench`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use coblang_common::{CoblangError, Result, TargetOsFamily};
use coblang_dynload::{ProcessTreeGuard, configure_isolated_command, spawn_command_retrying_busy};

use crate::domain::BenchmarkTimeoutMs;

/// Upper bound on captured child `stdout` or `stderr` pipe payloads (`2 MiB`).
pub const MAX_BENCH_PIPE_BYTES: u64 = 2 * 1024 * 1024;

/// Indicates whether a spawned subprocess finished within its configured timeout budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessTimeoutState {
    /// Process exited before its wall-clock deadline expired.
    CompletedWithinLimit,
    /// Process exceeded its deadline and its Unix process group was killed.
    TimedOut,
}

/// Indicates whether a candidate filesystem path is an executable regular file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutablePresence {
    /// Path exists as a regular file with at least one Unix execute bit (`0o111`) set.
    Executable,
    /// Path does not exist, is a directory, or lacks execute permission.
    MissingOrNonExecutable,
}

/// Specification for executing a single external compiler, `hyperfine`, or benchmark command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchCommandSpec {
    /// Executable path to invoke.
    pub program: PathBuf,
    /// Command-line arguments excluding `argv[0]`.
    pub args: Vec<String>,
    /// Working directory for the child process.
    pub cwd: PathBuf,
    /// Sanitized `(KEY, VALUE)` environment pairs exported to the child process.
    pub env: Vec<(String, String)>,
    /// Wall-clock timeout budget before process-group termination.
    pub timeout: BenchmarkTimeoutMs,
}

/// Captured exit status, pipes, and timeout disposition of a completed [`BenchCommandSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchCommandOutput {
    /// Numeric exit status (`Some(0)` on normal success, `None` if killed by signal).
    pub exit_code: Option<i32>,
    /// Raw bytes captured from child `stdout`.
    pub stdout: Vec<u8>,
    /// Raw bytes captured from child `stderr`.
    pub stderr: Vec<u8>,
    /// Whether the process completed within its timeout budget.
    pub timeout_state: ProcessTimeoutState,
}

impl BenchCommandOutput {
    /// Decodes `stdout` as UTF-8 and normalizes `\r\n` line endings to `\n`.
    ///
    /// # Arguments
    ///
    /// * `context` - Human-readable label attached to [`CoblangError::RunnerExecution`] on invalid UTF-8.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::RunnerExecution`] if `self.stdout` contains invalid UTF-8 bytes.
    pub fn stdout_utf8(&self, context: &str) -> Result<String> {
        let Ok(raw) = std::str::from_utf8(&self.stdout) else {
            return Err(CoblangError::RunnerExecution {
                test_id: context.to_owned(),
                message: String::from("subprocess stdout contained invalid UTF-8"),
            });
        };
        Ok(raw.replace("\r\n", "\n"))
    }

    /// Formats `stderr` lossily with surrounding whitespace trimmed for diagnostic messages.
    #[must_use]
    pub fn stderr_trimmed_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_owned()
    }
}

/// Hexagonal filesystem port isolating `coblang-bench` from direct host disk I/O.
pub trait BenchmarkFsPort: std::fmt::Debug {
    /// Reads an entire UTF-8 text file into a `String`.
    ///
    /// # Arguments
    ///
    /// * `path` - File path to read.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if reading or UTF-8 decoding fails.
    fn read_to_string(&self, path: &Path) -> Result<String>;

    /// Reads raw bytes from `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - File path to read.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if reading fails.
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>>;

    /// Writes `bytes` atomically/completely to `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Destination file path.
    /// * `bytes` - Raw byte slice to write.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if creating or writing `path` fails.
    fn write_bytes(&self, path: &Path, bytes: &[u8]) -> Result<()>;

    /// Recursively creates directory `path` and any missing parents.
    ///
    /// # Arguments
    ///
    /// * `path` - Directory path to create.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if directory creation fails.
    fn create_dir_all(&self, path: &Path) -> Result<()>;

    /// Checks whether `path` is an executable regular file.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate executable path.
    fn check_executable(&self, path: &Path) -> ExecutablePresence;

    /// Lists all `.cob` and `.cbl` files directly inside `dir` in deterministic lexicographic order.
    ///
    /// # Arguments
    ///
    /// * `dir` - Suite directory to scan.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if `dir` cannot be read.
    fn list_cob_files_sorted(&self, dir: &Path) -> Result<Vec<PathBuf>>;
}

/// Hexagonal subprocess port isolating `coblang-bench` from direct OS process spawning.
pub trait BenchmarkProcessPort: std::fmt::Debug {
    /// Spawns `spec` in an isolated process group and captures its output up to `spec.timeout`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Subprocess command specification.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::RunnerExecution`] or [`CoblangError::Io`] if spawning or waiting fails.
    fn run_command(&self, spec: &BenchCommandSpec) -> Result<BenchCommandOutput>;
}

/// Production [`BenchmarkFsPort`] backed by `std::fs`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StdBenchmarkFs;

impl BenchmarkFsPort for StdBenchmarkFs {
    /// Reads an entire UTF-8 file from disk.
    ///
    /// # Arguments
    ///
    /// * `path` - File path to read.
    fn read_to_string(&self, path: &Path) -> Result<String> {
        Ok(std::fs::read_to_string(path)?)
    }

    /// Reads raw bytes from `path` on disk.
    ///
    /// # Arguments
    ///
    /// * `path` - File path to read.
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>> {
        Ok(std::fs::read(path)?)
    }

    /// Writes `bytes` to `path` on disk.
    ///
    /// # Arguments
    ///
    /// * `path` - Destination file path.
    /// * `bytes` - Raw byte slice to write.
    fn write_bytes(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        Ok(std::fs::write(path, bytes)?)
    }

    /// Recursively creates `path` and missing parent directories on disk.
    ///
    /// # Arguments
    ///
    /// * `path` - Directory path to create.
    fn create_dir_all(&self, path: &Path) -> Result<()> {
        Ok(std::fs::create_dir_all(path)?)
    }

    /// Checks whether `path` is a regular file with Unix execute permission (`0o111`).
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate executable path.
    fn check_executable(&self, path: &Path) -> ExecutablePresence {
        let Ok(meta) = std::fs::metadata(path) else {
            return ExecutablePresence::MissingOrNonExecutable;
        };
        if !meta.is_file() {
            return ExecutablePresence::MissingOrNonExecutable;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if (meta.permissions().mode() & 0o111) != 0 {
                ExecutablePresence::Executable
            } else {
                ExecutablePresence::MissingOrNonExecutable
            }
        }
        #[cfg(not(unix))]
        {
            if is_windows_executable_extension(path) {
                ExecutablePresence::Executable
            } else {
                ExecutablePresence::MissingOrNonExecutable
            }
        }
    }

    /// Lists all `.cob` and `.cbl` files inside `dir` sorted lexicographically.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory path to scan.
    fn list_cob_files_sorted(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(dir)?.flatten() {
            let path = entry.path();
            if is_cobol_source_extension(&path) {
                paths.push(path);
            }
        }
        paths.sort();
        Ok(paths)
    }
}

/// Returns `true` when `path` ends with a `.cob` or `.cbl` extension.
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
#[must_use]
pub fn is_cobol_source_extension(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("cob" | "cbl")
    )
}

/// Returns `true` when `path` carries a standard Windows executable extension (`.exe`, `.cmd`, `.bat`, `.com`).
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
#[must_use]
pub fn is_windows_executable_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("exe")
        || ext.eq_ignore_ascii_case("cmd")
        || ext.eq_ignore_ascii_case("bat")
        || ext.eq_ignore_ascii_case("com")
}

/// Returns the ordered list of candidate executable filenames to probe for `default_name` on `host_os`.
///
/// # Arguments
///
/// * `default_name` - Logical executable name (e.g. `"coblang"` or `"hyperfine"`).
/// * `host_os` - Target [`TargetOsFamily`].
#[must_use]
pub fn candidate_tool_filenames(default_name: &str, host_os: TargetOsFamily) -> Vec<String> {
    if host_os == TargetOsFamily::Windows && Path::new(default_name).extension().is_none() {
        vec![
            format!("{default_name}.exe"),
            format!("{default_name}.cmd"),
            format!("{default_name}.bat"),
            default_name.to_owned(),
        ]
    } else {
        vec![default_name.to_owned()]
    }
}

/// Production [`BenchmarkProcessPort`] backed by `std::process::Command` with Unix PGID isolation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StdBenchmarkProcessRunner;

impl BenchmarkProcessPort for StdBenchmarkProcessRunner {
    /// Spawns `spec` in an isolated Unix process group and captures `stdout`/`stderr` up to `spec.timeout`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Subprocess launch specification.
    fn run_command(&self, spec: &BenchCommandSpec) -> Result<BenchCommandOutput> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.cwd)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_isolated_command(&mut cmd);
        for (key, val) in &spec.env {
            cmd.env(key, val);
        }

        let Ok(mut child) = spawn_command_retrying_busy(&mut cmd) else {
            return Err(CoblangError::RunnerExecution {
                test_id: spec.program.display().to_string(),
                message: format!("failed to spawn subprocess `{}`", spec.program.display()),
            });
        };

        let tree_guard = ProcessTreeGuard::attach(&child);
        let child_out = child.stdout.take();
        let child_err = child.stderr.take();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();

        let (exit_code, timeout_state) = std::thread::scope(|scope| {
            let out_slot = &mut stdout;
            let err_slot = &mut stderr;
            scope.spawn(move || {
                *out_slot = drain_bounded_pipe(child_out);
            });
            scope.spawn(move || {
                *err_slot = drain_bounded_pipe(child_err);
            });

            let deadline = Instant::now() + Duration::from_millis(spec.timeout.get());
            loop {
                if let Some(done) = child.try_wait().ok().flatten() {
                    return (done.code(), ProcessTimeoutState::CompletedWithinLimit);
                }
                if Instant::now() >= deadline {
                    tree_guard.kill_tree(&mut child);
                    let code = child.wait().ok().and_then(|s| s.code());
                    return (code, ProcessTimeoutState::TimedOut);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        Ok(BenchCommandOutput {
            exit_code,
            stdout,
            stderr,
            timeout_state,
        })
    }
}

/// Reads up to [`MAX_BENCH_PIPE_BYTES`] from an optional child pipe and drains any trailing output.
///
/// # Arguments
///
/// * `pipe` - Optional child `stdout` or `stderr` handle.
#[must_use]
pub fn drain_bounded_pipe<R: Read>(pipe: Option<R>) -> Vec<u8> {
    let mut buf = Vec::new();
    let Some(mut reader) = pipe else {
        return buf;
    };
    let _ignored = reader
        .by_ref()
        .take(MAX_BENCH_PIPE_BYTES)
        .read_to_end(&mut buf);
    let mut sink = std::io::sink();
    let _ignored = std::io::copy(&mut reader, &mut sink);
    buf
}

/// Ambient executable discovery and runtime environment context for `coblang-bench`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSearchEnv {
    /// Directory containing the currently running `coblang-bench` / `coblang-test` executable, if known.
    pub sibling_bin_dir: Option<PathBuf>,
    /// Ordered directories from `PATH` searched for external binaries (`cobc`, `gcobol`, `hyperfine`).
    pub path_dirs: Vec<PathBuf>,
    /// Ambient `(KEY, VALUE)` environment pairs captured from the parent process.
    pub ambient_env: Vec<(String, String)>,
}

impl ToolSearchEnv {
    /// Constructs [`ToolSearchEnv`] from explicit OS query values.
    ///
    /// # Arguments
    ///
    /// * `current_exe` - Optional path of the running binary (`std::env::current_exe().ok()`).
    /// * `raw_path` - Optional `PATH` value (`std::env::var_os("PATH")`).
    /// * `ambient_env` - Ambient `(KEY, VALUE)` environment pairs.
    #[must_use]
    pub fn from_raw_parts(
        current_exe: Option<PathBuf>,
        raw_path: Option<&std::ffi::OsStr>,
        ambient_env: Vec<(String, String)>,
    ) -> Self {
        let sibling_bin_dir = current_exe.and_then(|p| p.parent().map(Path::to_path_buf));
        let path_dirs = raw_path.map_or_else(Vec::new, |raw| std::env::split_paths(raw).collect());
        Self {
            sibling_bin_dir,
            path_dirs,
            ambient_env,
        }
    }

    /// Captures [`ToolSearchEnv`] from `std::env` of the current process.
    #[must_use]
    pub fn from_process_env() -> Self {
        let raw_path = std::env::var_os("PATH");
        Self::from_raw_parts(
            std::env::current_exe().ok(),
            raw_path.as_deref(),
            std::env::vars().collect(),
        )
    }

    /// Looks up a variable in `self.ambient_env`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    #[must_use]
    pub fn get_env(&self, key: &str) -> Option<&str> {
        self.ambient_env
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Looks up `key` in `self.ambient_env` (exact match on Unix, ASCII case-insensitive on Windows).
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    /// * `host_os` - Target [`TargetOsFamily`].
    #[must_use]
    pub fn get_env_for_os(&self, key: &str, host_os: TargetOsFamily) -> Option<&str> {
        if host_os == TargetOsFamily::Windows {
            self.ambient_env
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v.as_str())
        } else {
            self.get_env(key)
        }
    }

    /// Resolves an optional explicit path override, falling back to `env_var` (`COBC_BIN` / `GCOBOL_BIN`)
    /// when `explicit` is `None` and `env_var` is non-blank in `self.ambient_env`.
    ///
    /// # Arguments
    ///
    /// * `env_var` - Ambient environment variable name (`"COBC_BIN"` or `"GCOBOL_BIN"`).
    /// * `explicit` - Optional CLI `--*-bin` override path.
    /// * `host_os` - Target [`TargetOsFamily`].
    #[must_use]
    pub fn resolve_oracle_override_for_os(
        &self,
        env_var: &str,
        explicit: Option<&Path>,
        host_os: TargetOsFamily,
    ) -> Option<PathBuf> {
        if let Some(cli_path) = explicit {
            return Some(cli_path.to_path_buf());
        }
        self.get_env_for_os(env_var, host_os)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    /// Resolves a required tool binary from an explicit override, `sibling_bin_dir`, or `path_dirs`.
    ///
    /// # Arguments
    ///
    /// * `role` - Logical tool name reported in [`CoblangError::BenchmarkToolMissing`].
    /// * `default_name` - Default executable filename searched when `explicit` is `None`.
    /// * `explicit` - Optional user-supplied path override (`--coblang-bin`, `--cobc-bin`, etc.).
    /// * `fs` - [`BenchmarkFsPort`] used to verify executable file presence.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::BenchmarkToolMissing`] if no executable matching the request exists.
    pub fn resolve_binary(
        &self,
        role: coblang_common::BenchmarkToolRole,
        default_name: &str,
        explicit: Option<&Path>,
        fs: &dyn BenchmarkFsPort,
    ) -> Result<PathBuf> {
        self.resolve_binary_for_os(role, default_name, explicit, fs, crate::HOST_OS_FAMILY)
    }

    /// Resolves a required tool binary parameterized by `host_os` (`PATHEXT` `.exe`/`.cmd`/`.bat` probing on Windows).
    ///
    /// # Arguments
    ///
    /// * `role` - Logical tool role reported in [`CoblangError::BenchmarkToolMissing`].
    /// * `default_name` - Default executable filename searched when `explicit` is `None`.
    /// * `explicit` - Optional user-supplied path override.
    /// * `fs` - [`BenchmarkFsPort`] used to verify executable file presence.
    /// * `host_os` - Target [`TargetOsFamily`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::BenchmarkToolMissing`] if no executable matching the request exists.
    pub fn resolve_binary_for_os(
        &self,
        role: coblang_common::BenchmarkToolRole,
        default_name: &str,
        explicit: Option<&Path>,
        fs: &dyn BenchmarkFsPort,
        host_os: TargetOsFamily,
    ) -> Result<PathBuf> {
        if let Some(ov) = explicit {
            if fs.check_executable(ov) == ExecutablePresence::Executable {
                return Ok(ov.to_path_buf());
            }
            return Err(CoblangError::BenchmarkToolMissing {
                tool: role,
                reason: format!(
                    "explicit binary path `{}` does not exist or is not executable",
                    ov.display()
                ),
            });
        }

        let names = candidate_tool_filenames(default_name, host_os);
        if let Some(sib) = &self.sibling_bin_dir {
            for cand_name in &names {
                let direct = sib.join(cand_name);
                if fs.check_executable(&direct) == ExecutablePresence::Executable {
                    return Ok(direct);
                }
            }
        }

        for dir in &self.path_dirs {
            for cand_name in &names {
                let candidate = dir.join(cand_name);
                if fs.check_executable(&candidate) == ExecutablePresence::Executable {
                    return Ok(candidate);
                }
            }
        }

        Err(CoblangError::BenchmarkToolMissing {
            tool: role,
            reason: format!("`{default_name}` was not found in sibling bin dir or PATH"),
        })
    }
}
