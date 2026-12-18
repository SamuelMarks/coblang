//! Unified runtime platform abstraction layer (`rt_pal`) bridging native OS, WASI (`wasm32-wasip*`),
//! and freestanding WebAssembly (`wasm32-unknown-unknown` & `wasm64-unknown-unknown`) stdio,
//! environment variables, CLI arguments, monotonic clocks, sleeping, and filesystem operations.

use std::io::{self, BufRead, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use coblang_fileio::VirtualFsBackend;

/// Initializes freestanding WASI Preview 1 hooks once per guest run unit.
///
/// Registers `env_var`, `clock_realtime_unix_timestamp`, `DynloadFsProbe`, `WasiPalVfs` host
/// delegate, and `VIRTUAL_STDIO_ENABLED` on `wasm32-unknown-unknown` and `wasm64-unknown-unknown`
/// (no-op on native and `wasm32-wasip*`).
#[cfg_attr(
    not(all(target_family = "wasm", target_os = "unknown")),
    expect(
        clippy::missing_const_for_fn,
        reason = "Initializes `OnceLock` PAL hooks on freestanding `wasm*-unknown-unknown` targets."
    )
)]
#[inline]
pub fn ensure_wasi_pal_initialized() {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        /// One-time initialization guard for freestanding `wasi_pal` hooks.
        static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        let () = *INIT.get_or_init(|| {
            coblang_common::register_host_env_lookup(Some(crate::wasi_pal::env_var));
            coblang_common::register_host_unix_clock(Some(
                crate::wasi_pal::clock_realtime_unix_timestamp,
            ));
            coblang_dynload::register_dynload_fs_probe(Some(rt_pal_dynload_fs_probe()));
            if crate::wasi_pal::has_preopened_host_dir() {
                coblang_fileio::global_memory_vfs()
                    .install_host_delegate(Some(std::sync::Arc::new(crate::wasi_pal::WasiPalVfs)));
                crate::wasm_host_abi::set_virtual_stdio_enabled(false);
            }
        });
    }
}

/// Builds a [`coblang_dynload::DynloadFsProbe`] backed by [`rt_fs_is_file`], [`rt_fs_is_dir`],
/// [`rt_fs_read_dir`], [`rt_fs_read_prefix4`], and [`rt_current_dir`].
#[must_use]
pub const fn rt_pal_dynload_fs_probe() -> coblang_dynload::DynloadFsProbe {
    coblang_dynload::DynloadFsProbe {
        is_file: rt_fs_is_file,
        is_dir: rt_fs_is_dir,
        read_dir: rt_pal_probe_read_dir,
        read_prefix4: rt_fs_read_prefix4,
        current_dir: rt_pal_probe_current_dir,
    }
}

/// Adapter converting [`rt_fs_read_dir`] into `Option<Vec<PathBuf>>` for [`coblang_dynload::DynloadFsProbe`].
///
/// # Arguments
///
/// * `dir` - Directory path to enumerate.
fn rt_pal_probe_read_dir(dir: &Path) -> Option<Vec<PathBuf>> {
    rt_fs_read_dir(dir).ok()
}

/// Adapter converting [`rt_current_dir`] into [`PathBuf`] for [`coblang_dynload::DynloadFsProbe`].
fn rt_pal_probe_current_dir() -> PathBuf {
    rt_current_dir().unwrap_or_default()
}

/// Returns `true` when the active runtime has direct access to a real or preopened host filesystem
/// (rather than pure in-memory `MemoryVfs` staging).
#[must_use]
pub fn has_host_filesystem() -> bool {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        crate::wasi_pal::has_preopened_host_dir()
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        !crate::wasm_host_abi::is_memory_vfs_mode_active()
    }
}

/// Platform-aware standard output writer routing through [`crate::VirtualStdoutWriter`],
/// freestanding WASI `fd 1`, or [`std::io::Stdout`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RtStdout;

