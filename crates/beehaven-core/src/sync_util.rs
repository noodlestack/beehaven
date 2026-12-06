use std::sync::{Mutex, MutexGuard};

/// Acquires a `Mutex` without panicking on poison (Audit 4.3).
/// If a previous thread panicked while holding the lock, we recover the inner state
/// and log a warning rather than cascading poison panics across the entire engine.
pub fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("Recovered poisoned mutex lock");
        poisoned.into_inner()
    })
}
