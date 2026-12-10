//! A slot holding one C function pointer that Dart installs and Rust calls:
//! the log callback and the change callback each have one.
//!
//! A call holds the slot's read lock until it returns, so clearing the slot
//! waits for the calls in flight, including those from the log worker. Dart
//! closes its `NativeCallable.listener` right after clearing, and a call that
//! started before must not reach a closed one. Such a callable only posts to
//! its isolate, so a call never blocks on Dart while it holds the lock.

use parking_lot::RwLock;

/// A nullable, thread-safe slot for a C function pointer of type `F`.
pub(crate) struct CallbackSlot<F: Copy>(RwLock<Option<F>>);

impl<F: Copy> CallbackSlot<F> {
    pub(crate) const fn empty() -> Self {
        Self(RwLock::new(None))
    }

    /// Installs `callback`, or clears the slot with `None`, once no call
    /// through the slot is in flight.
    pub(crate) fn store(&self, callback: Option<F>) {
        *self.0.write() = callback;
    }

    /// Whether a callback is installed, for a caller that can skip work when
    /// none is.
    pub(crate) fn is_set(&self) -> bool {
        self.0.read().is_some()
    }

    /// Runs `invoke` with the installed callback, holding the slot until it
    /// returns; `None` if nothing is listening.
    pub(crate) fn with<R>(&self, invoke: impl FnOnce(F) -> R) -> Option<R> {
        let installed = self.0.read();
        (*installed).map(invoke)
    }
}