impl Write for RtStdout {
    /// Writes `buf` to the active runtime standard output sink.
    ///
    /// # Arguments
    ///
    /// * `buf` - Bytes to write.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        ensure_wasi_pal_initialized();
        if crate::wasm_host_abi::is_virtual_stdio_enabled() {
            return crate::wasm_host_abi::VirtualStdoutWriter.write(buf);
        }
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        {
            crate::wasi_pal::WasiStdoutWriter.write(buf)
        }
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        {
            io::stdout().write(buf)
        }
    }

    /// Flushes the active runtime standard output sink.
    fn flush(&mut self) -> io::Result<()> {
        ensure_wasi_pal_initialized();
        if crate::wasm_host_abi::is_virtual_stdio_enabled() {
            return crate::wasm_host_abi::VirtualStdoutWriter.flush();
        }
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        {
            crate::wasi_pal::WasiStdoutWriter.flush()
        }
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        {
            io::stdout().flush()
        }
    }
}

/// Platform-aware standard error writer routing through [`crate::VirtualStderrWriter`],
/// freestanding WASI `fd 2`, or [`std::io::Stderr`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RtStderr;

impl Write for RtStderr {
    /// Writes `buf` to the active runtime standard error sink.
    ///
    /// # Arguments
    ///
    /// * `buf` - Bytes to write.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        ensure_wasi_pal_initialized();
        if crate::wasm_host_abi::is_virtual_stdio_enabled() {
            return crate::wasm_host_abi::VirtualStderrWriter.write(buf);
        }
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        {
            crate::wasi_pal::WasiStderrWriter.write(buf)
        }
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        {
            io::stderr().write(buf)
        }
    }

    /// Flushes the active runtime standard error sink.
    fn flush(&mut self) -> io::Result<()> {
        ensure_wasi_pal_initialized();
        if crate::wasm_host_abi::is_virtual_stdio_enabled() {
            return crate::wasm_host_abi::VirtualStderrWriter.flush();
        }
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        {
            crate::wasi_pal::WasiStderrWriter.flush()
        }
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        {
            io::stderr().flush()
        }
    }
}

/// Platform-aware standard input reader routing through [`crate::VirtualStdinReader`],
/// freestanding WASI `fd 0`, or [`std::io::Stdin`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RtStdin;

impl Read for RtStdin {
    /// Reads up to `buf.len()` bytes from the active runtime standard input source.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination buffer.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        ensure_wasi_pal_initialized();
        if buf.is_empty() {
            return Ok(0);
        }
        if crate::wasm_host_abi::is_virtual_stdio_enabled() {
            return crate::wasm_host_abi::VirtualStdinReader::default().read(buf);
        }
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        {
            crate::wasi_pal::WasiStdinReader.read(buf)
        }
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        {
            io::stdin().read(buf)
        }
    }
}

/// Returns a platform-aware [`RtStdout`] handle.
#[must_use]
#[inline]
pub const fn rt_stdout() -> RtStdout {
    RtStdout
}

/// Returns a platform-aware [`RtStderr`] handle.
#[must_use]
#[inline]
pub const fn rt_stderr() -> RtStderr {
    RtStderr
}

/// Returns a platform-aware [`RtStdin`] handle.
#[must_use]
#[inline]
pub const fn rt_stdin() -> RtStdin {
    RtStdin
}

