//! Safe subprocess execution with process-group isolation, timeouts, and C helper compilation.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use coblang_common::{CCompilerFlavor, CoblangError, CompileCSpec, Result, TargetOsFamily};
use coblang_dynload::{ProcessTreeGuard, configure_isolated_command, spawn_command_retrying_busy};

/// Captured result of running a child subprocess inside an isolated process group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    /// Numeric exit code when the process exited normally.
    pub exit_code: Option<i32>,
    /// Unix signal number when terminated by signal (e.g., `SIGSEGV`, `SIGABRT`, `SIGKILL`).
    pub signal: Option<i32>,
    /// Whether the process exceeded its wall-clock timeout and its `PGID` was killed.
    pub timed_out: bool,
    /// Raw bytes written to `stdout`.
    pub stdout: Vec<u8>,
    /// Raw bytes written to `stderr`.
    pub stderr: Vec<u8>,
}

/// Specification for spawning a bounded subprocess via [`run_command_with_timeout`].
#[derive(Debug, Clone)]
pub struct CommandSpec<'a> {
    /// Executable path or program name in `PATH`.
    pub program: &'a Path,
    /// Command-line arguments passed to `program`.
    pub args: &'a [String],
    /// Working directory for the child process.
    pub cwd: &'a Path,
    /// Environment variable overrides exported to the child process.
    pub env: &'a [(String, String)],
    /// Bytes written to the child's standard input before closing `stdin`.
    pub stdin_bytes: &'a [u8],
    /// Maximum wall-clock runtime in milliseconds before process-group kill.
    pub timeout_ms: u64,
    /// When `true`, attaches child `stdin`/`stdout` to a POSIX PTY (`Capability::CursesPty`).
    pub use_pty: bool,
}

/// Resolves `(effective_program, effective_args)` on Windows, transparently routing `#!`
/// POSIX shell scripts through [`crate::shell_driver::resolve_host_posix_shell`].
///
/// # Arguments
///
/// * `spec` - Subprocess launch specification.
#[cfg(windows)]
fn resolve_windows_command_target(spec: &CommandSpec<'_>) -> (std::path::PathBuf, Vec<String>) {
    let resolved_file = if spec.program.is_absolute() {
        spec.program.to_path_buf()
    } else {
        spec.cwd.join(spec.program)
    };
    let is_shebang = File::open(&resolved_file)
        .and_then(|mut f| {
            let mut magic = [0_u8; 2];
            f.read_exact(&mut magic).map(|()| magic == *b"#!")
        })
        .unwrap_or(false);
    if is_shebang {
        let mut sh_args = Vec::with_capacity(spec.args.len() + 1);
        sh_args.push(resolved_file.to_string_lossy().into_owned());
        sh_args.extend_from_slice(spec.args);
        (crate::shell_driver::resolve_host_posix_shell(), sh_args)
    } else {
        (spec.program.to_path_buf(), spec.args.to_vec())
    }
}

/// Applies `spec_env` to `cmd` on Windows while appending any resolved POSIX shell directory
/// (`C:\Program Files\Git\usr\bin`) to the end of `PATH` so `/usr/bin` utilities resolve under
/// PowerShell CI without shadowing Visual Studio's PE/COFF `link.exe`.
///
/// # Arguments
///
/// * `cmd` - Target `Command` builder.
/// * `eff_prog` - Effective executable resolved by [`resolve_windows_command_target`].
/// * `spec_env` - Explicit `(KEY, VALUE)` environment overrides from [`CommandSpec`].
#[cfg(windows)]
fn apply_windows_command_env(cmd: &mut Command, eff_prog: &Path, spec_env: &[(String, String)]) {
    let mut explicit_path: Option<&str> = None;
    for (k, v) in spec_env {
        cmd.env(k, v);
        if k.eq_ignore_ascii_case("PATH") {
            explicit_path = Some(v.as_str());
        }
    }
    let ambient = std::env::var("PATH").unwrap_or_default();
    let base_path = explicit_path.unwrap_or(ambient.as_str());
    cmd.env(
        "PATH",
        crate::shell_driver::append_windows_posix_shell_dir_to_path(eff_prog, base_path),
    );
}

