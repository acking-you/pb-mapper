//! The seam between pb-mapper's hosts and an Android app.
//!
//! Android gives an app's native code neither the screen nor input: screen
//! capture is `MediaProjection` feeding `MediaCodec`, and input and the UI
//! tree are an `AccessibilityService`, all of them Java objects that live in
//! services the system starts and binds. So a host on Android has two
//! halves. The Rust half plans and paces: thread C's video source and
//! injector (`pb-mapper-desktop-host`), and computer use's GUI backend
//! (`pb-mapper-computer-android`). The app's half only calls Android and
//! reports what Android said. This crate is what they meet on:
//!
//! ```text
//! Rust                                bridge                    the app's services
//! video source ──open · submit · rate──▶ capture ◀──next · unit · frame── screen share
//! injector     ──touch · key · text────▶ input   ◀──next──────────────── accessibility
//! GUI backend  ──calls─────────────────▶ calls   ◀──next · reply──────── accessibility
//! ```
//!
//! Every queue is pull-only, as the desktop viewer's video feeder is: a
//! service's thread asks for its next piece of work and reports back, so
//! Rust holds no `JavaVM`, no global reference and no Android context, and
//! never calls into Java. A service that goes away detaches its session;
//! what it held fails, and what would have reached it says the service is
//! off.
//!
//! The crate names no operating-system API and no JNI: the JNI functions
//! that forward to it belong to the library the app loads (pb-mapper's own
//! are in `pb_mapper_ffi`), so everything here builds and is tested on every
//! platform. [`shared`] is the process's set of queues, which the app's
//! services and the hosts both reach; tests make their own.

pub mod calls;
pub mod capture;
pub mod input;
pub mod keycodes;

use std::sync::{Arc, LazyLock};

/// The queues one process's hosts and services share.
#[derive(Default)]
pub struct Bridge {
    /// Computer use's calls to the accessibility service.
    pub calls: Arc<calls::Calls>,
    /// A controlling viewer's input to the accessibility service.
    pub input: Arc<input::InputQueue>,
    /// The screen-share service's capture and encoder.
    pub capture: Arc<capture::Capture>,
}

static SHARED: LazyLock<Bridge> = LazyLock::new(Bridge::default);

/// The process's bridge: what the app's services attach to and its hosts
/// work through.
pub fn shared() -> &'static Bridge {
    &SHARED
}