/// Reads a single line (including trailing `\n` if present) from [`rt_stdin`] one byte at a time
/// without over-buffering subsequent `ACCEPT` or `SCREEN` keystrokes.
#[must_use]
pub fn read_rt_stdin_line() -> Vec<u8> {
    let mut reader = rt_stdin();
    let mut out = Vec::new();
    let mut byte = [0_u8; 1];
    while reader.read(&mut byte).ok() == Some(1) {
        out.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    out
}

/// Line-on-demand [`BufRead`] adapter over [`read_rt_stdin_line`] for freestanding WebAssembly
///
/// `ACCEPT` statements (supporting non-stdin `DATE`/`TIME` with zero reads, `STOP literal`
/// operator prompts, and multi-line >80-column `ACCEPT` continuation without over-buffering).
#[derive(Debug, Default)]
pub struct RtLineStdinBufReader {
    /// Current buffered line bytes read from [`read_rt_stdin_line`].
    buf: Vec<u8>,
    /// Unconsumed read cursor inside `buf`.
    pos: usize,
}

impl RtLineStdinBufReader {
    /// Returns the unconsumed bytes of the current line, reading one fresh line via
    /// [`read_rt_stdin_line`] whenever the internal line buffer is exhausted.
    fn fill_line_slice(&mut self) -> &[u8] {
        if self.pos >= self.buf.len() {
            self.buf = read_rt_stdin_line();
            self.pos = 0;
        }
        self.buf.get(self.pos..).unwrap_or(&[])
    }
}

impl Read for RtLineStdinBufReader {
    /// Reads available buffered bytes, replenishing at most one line via [`BufRead::fill_buf`].
    ///
    /// # Arguments
    ///
    /// * `out` - Destination byte buffer.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let avail = self.fill_line_slice();
        let n = avail.len().min(out.len());
        for (dst, &src) in out.iter_mut().zip(avail) {
            *dst = src;
        }
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for RtLineStdinBufReader {
    /// Returns the unconsumed bytes of the current line, reading one fresh line via
    /// [`read_rt_stdin_line`] whenever the internal line buffer is exhausted.
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Ok(self.fill_line_slice())
    }

    /// Advances the internal cursor by `amt` bytes.
    ///
    /// # Arguments
    ///
    /// * `amt` - Number of bytes consumed from [`BufRead::fill_buf`].
    fn consume(&mut self, amt: usize) {
        self.pos = self.pos.saturating_add(amt).min(self.buf.len());
    }
}

/// Looks up environment variable `key` in the active process or freestanding WASI environment.
///
/// # Arguments
///
/// * `key` - Exact environment variable name.
#[must_use]
pub fn rt_env_var(key: &str) -> Option<String> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        crate::wasi_pal::env_var(key)
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        coblang_common::host_env_var(key)
    }
}

/// Returns `true` when environment variable `key` is defined in the active environment.
///
/// # Arguments
///
/// * `key` - Exact environment variable name.
#[must_use]
pub fn rt_env_is_set(key: &str) -> bool {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        crate::wasi_pal::env_var(key).is_some()
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if std::env::var_os(key).is_some() {
            return true;
        }
        coblang_common::host_env_var(key).is_some()
    }
}

/// Removes `key` from the freestanding environment overlay (or process environment where safe).
///
/// # Arguments
///
/// * `key` - Environment variable name to unset.
pub fn rt_unset_env(key: &str) {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        crate::wasi_pal::unset_env(key);
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        #[expect(
            unsafe_code,
            reason = "Audited single-threaded `cob_unsetenv` C-ABI environment synchronization."
        )]
        // SAFETY: Called only from synchronized `cob_unsetenv` runtime path.
        unsafe {
            std::env::remove_var(key);
        }
    }
}

/// Returns the active process or WASI command-line argument vector (`argv[0..]`).
#[must_use]
pub fn rt_args() -> Vec<String> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        crate::wasi_pal::host_args()
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        std::env::args().collect()
    }
}

/// Returns the current working directory path without panicking on freestanding WebAssembly.
///
/// # Errors
///
/// Returns [`io::Error`] if the host OS reports an inaccessible current working directory.
pub fn rt_current_dir() -> io::Result<PathBuf> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        Ok(crate::wasi_pal::current_dir())
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        std::env::current_dir()
    }
}

/// Updates the current working directory to `path`.
///
/// # Arguments
///
/// * `path` - Target directory path.
///
/// # Errors
///
/// Returns [`io::Error`] if `path` does not exist or is not a directory.
pub fn rt_set_current_dir(path: &Path) -> io::Result<()> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        crate::wasi_pal::set_current_dir(path)
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        std::env::set_current_dir(path)
    }
}

