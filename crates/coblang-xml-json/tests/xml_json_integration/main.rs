//! Unified integration test binary for `coblang-xml-json`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::sync::{Mutex, MutexGuard};

/// Integration test submodule `cobol_runtime_suite`.
mod cobol_runtime_suite;
/// Integration test submodule `track_10f_xml_json_oo_abi_suite`.
mod track_10f_xml_json_oo_abi_suite;
/// Integration test submodule `xml_json_suite`.
mod xml_json_suite;
/// Integration test submodule `xml_validate_suite`.
mod xml_validate_suite;

/// Process-wide mutex serializing tests that mutate singleton M20 C-ABI or `MemoryVfs` runtime state.
static M20_PROCESS_LOCK: Mutex<()> = Mutex::new(());

/// Acquires [`M20_PROCESS_LOCK`], recovering cleanly if a prior test panicked while holding it.
pub(crate) fn lock_m20_process() -> MutexGuard<'static, ()> {
    M20_PROCESS_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