/// Returns the default host C compiler executable name (`"cl.exe"` on Windows MSVC, `"clang"` on Unix).
#[must_use]
pub fn default_host_c_compiler() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        std::path::PathBuf::from("cl.exe")
    }
    #[cfg(not(windows))]
    {
        std::path::PathBuf::from("clang")
    }
}

/// Executes a child command in its own Unix process group / Win32 Job Object with bounded wall-clock timeout.
///
/// # Arguments
///
/// * `spec` - Subprocess launch and timeout parameters.
/// * `test_id` - Test identifier attached to [`CoblangError::RunnerExecution`] on spawn failure.
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] if the child process cannot be spawned.
pub fn run_command_with_timeout(spec: &CommandSpec<'_>, test_id: &str) -> Result<ProcessOutput> {
    if spec.use_pty {
        return run_pty_command_with_timeout(spec, test_id);
    }
    let stdin_cfg = if spec.stdin_bytes.is_empty() {
        Stdio::null()
    } else {
        Stdio::piped()
    };
    #[cfg(windows)]
    let (eff_prog, eff_args) = resolve_windows_command_target(spec);
    #[cfg(windows)]
    let (prog_ref, args_ref): (&Path, &[String]) = (&eff_prog, &eff_args);
    #[cfg(not(windows))]
    let (prog_ref, args_ref): (&Path, &[String]) = (spec.program, spec.args);

    let mut cmd = Command::new(prog_ref);
    cmd.args(args_ref)
        .current_dir(spec.cwd)
        .stdin(stdin_cfg)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_isolated_command(&mut cmd);
    #[cfg(windows)]
    apply_windows_command_env(&mut cmd, &eff_prog, spec.env);
    #[cfg(not(windows))]
    for (k, v) in spec.env {
        cmd.env(k, v);
    }

    let mut child =
        spawn_command_retrying_busy(&mut cmd).map_err(|err| CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: format!("failed to spawn `{}`: {err}", spec.program.display()),
        })?;

    let tree_guard = ProcessTreeGuard::attach(&child);
    if let Some(mut stdin_pipe) = child.stdin.take() {
        let _ = stdin_pipe.write_all(spec.stdin_bytes);
    }

    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();

    let waited = std::thread::scope(|scope| -> Result<_> {
        let out_ref = &mut stdout;
        let err_ref = &mut stderr;
        scope.spawn(move || {
            *out_ref = read_optional_pipe(child_stdout);
        });
        scope.spawn(move || {
            *err_ref = read_optional_pipe(child_stderr);
        });

        let deadline = Instant::now() + Duration::from_millis(spec.timeout_ms);
        let res = loop {
            if let Some(done) = child.try_wait()? {
                break (done, false);
            }
            if Instant::now() >= deadline {
                tree_guard.kill_tree(&mut child);
                let done = child.wait()?;
                break (done, true);
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        Ok(res)
    });
    let (status, timed_out) = waited?;
    let raw_code = status.code();
    let signal = classify_process_crash_signal(raw_code, extract_unix_signal(status));

    Ok(ProcessOutput {
        exit_code: raw_code,
        signal,
        timed_out,
        stdout,
        stderr,
    })
}

/// Extracts the terminating Unix signal number from `status` (always `None` on non-Unix hosts).
///
/// # Arguments
///
/// * `status` - Completed subprocess [`ExitStatus`].
#[must_use]
fn extract_unix_signal(status: ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        status.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

/// Normalizes Unix termination signals and Windows NTSTATUS hardware/loader exception exit codes
/// into unified signal numbers (`11` `SIGSEGV`, `6` `SIGABRT`, `4` `SIGILL`, `8` `SIGFPE`).
///
/// # Arguments
///
/// * `raw_exit_code` - Numeric exit status returned by `ExitStatus::code()`.
/// * `unix_signal` - Terminating Unix signal returned by `ExitStatusExt::signal()`.
#[must_use]
pub const fn classify_process_crash_signal(
    raw_exit_code: Option<i32>,
    unix_signal: Option<i32>,
) -> Option<i32> {
    if unix_signal.is_some() {
        return unix_signal;
    }
    let Some(code) = raw_exit_code else {
        return None;
    };
    let ntstatus = u32::from_ne_bytes(code.to_ne_bytes());
    match ntstatus {
        // STATUS_ACCESS_VIOLATION | STATUS_STACK_OVERFLOW
        0xC000_0005 | 0xC000_00FD => Some(11),
        // STATUS_STACK_BUFFER_OVERRUN | STATUS_DLL_NOT_FOUND
        0xC000_0409 | 0xC000_0135 => Some(6),
        // STATUS_ILLEGAL_INSTRUCTION
        0xC000_001D => Some(4),
        // STATUS_INTEGER_DIVIDE_BY_ZERO
        0xC000_0094 => Some(8),
        _ => None,
    }
}

/// Default hard ceiling on captured `stdout` or `stderr` bytes per subprocess (`4 MiB`).
pub const DEFAULT_MAX_PIPE_BYTES: usize = 4 * 1024 * 1024;

/// Reads an optional pipe stream up to [`DEFAULT_MAX_PIPE_BYTES`], draining any excess bytes.
///
/// # Arguments
///
/// * `pipe` - Optional child stdout or stderr pipe handle.
#[must_use]
pub fn read_optional_pipe<R: Read>(pipe: Option<R>) -> Vec<u8> {
    read_optional_pipe_bounded(pipe, DEFAULT_MAX_PIPE_BYTES).0
}

/// Reads an optional pipe stream up to `max_bytes`, draining and discarding overflow so the child
/// process never blocks on a full pipe while runner memory stays strictly bounded.
///
/// # Arguments
///
/// * `pipe` - Optional child stdout or stderr pipe handle.
/// * `max_bytes` - Maximum byte count retained in the returned `Vec<u8>`.
#[must_use]
pub fn read_optional_pipe_bounded<R: Read>(pipe: Option<R>, max_bytes: usize) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let Some(mut reader) = pipe else {
        return (buf, false);
    };
    let cap_plus_one = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let _ = reader.by_ref().take(cap_plus_one).read_to_end(&mut buf);
    if buf.len() <= max_bytes {
        return (buf, false);
    }
    buf.truncate(max_bytes);
    let mut sink = std::io::sink();
    let _ = std::io::copy(&mut reader, &mut sink);
    (buf, true)
}

/// Detects [`CCompilerFlavor`] (`MsvcCl`, `ClangCl`, or `PosixCc`) from `c_compiler`'s file stem.
///
/// # Arguments
///
/// * `c_compiler` - C compiler executable path or name.
#[must_use]
pub fn detect_test_c_compiler_flavor(c_compiler: &Path) -> CCompilerFlavor {
    let raw = c_compiler.to_string_lossy();
    let fname = raw.rsplit(['/', '\\']).next().unwrap_or(&raw);
    let lower = fname.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    if stem == "cl" {
        CCompilerFlavor::MsvcCl
    } else if stem == "clang-cl" {
        CCompilerFlavor::ClangCl
    } else {
        CCompilerFlavor::PosixCc
    }
}

/// Scans backward and forward around `'('` at `open_paren` in `c_src` to extract `(fn_name, has_body_brace)`.
///
/// # Arguments
///
/// * `c_src` - C source text.
/// * `open_paren` - Byte offset of a top-level `'('` token.
#[must_use]
fn scan_c_fn_header_at_paren(c_src: &str, open_paren: usize) -> Option<(&str, bool)> {
    let bytes = c_src.as_bytes();
    let trimmed_before = c_src
        .get(..open_paren)?
        .trim_end_matches(|c: char| c.is_ascii_whitespace());
    let ident_len = trimmed_before
        .bytes()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
        .count();
    let ident = trimmed_before
        .get(trimmed_before.len() - ident_len..)
        .filter(|s| !s.is_empty())?;
    let mut paren_depth = 1_usize;
    let mut j = open_paren + 1;
    while paren_depth > 0 {
        let ch = *bytes.get(j)?;
        if ch == b'(' {
            paren_depth += 1;
        } else if ch == b')' {
            paren_depth -= 1;
        }
        j += 1;
    }
    while bytes.get(j).is_some_and(u8::is_ascii_whitespace) {
        j += 1;
    }
    Some((ident, bytes.get(j) == Some(&b'{')))
}

/// Extracts top-level C function identifiers (`name(...) {`) from `c_src` for MSVC `/EXPORT:` flags.
///
/// # Arguments
///
/// * `c_src` - C source text.
#[must_use]
pub fn extract_c_top_level_function_names(c_src: &str) -> Vec<String> {
    let bytes = c_src.as_bytes();
    let mut names = Vec::new();
    let mut depth = 0_usize;
    let mut i = 0_usize;
    while let Some(&b) = bytes.get(i) {
        if b == b'{' {
            depth = depth.saturating_add(1);
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
        } else if b == b'('
            && depth == 0
            && let Some((ident, true)) = scan_c_fn_header_at_paren(c_src, i)
            && ident != "DllMain"
        {
            names.push(String::from(ident));
        }
        i += 1;
    }
    names
}

/// Builds command-line arguments for compiling a companion C test source or shared library.
///
/// # Arguments
///
/// * `spec` - Companion C compilation specification.
/// * `flavor` - Detected [`CCompilerFlavor`].
/// * `include_dir` - Directory containing `libcob.h`.
/// * `rt_lib_dir` - Optional directory containing `coblang_rt.dll.lib` for MSVC `/LD` DLL links.
/// * `exported_fns` - Explicit `/EXPORT:` symbol names for MSVC `/LD` DLL links.
/// * `host_os` - Target [`TargetOsFamily`].
#[must_use]
pub fn build_c_companion_args(
    spec: &CompileCSpec,
    flavor: CCompilerFlavor,
    include_dir: &Path,
    rt_lib_dir: Option<&Path>,
    exported_fns: &[String],
    host_os: TargetOsFamily,
) -> Vec<String> {
    match flavor {
        CCompilerFlavor::MsvcCl | CCompilerFlavor::ClangCl => {
            let mut args = vec![
                String::from("/nologo"),
                String::from("/std:c17"),
                String::from("/MD"),
                format!("/I{}", include_dir.display()),
            ];
            for src in &spec.sources {
                args.push(src.clone());
            }
            if spec.shared {
                args.push(String::from("/LD"));
                args.push(format!("/Fe{}", spec.output));
                if rt_lib_dir.is_some() || !exported_fns.is_empty() {
                    args.push(String::from("/link"));
                    if let Some(rt_dir) = rt_lib_dir {
                        args.push(format!("/LIBPATH:{}", rt_dir.display()));
                        args.push(String::from("coblang_rt.dll.lib"));
                    }
                    for sym in exported_fns {
                        args.push(format!("/EXPORT:{sym}"));
                    }
                }
            } else {
                args.push(String::from("/c"));
                args.push(format!("/Fo{}", spec.output));
            }
            args
        }
        CCompilerFlavor::PosixCc => {
            let _ = exported_fns;
            let mut args = vec![String::from("-std=gnu17")];
            if spec.shared {
                args.push(String::from("-shared"));
                args.push(String::from("-fPIC"));
                if host_os == TargetOsFamily::MacOs {
                    args.push(String::from("-Wl,-undefined,dynamic_lookup"));
                }
            } else {
                args.push(String::from("-c"));
            }
            args.push(String::from("-I"));
            args.push(include_dir.display().to_string());
            for src in &spec.sources {
                args.push(src.clone());
            }
            args.push(String::from("-o"));
            args.push(spec.output.clone());
            args
        }
    }
}

/// Compiles companion C source files inside `sandbox` using the configured C compiler (`clang`/`cc`/`cl.exe`).
///
/// # Arguments
///
/// * `spec` - C compilation step specification.
/// * `sandbox` - Sandbox directory containing the `.c` sources.
/// * `c_compiler` - C compiler executable path or name (e.g., `"clang"` or `"cl.exe"`).
/// * `timeout_ms` - Timeout in milliseconds.
/// * `test_id` - Test identifier used for error reporting.
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] if the C compiler process cannot be spawned.
pub fn compile_c_companion(
    spec: &CompileCSpec,
    sandbox: &Path,
    c_compiler: &Path,
    timeout_ms: u64,
    test_id: &str,
) -> Result<Option<String>> {
    let inc_dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../crates/coblang-rt-abi/include"
    ));
    let flavor = detect_test_c_compiler_flavor(c_compiler);
    let rt_dir = crate::shell_driver::detect_workspace_runtime_lib_dir();
    let mut exports = Vec::new();
    if spec.shared {
        for src in &spec.sources {
            let text = std::fs::read_to_string(sandbox.join(src)).unwrap_or_default();
            exports.extend(extract_c_top_level_function_names(&text));
        }
    }
    let args = build_c_companion_args(
        spec,
        flavor,
        inc_dir,
        rt_dir.as_deref(),
        &exports,
        crate::HOST_OS_FAMILY,
    );

    let out = run_command_with_timeout(
        &CommandSpec {
            program: c_compiler,
            args: &args,
            cwd: sandbox,
            env: &[],
            stdin_bytes: &[],
            timeout_ms,
            use_pty: false,
        },
        test_id,
    )?;

    if out.timed_out {
        return Ok(Some(String::from("companion C compilation timed out")));
    }
    if out.exit_code != Some(0) {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let combined = format!("{} {}", stdout.trim(), stderr.trim());
        return Ok(Some(format!(
            "companion C compilation failed (exit {:?}): {}",
            out.exit_code,
            combined.trim()
        )));
    }
    Ok(None)
}