/// Returns a monotonic millisecond timestamp without calling `Instant::now()` on `wasm*-unknown-unknown`.
#[must_use]
pub fn rt_monotonic_ms() -> u64 {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        crate::wasi_pal::monotonic_ms()
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        /// Process-local monotonic origin initialized on first query.
        static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let start = ORIGIN.get_or_init(std::time::Instant::now);
        u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// Suspends execution for `dur` without panicking on `wasm*-unknown-unknown`.
///
/// # Arguments
///
/// * `dur` - Sleep duration.
pub fn rt_sleep(dur: Duration) {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        let nanos = u64::try_from(dur.as_nanos()).unwrap_or(u64::MAX);
        crate::wasi_pal::sleep_ns(nanos);
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        std::thread::sleep(dur);
    }
}

/// Suspends execution for `ms` milliseconds without panicking on `wasm*-unknown-unknown`.
///
/// # Arguments
///
/// * `ms` - Duration in milliseconds.
#[inline]
pub fn rt_sleep_ms(ms: u64) {
    rt_sleep(Duration::from_millis(ms));
}

/// Returns `true` when `path` exists in the active host or virtual filesystem.
///
/// # Arguments
///
/// * `path` - Path to check.
#[must_use]
pub fn rt_fs_exists(path: &Path) -> bool {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_exists(path)
        } else {
            coblang_fileio::global_memory_vfs().file_exists(path)
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            coblang_fileio::global_memory_vfs().file_exists(path)
        } else {
            path.exists()
        }
    }
}

/// Returns `true` when `path` exists and refers to a regular file.
///
/// # Arguments
///
/// * `path` - Path to inspect.
#[must_use]
pub fn rt_fs_is_file(path: &Path) -> bool {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_is_file(path)
        } else {
            coblang_fileio::global_memory_vfs().file_exists(path)
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            coblang_fileio::global_memory_vfs().file_exists(path)
        } else {
            path.is_file()
        }
    }
}

/// Returns `true` when `path` exists and refers to a directory.
///
/// # Arguments
///
/// * `path` - Path to inspect.
#[must_use]
pub fn rt_fs_is_dir(path: &Path) -> bool {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_is_dir(path)
        } else {
            path == Path::new(".")
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            path == Path::new(".") || path.is_dir()
        } else {
            path.is_dir()
        }
    }
}

/// Returns the byte length of `path` (`Some(len)`) when `path` exists.
///
/// # Arguments
///
/// * `path` - File path to query.
#[must_use]
pub fn rt_fs_file_len(path: &Path) -> Option<u64> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_stat(path).ok().map(|s| s.size)
        } else {
            coblang_fileio::global_memory_vfs().file_len(path)
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            coblang_fileio::global_memory_vfs().file_len(path)
        } else {
            std::fs::metadata(path).ok().map(|m| m.len())
        }
    }
}

/// Reads the entire byte contents of `path`.
///
/// # Arguments
///
/// * `path` - File path to read.
///
/// # Errors
///
/// Returns [`io::Error`] if `path` does not exist or cannot be read.
pub fn rt_fs_read(path: &Path) -> io::Result<Vec<u8>> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_read(path)
        } else {
            coblang_fileio::global_memory_vfs()
                .read_file(path)
                .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "virtual file not found"))
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            coblang_fileio::global_memory_vfs()
                .read_file(path)
                .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "virtual file not found"))
        } else {
            std::fs::read(path)
        }
    }
}

/// Reads the leading 4 bytes of regular file `path` without loading the entire file into memory.
///
/// # Arguments
///
/// * `path` - Candidate file path.
#[must_use]
pub fn rt_fs_read_prefix4(path: &Path) -> Option<[u8; 4]> {
    if !rt_fs_is_file(path) {
        return None;
    }
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        let mut hdr = [0_u8; 4];
        let n = coblang_fileio::global_memory_vfs()
            .read_at(path, 0, &mut hdr)
            .ok()?;
        (n == 4).then_some(hdr)
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            let mut hdr = [0_u8; 4];
            coblang_fileio::global_memory_vfs()
                .read_at(path, 0, &mut hdr)
                .ok()
                .and_then(|n| (n == 4).then_some(hdr))
        } else {
            std::fs::File::open(path)
                .and_then(|mut f| {
                    let mut hdr = [0_u8; 4];
                    f.read_exact(&mut hdr).map(|()| hdr)
                })
                .ok()
        }
    }
}

