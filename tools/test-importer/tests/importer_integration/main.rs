//! Unified integration test binary for `test-importer`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `gcobol_import`.
mod gcobol_import;
/// Integration test submodule `gnucobol_import`.
mod gnucobol_import;
/// Integration test submodule `nist85_import`.
mod nist85_import;

/// Serializes heavy full-suite `cobc`/parallel-runner oracle tests inside the unified `importer_integration` binary.
static FULL_IMPORT_SUITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Acquires [`FULL_IMPORT_SUITE_LOCK`], recovering cleanly if poisoned.
pub(crate) fn lock_full_import_suite() -> std::sync::MutexGuard<'static, ()> {
    FULL_IMPORT_SUITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
