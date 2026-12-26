//! Shared process-global C-ABI and environment serialization lock for `rt_abi_integration`.

use std::sync::{Mutex, MutexGuard};

/// Process-wide mutex serializing `cob_init`/`cob_tidy`, `std::env::set_var`, and `set_current_dir`.
pub(crate) static GLOBAL_RT_ABI_LOCK: Mutex<()> = Mutex::new(());

/// Acquires [`GLOBAL_RT_ABI_LOCK`], recovering cleanly if a prior test panicked while holding it.
pub(crate) fn lock_rt_abi_process() -> MutexGuard<'static, ()> {
    GLOBAL_RT_ABI_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