/// Active row prompt substrings mapped to VT100 escape sequences on `Capability::CursesPty`.
const ROW_PROMPT_RULES: &[(&str, &[u8])] = &[
    ("Function key 01", b"\x1bOP"),
    ("Function key 02", b"\x1bOQ"),
    ("Function key 03", b"\x1bOR"),
    ("Function key 04", b"\x1bOS"),
    ("Function key 05", b"\x1b[15~"),
    ("Prev-page key", b"\x1b[5~"),
    ("Next-page key", b"\x1b[6~"),
];

/// Full-screen prompt substrings mapped to VT100 operator replies on `Capability::CursesPty`.
const SCREEN_PROMPT_RULES: &[(&str, &[u8])] = &[
    ("TIMEOUT TEST", b"ABCDEFGHY"),
    ("enter 'AB'", b"AB\r"),
    ("'E' (fifth column)", b"\x1b[C\x1b[C\r"),
    (
        "positioned at the last",
        b"\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\r",
    ),
    ("'C' (third column)", b"\x1b[D\x1b[D\r"),
    ("Type 'Y'", b"Y"),
    ("ANSWER Y OR N", b"Y\r"),
];

/// Minimal VT100 parser state for headless `Capability::CursesPty` screen inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VtParseState {
    /// Normal ground text mode.
    Ground,
    /// Saw `ESC` (`0x1B`).
    Esc,
    /// Inside `ESC [` CSI parameter sequence.
    Csi {
        /// Up to two numeric CSI parameters (`row`, `col`).
        params: [u16; 2],
        /// Active parameter index (`0` or `1`).
        idx: usize,
    },
}

