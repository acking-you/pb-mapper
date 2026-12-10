//! What `AuthConfig` reads from the environment. Environment writes must not
//! share a process with other threads, so this harness-free executable stays
//! single-threaded: do not start a runtime or spawn threads here. Cargo runs it
//! apart from the unit tests.

use pb_mapper_auth::{AuthConfig, LegacyProtocolPolicy};

fn main() {
    // SAFETY: this executable has no test-runner thread pool or async runtime,
    // and nothing below starts a thread.
    unsafe {
        std::env::set_var("PB_MAPPER_LEGACY_PROTOCOL", "maybe");
    }

    // An invalid value falls back to deny for the legacy protocol.
    assert_eq!(
        AuthConfig::default().legacy_protocol,
        LegacyProtocolPolicy::Deny
    );
}
