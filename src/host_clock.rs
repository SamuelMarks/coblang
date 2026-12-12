//! Configurable host wall-clock hook, panic-free WebAssembly temp-dir resolver, and epoch fallback.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Default deterministic Unix timestamp (`2024-01-01T00:00:00Z`) used on freestanding
/// `wasm32-unknown-unknown` / `wasm64-unknown-unknown` guests when no host clock is installed.
pub const DEFAULT_FREESTANDING_UNIX_SECS: i64 = 1_704_067_200;

/// Host callback returning `(unix_seconds_utc, subsec_nanoseconds)`.
pub type HostUnixClockFn = fn() -> (i64, u32);

/// Configurable clock override state shared across `coblang-intrinsics` and `coblang-rt-core`.
#[derive(Clone, Copy, Default)]
struct HostClockOverride {
    /// Optional dynamic host clock callback.
    callback: Option<HostUnixClockFn>,
    /// Optional fixed `(unix_seconds_utc, subsec_nanoseconds)` snapshot set by the host.
    fixed_snapshot: Option<(i64, u32)>,
}

/// Monotonic microsecond step counter guaranteeing distinct consecutive fallback timestamps (`UUID4`).
static FALLBACK_STEP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns the singleton [`HostClockOverride`] mutex.
fn host_clock_slot() -> &'static Mutex<HostClockOverride> {
    /// Lazily initialized host-clock override state.
    static SLOT: OnceLock<Mutex<HostClockOverride>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(HostClockOverride::default()))
}

/// Installs or clears a custom [`HostUnixClockFn`] wall-clock provider.
///
/// # Arguments
///
/// * `callback` - `Some(fn)` to override wall-clock queries, or `None` to restore default behavior.
pub fn register_host_unix_clock(callback: Option<HostUnixClockFn>) {
    let mut guard = host_clock_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.callback = callback;
}

/// Installs or clears a fixed `(unix_seconds_utc, subsec_nanoseconds)` host clock snapshot.
///
/// # Arguments
///
/// * `override_ts` - `Some((secs, subsec_nanos))` set by a JS/Edge host, or `None` to clear.
pub fn set_static_unix_clock_override(override_ts: Option<(i64, u32)>) {
    let mut guard = host_clock_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.fixed_snapshot = override_ts.map(|(s, n)| (s, n.min(999_999_999)));
}

/// Computes the next deterministic monotonic fallback `(unix_seconds_utc, subsec_nanoseconds)`
/// without touching `std::time::SystemTime::now()` (which panics on `wasm32-unknown-unknown`).
#[must_use]
pub fn next_freestanding_fallback_timestamp() -> (i64, u32) {
    let step_micros = FALLBACK_STEP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let extra_secs = i64::try_from(step_micros / 1_000_000).unwrap_or(0);
    let rem_nanos = u32::try_from((step_micros % 1_000_000) * 1_000).unwrap_or(0);
    (
        DEFAULT_FREESTANDING_UNIX_SECS.saturating_add(extra_secs),
        rem_nanos,
    )
}

/// Resets the freestanding fallback step counter to `0` for deterministic test assertions.
pub fn reset_freestanding_fallback_counter() {
    FALLBACK_STEP_COUNTER.store(0, Ordering::Relaxed);
}

/// Returns the host OS process identifier on native platforms, or deterministic sandbox PID `1`
/// on WebAssembly guests (avoiding `std::process::id()` panics on `wasm*-unknown-unknown`).
#[must_use]
pub fn current_process_id_or_sandbox() -> u32 {
    #[cfg(target_family = "wasm")]
    {
        1
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::process::id()
    }
}

/// Resolves a temporary directory path for WebAssembly guests from an optional `TMPDIR` value
/// and `/tmp` directory availability without invoking `std::env::temp_dir()`.
///
/// # Arguments
///
/// * `tmpdir_var` - Optional `TMPDIR` environment variable value.
/// * `slash_tmp_is_dir` - Whether `/tmp` is an accessible directory in the active WASI sandbox.
#[must_use]
pub fn resolve_wasm_temp_dir_with(tmpdir_var: Option<&OsStr>, slash_tmp_is_dir: bool) -> PathBuf {
    if let Some(dir) = tmpdir_var
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    if slash_tmp_is_dir {
        PathBuf::from("/tmp")
    } else {
        PathBuf::from(".")
    }
}

/// Returns `std::env::temp_dir()` on native OS targets, or a panic-free WASI/freestanding
/// scratch directory (`$TMPDIR`, `/tmp` when preopened, or `.`) on WebAssembly targets
/// (where `std::env::temp_dir()` panics unconditionally in Rust `std`).
#[must_use]
pub fn temp_dir_or_wasi_fallback() -> PathBuf {
    #[cfg(target_family = "wasm")]
    {
        resolve_wasm_temp_dir_with(
            std::env::var_os("TMPDIR").as_deref(),
            std::path::Path::new("/tmp").is_dir(),
        )
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::env::temp_dir()
    }
}

/// Queries the active UTC wall-clock timestamp `(unix_seconds_utc, subsec_nanoseconds)`.
///
/// Precedence:
/// 1. Installed [`HostUnixClockFn`] callback via [`register_host_unix_clock`].
/// 2. Installed static snapshot via [`set_static_unix_clock_override`].
/// 3. Host `std::time::SystemTime::now()` on OS / WASI targets, or
///    [`next_freestanding_fallback_timestamp`] on freestanding `wasm*-unknown-unknown`.
#[must_use]
pub fn current_unix_timestamp_utc() -> (i64, u32) {
    let ovr = *host_clock_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(cb) = ovr.callback {
        let (secs, nanos) = cb();
        return (secs, nanos.min(999_999_999));
    }
    if let Some(fixed) = ovr.fixed_snapshot {
        return fixed;
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        let dur = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        (
            i64::try_from(dur.as_secs()).unwrap_or(0),
            dur.subsec_nanos(),
        )
    }
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        next_freestanding_fallback_timestamp()
    }
}