/// Headless `50x80` VT100 screen tracker driving automated `Capability::CursesPty` operator replies.
#[derive(Debug, Clone)]
pub struct Vt100Screen {
    /// `50` rows of `80` ASCII cells.
    grid: [[u8; 80]; 50],
    /// Current 0-based cursor row (`0..50`).
    row: usize,
    /// Current 0-based cursor column (`0..80`).
    col: usize,
    /// Whether terminal bell (`0x07`) was emitted since the last operator reply.
    saw_bell: bool,
    /// Sticky flag set once `"WAIT UNTIL THE END"` is observed on the PTY stream.
    saw_wait_until_end: bool,
    /// Active escape-sequence parser state.
    state: VtParseState,
}

impl Default for Vt100Screen {
    /// Returns a blank `50x80` [`Vt100Screen`] positioned at `(0, 0)`.
    fn default() -> Self {
        Self::new()
    }
}

impl Vt100Screen {
    /// Creates a blank `50x80` [`Vt100Screen`] positioned at `(0, 0)`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            grid: [[b' '; 80]; 50],
            row: 0,
            col: 0,
            saw_bell: false,
            saw_wait_until_end: false,
            state: VtParseState::Ground,
        }
    }

    /// Feeds raw ANSI/VT100 terminal output bytes emitted by the PTY child into the virtual grid.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Raw PTY master output slice.
    pub fn feed(&mut self, bytes: &[u8]) {
        if String::from_utf8_lossy(bytes).contains("WAIT UNTIL THE END") {
            self.saw_wait_until_end = true;
        }
        for &b in bytes {
            self.step_byte(b);
        }
    }

    /// Advances the VT100 state machine by one byte `b`.
    ///
    /// # Arguments
    ///
    /// * `b` - Single output byte from the PTY stream.
    fn step_byte(&mut self, b: u8) {
        match self.state {
            VtParseState::Ground => match b {
                0x1b => self.state = VtParseState::Esc,
                0x07 => self.saw_bell = true,
                b'\r' => self.col = 0,
                b'\n' => self.row = (self.row + 1).min(49),
                0x20..=0x7e => {
                    for cell in self
                        .grid
                        .iter_mut()
                        .skip(self.row)
                        .take(1)
                        .flat_map(|r| r.iter_mut().skip(self.col).take(1))
                    {
                        *cell = b;
                    }
                    self.col = (self.col + 1).min(79);
                }
                _ => {}
            },
            VtParseState::Esc => {
                self.state = if b == b'[' {
                    VtParseState::Csi {
                        params: [0, 0],
                        idx: 0,
                    }
                } else {
                    VtParseState::Ground
                };
            }
            VtParseState::Csi {
                mut params,
                mut idx,
            } => match b {
                b'0'..=b'9' => {
                    for slot in params.iter_mut().skip(idx).take(1) {
                        *slot = slot.saturating_mul(10).saturating_add(u16::from(b - b'0'));
                    }
                    self.state = VtParseState::Csi { params, idx };
                }
                b';' => {
                    idx = (idx + 1).min(1);
                    self.state = VtParseState::Csi { params, idx };
                }
                b'H' => {
                    self.row = usize::from(params[0].max(1) - 1).min(49);
                    self.col = usize::from(params[1].max(1) - 1).min(79);
                    self.state = VtParseState::Ground;
                }
                b'J' => {
                    self.grid = [[b' '; 80]; 50];
                    self.state = VtParseState::Ground;
                }
                0x40..=0x7e => self.state = VtParseState::Ground,
                _ => {}
            },
        }
    }

    /// Selects the next automated keystroke sequence when the PTY child is waiting for input, or
    /// returns `None` once when an `ACCEPT ... WITH TIMEOUT` prompt must first expire naturally.
    ///
    /// # Arguments
    ///
    /// * `did_timeout_pause` - Tracks whether the one-shot timeout pause has already been observed.
    #[must_use]
    pub fn next_operator_input(&mut self, did_timeout_pause: &mut bool) -> Option<&'static [u8]> {
        let row_text = self
            .grid
            .get(self.row)
            .map_or_else(String::new, |r| String::from_utf8_lossy(r).into_owned());
        let mut full_text = String::with_capacity(50 * 81);
        for r in &self.grid {
            full_text.push_str(&String::from_utf8_lossy(r));
            full_text.push('\n');
        }
        if full_text.contains("TIMEOUT TEST") && !*did_timeout_pause {
            *did_timeout_pause = true;
            return None;
        }
        if self.saw_wait_until_end && !full_text.contains("ANSWER Y OR N") {
            return None;
        }
        for &(needle, reply) in ROW_PROMPT_RULES {
            if row_text.contains(needle) {
                return Some(reply);
            }
        }
        for &(needle, reply) in SCREEN_PROMPT_RULES {
            if full_text.contains(needle) {
                return Some(reply);
            }
        }
        if self.saw_bell {
            self.saw_bell = false;
            return Some(b"YYYYYYYYYY\r");
        }
        Some(b"\r")
    }
}