/// Reads the entire UTF-8 text contents of `path`.
///
/// # Arguments
///
/// * `path` - File path to read.
///
/// # Errors
///
/// Returns [`io::Error`] if `path` cannot be read or is invalid UTF-8.
pub fn rt_fs_read_to_string(path: &Path) -> io::Result<String> {
    let bytes = rt_fs_read(path)?;
    String::from_utf8(bytes).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

/// Writes `contents` to `path` (creating or truncating `path`).
///
/// # Arguments
///
/// * `path` - Destination file path.
/// * `contents` - Raw byte slice to write.
///
/// # Errors
///
/// Returns [`io::Error`] if writing fails.
pub fn rt_fs_write(path: &Path, contents: &[u8]) -> io::Result<()> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_write(path, contents)
        } else {
            coblang_fileio::global_memory_vfs().mount_file(path, contents);
            Ok(())
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            coblang_fileio::global_memory_vfs().mount_file(path, contents);
            Ok(())
        } else {
            std::fs::write(path, contents)
        }
    }
}

/// Appends `contents` to `path` (creating `path` if absent).
///
/// # Arguments
///
/// * `path` - Destination file path.
/// * `contents` - Bytes to append.
///
/// # Errors
///
/// Returns [`io::Error`] if opening or writing fails.
pub fn rt_fs_append(path: &Path, contents: &[u8]) -> io::Result<()> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_append(path, contents).map(|_| ())
        } else {
            coblang_fileio::global_memory_vfs()
                .append_bytes(path, contents)
                .map(|_| ())
                .map_err(|e| io::Error::other(e.to_string()))
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            coblang_fileio::global_memory_vfs()
                .append_bytes(path, contents)
                .map(|_| ())
                .map_err(|e| io::Error::other(e.to_string()))
        } else {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            f.write_all(contents)
        }
    }
}

/// Truncates or extends `path` to `new_len` bytes.
///
/// # Arguments
///
/// * `path` - Target file path.
/// * `new_len` - Desired logical byte length.
///
/// # Errors
///
/// Returns [`io::Error`] if `path` cannot be resized.
pub fn rt_fs_set_len(path: &Path, new_len: u64) -> io::Result<()> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_set_len(path, new_len)
        } else {
            coblang_fileio::global_memory_vfs()
                .truncate_file(path, new_len)
                .map_err(|e| io::Error::other(e.to_string()))
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            coblang_fileio::global_memory_vfs()
                .truncate_file(path, new_len)
                .map_err(|e| io::Error::other(e.to_string()))
        } else {
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .and_then(|f| f.set_len(new_len))
        }
    }
}

/// Removes file `path` from the active host or virtual filesystem.
///
/// # Arguments
///
/// * `path` - File path to unlink.
///
/// # Errors
///
/// Returns [`io::Error`] if `path` does not exist or cannot be removed.
pub fn rt_fs_remove_file(path: &Path) -> io::Result<()> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_remove_file(path)
        } else {
            coblang_fileio::global_memory_vfs()
                .unlink_file(path)
                .map_err(|_err| io::Error::new(ErrorKind::NotFound, "virtual file not found"))
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            coblang_fileio::global_memory_vfs()
                .unlink_file(path)
                .map_err(|_err| io::Error::new(ErrorKind::NotFound, "virtual file not found"))
        } else {
            std::fs::remove_file(path)
        }
    }
}

