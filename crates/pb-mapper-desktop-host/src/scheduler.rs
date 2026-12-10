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

pub(crate) use crate::platform::{Waiter, Wake};