/// Drains all currently available non-blocking bytes from `master` into `vt`, returning `true` if
/// at least one byte was read.
///
/// # Arguments
///
/// * `master` - Non-blocking master PTY [`File`] (or regular file in unit tests).
/// * `vt` - Mutable [`Vt100Screen`] state.
pub fn drain_nonblocking_pty(master: &mut File, vt: &mut Vt100Screen) -> bool {
    let mut buf = [0_u8; 4096];
    let mut read_any = false;
    #[cfg(not(windows))]
    while let Ok(n) = master.read(&mut buf) {
        let Some(slice) = buf.get(..n).filter(|s| !s.is_empty()) else {
            break;
        };
        vt.feed(slice);
        read_any = true;
    }
    #[cfg(windows)]
    while coblang_dynload::win32_pipe_available_bytes(master) > 0 {
        let n = master.read(&mut buf).unwrap_or(0);
        vt.feed(buf.get(..n).unwrap_or_default());
        read_any = true;
    }
    read_any
}

/// Spawns `spec` attached to a headless PTY (`25x80`, POSIX PTY on Unix or `ConPTY` on Windows)
/// and drives interactive VT100 prompts until exit or wall-clock timeout.
///
/// # Arguments
///
/// * `spec` - Subprocess launch and timeout parameters.
/// * `test_id` - Test identifier attached to [`CoblangError::RunnerExecution`] on failure.
///
/// # Errors
///
/// Returns [`CoblangError::RunnerExecution`] if PTY allocation or child spawning fails.
fn run_pty_command_with_timeout(spec: &CommandSpec<'_>, test_id: &str) -> Result<ProcessOutput> {
    #[cfg(unix)]
    let (mut pty_in, mut pty_out, child_in, child_out, _conpty_guard) = {
        let (master, slave_in) = coblang_scaffold_driver::open_raw_pty_pair(25, 80, test_id)?;
        let master_out = master.try_clone()?;
        let slave_out = slave_in.try_clone()?;
        (
            master,
            master_out,
            Stdio::from(slave_in),
            Stdio::from(slave_out),
            (),
        )
    };
    #[cfg(windows)]
    let (mut pty_in, mut pty_out, child_in, child_out, _conpty_guard) = {
        use std::os::windows::io::OwnedHandle;

        let (c_in_r, p_in_w) = std::io::pipe()?;
        let (p_out_r, c_out_w) = std::io::pipe()?;
        let host_in = File::from(OwnedHandle::from(p_in_w));
        let host_out = File::from(OwnedHandle::from(p_out_r));
        let c_in = Stdio::from(OwnedHandle::from(c_in_r));
        let c_out = Stdio::from(OwnedHandle::from(c_out_w));
        let _ = test_id;
        (host_in, host_out, c_in, c_out, ())
    };

    #[cfg(windows)]
    let (eff_prog, eff_args) = resolve_windows_command_target(spec);
    #[cfg(windows)]
    let (prog_ref, args_ref): (&Path, &[String]) = (&eff_prog, &eff_args);
    #[cfg(not(windows))]
    let (prog_ref, args_ref): (&Path, &[String]) = (spec.program, spec.args);

    let mut cmd = Command::new(prog_ref);
    cmd.args(args_ref)
        .current_dir(spec.cwd)
        .stdin(child_in)
        .stdout(child_out)
        .stderr(Stdio::piped())
        .env("TERM", "xterm-256color")
        .env("COBLANG_FAST_SLEEP", "1")
        .env("COBLANG_HEADLESS_PTY", "1");
    configure_isolated_command(&mut cmd);
    #[cfg(windows)]
    apply_windows_command_env(&mut cmd, &eff_prog, spec.env);
    #[cfg(not(windows))]
    for (k, v) in spec.env {
        cmd.env(k, v);
    }

    let mut child =
        spawn_command_retrying_busy(&mut cmd).map_err(|err| CoblangError::RunnerExecution {
            test_id: String::from(test_id),
            message: format!(
                "failed to spawn PTY child `{}`: {err}",
                spec.program.display()
            ),
        })?;

    let tree_guard = ProcessTreeGuard::attach(&child);
    if !spec.stdin_bytes.is_empty() {
        let _ = pty_in.write_all(spec.stdin_bytes);
    }

    let child_stderr = child.stderr.take();
    let mut stderr = Vec::new();
    let waited = std::thread::scope(|scope| -> Result<_> {
        let err_ref = &mut stderr;
        scope.spawn(move || {
            *err_ref = read_optional_pipe(child_stderr);
        });
        poll_pty_child_until_done(
            &mut child,
            &mut pty_in,
            &mut pty_out,
            &tree_guard,
            spec.timeout_ms,
        )
    });
    let (status, timed_out) = waited?;
    let raw_code = status.code();
    let signal = classify_process_crash_signal(raw_code, extract_unix_signal(status));

    Ok(ProcessOutput {
        exit_code: raw_code,
        signal,
        timed_out,
        stdout: Vec::new(),
        stderr,
    })
}