/// Atomically renames `from` to `to`.
///
/// # Arguments
///
/// * `from` - Existing source path.
/// * `to` - Destination path.
///
/// # Errors
///
/// Returns [`io::Error`] if `from` does not exist or cannot be renamed.
pub fn rt_fs_rename(from: &Path, to: &Path) -> io::Result<()> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_rename(from, to)
        } else {
            coblang_fileio::global_memory_vfs()
                .rename_file(from, to)
                .map_err(|_err| io::Error::new(ErrorKind::NotFound, "virtual file not found"))
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            coblang_fileio::global_memory_vfs()
                .rename_file(from, to)
                .map_err(|_err| io::Error::new(ErrorKind::NotFound, "virtual file not found"))
        } else {
            std::fs::rename(from, to)
        }
    }
}

/// Copies `from` to `to`, returning total bytes copied.
///
/// # Arguments
///
/// * `from` - Source file path.
/// * `to` - Destination file path.
///
/// # Errors
///
/// Returns [`io::Error`] if reading `from` or writing `to` fails.
pub fn rt_fs_copy(from: &Path, to: &Path) -> io::Result<u64> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_copy(from, to)
        } else {
            let bytes = rt_fs_read(from)?;
            let len = bytes.len() as u64;
            coblang_fileio::global_memory_vfs().mount_file(to, &bytes);
            Ok(len)
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            rt_fs_read(from).and_then(|bytes| {
                let len = bytes.len() as u64;
                rt_fs_write(to, &bytes).map(|()| len)
            })
        } else {
            std::fs::copy(from, to)
        }
    }
}

/// Creates a single directory `path`.
///
/// # Arguments
///
/// * `path` - Directory path to create.
///
/// # Errors
///
/// Returns [`io::Error`] if directory creation fails.
pub fn rt_fs_create_dir(path: &Path) -> io::Result<()> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_create_dir(path)
        } else {
            Ok(())
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            Ok(())
        } else {
            std::fs::create_dir(path)
        }
    }
}

/// Recursively creates directory `path` and all missing parents.
///
/// # Arguments
///
/// * `path` - Directory path to create.
///
/// # Errors
///
/// Returns [`io::Error`] if directory creation fails.
pub fn rt_fs_create_dir_all(path: &Path) -> io::Result<()> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_create_dir_all(path)
        } else {
            Ok(())
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            Ok(())
        } else {
            std::fs::create_dir_all(path)
        }
    }
}

/// Removes empty directory `path`.
///
/// # Arguments
///
/// * `path` - Directory path to remove.
///
/// # Errors
///
/// Returns [`io::Error`] if `path` cannot be removed.
pub fn rt_fs_remove_dir(path: &Path) -> io::Result<()> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_remove_dir(path)
        } else {
            Ok(())
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            Ok(())
        } else {
            std::fs::remove_dir(path)
        }
    }
}

/// Lists direct child paths of `dir` in deterministic sorted order.
///
/// # Arguments
///
/// * `dir` - Directory path to enumerate.
///
/// # Errors
///
/// Returns [`io::Error`] if `dir` cannot be read.
pub fn rt_fs_read_dir(dir: &Path) -> io::Result<Vec<PathBuf>> {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        if crate::wasi_pal::has_preopened_host_dir() {
            crate::wasi_pal::fs_read_dir(dir)
        } else {
            Ok(coblang_fileio::global_memory_vfs().list_dir(dir))
        }
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            Ok(coblang_fileio::global_memory_vfs().list_dir(dir))
        } else {
            let mut out: Vec<PathBuf> = std::fs::read_dir(dir)?
                .flatten()
                .map(|e| e.path())
                .collect();
            out.sort();
            Ok(out)
        }
    }
}

/// Resolves a canonical or normalized lexical path without failing when `std::fs::canonicalize`
/// is unavailable on WebAssembly.
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
#[must_use]
pub fn rt_fs_canonicalize_or_normalize(path: &Path) -> PathBuf {
    ensure_wasi_pal_initialized();
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        let joined = if path.has_root() {
            path.to_path_buf()
        } else {
            crate::wasi_pal::current_dir().join(path)
        };
        coblang_fileio::normalize_vfs_path(&joined)
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        std::fs::canonicalize(path).unwrap_or_else(|_| coblang_fileio::normalize_vfs_path(path))
    }
}
