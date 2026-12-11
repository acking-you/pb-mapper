//! Thread C's one wait: its next deadline, or a wake from a lane push, a pace
//! change, a pause, a resume, an IDR force or a cancel. A wake sent while C is
//! busy stays pending, so the next wait returns at once.
//!
//! On Windows, condition-variable timeout granularity can turn a 2 ms codec
//! poll into a 15.6 ms wait, so the wait uses a per-worker high-resolution
//! timer, without changing the timer resolution of the process or the machine.
//! On macOS, where the kernel may coalesce a background process's timers to
//! four times their interval, it is a kqueue timer marked critical. Elsewhere
//! it is a condition variable.

// Every platform's without a better wait.
#[cfg(not(any(windows, target_os = "macos")))]
mod condvar;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(not(any(windows, target_os = "macos")))]
pub use condvar::{Waiter, Wake};
#[cfg(target_os = "macos")]
pub use macos::{Waiter, Wake};
#[cfg(windows)]
pub use windows::{Waiter, Wake};

/// A `Clone + Send + Sync` handle to the session's wake: a push source calls
/// [`Waker::wake`] from any thread when it has something for thread C.
#[derive(Clone)]
pub struct Waker(
    /// The wake itself, which the host's thread C waits on.
    #[doc(hidden)]
    pub Wake,
);
impl Waker {
    pub fn wake(&self) {
        self.0.notify();
    }
}