/// Polls `child` and PTY host handles until exit or `timeout_ms`, driving `Vt100Screen` operator replies.
///
/// # Arguments
///
/// * `child` - Spawned child process handle.
/// * `pty_in` - Host PTY write handle delivering operator keystrokes.
/// * `pty_out` - Non-blocking host PTY read handle capturing VT100 output.
/// * `tree_guard` - [`ProcessTreeGuard`] for timeout process-tree termination.
/// * `timeout_ms` - Maximum wall-clock runtime in milliseconds.
///
/// # Errors
///
/// Propagates OS child process wait errors.
fn poll_pty_child_until_done(
    child: &mut std::process::Child,
    pty_in: &mut File,
    pty_out: &mut File,
    tree_guard: &ProcessTreeGuard,
    timeout_ms: u64,
) -> Result<(ExitStatus, bool)> {
    let mut vt = Vt100Screen::new();
    let mut did_timeout_pause = false;
    let mut idle_wait = Duration::from_millis(1500);
    let mut last_activity = Instant::now();
    let deadline = last_activity + Duration::from_millis(timeout_ms);

    loop {
        if drain_nonblocking_pty(pty_out, &mut vt) {
            idle_wait = Duration::from_millis(25);
            last_activity = Instant::now();
        }
        if let Some(done) = child.try_wait()? {
            let _ = drain_nonblocking_pty(pty_out, &mut vt);
            return Ok((done, false));
        }
        let now = Instant::now();
        if now >= deadline {
            tree_guard.kill_tree(child);
            let done = child.wait()?;
            return Ok((done, true));
        }
        if now.duration_since(last_activity) >= idle_wait {
            if let Some(reply) = vt.next_operator_input(&mut did_timeout_pause) {
                let _ = pty_in.write_all(reply);
                idle_wait = Duration::from_millis(25);
            } else {
                idle_wait = Duration::from_millis(1100);
            }
            last_activity = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
