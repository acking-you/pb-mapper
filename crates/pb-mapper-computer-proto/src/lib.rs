//! The computer-use protocol: what an agent's controller asks of a computer
//! host, and what it answers. No I/O lives here; the host
//! (`pb-mapper-computer-host`) and the agent (`pb-mapper-computer-agent`)
//! carry these types over TLS 1.3 pinned by the `pbc1.` invitation.
//!
//! A connection starts with [`Header::Hello`] carrying the bearer token, and
//! the host answers [`Header::Welcome`] or [`Header::Denied`]. Every call
//! after that is a [`Header::Call`] whose one payload record holds the
//! request's JSON and, when `binary` is nonzero, that many bytes after it;
//! the host answers a [`Header::Reply`] laid out the same way, whose JSON is
//! an [`Outcome`].

pub mod geometry;
pub mod invite;
pub mod keys;
pub mod message;
mod paths;

pub use geometry::{CaptureMeta, Point, Rect, fit_within};
pub use invite::{ComputerInvitation, InvitationError};
pub use keys::{Chord, KeyName, Modifiers, ParseKeyError};
pub use message::*;
pub use paths::resolve_path;

/// The only protocol each side offers in TLS: a peer of another major
/// version fails the handshake instead of mid-session.
pub const ALPN: &[u8] = b"pb-mapper/computer/1";
/// What `Hello` and `Welcome` carry. Fields added within a version are
/// optional, and an unknown request is answered `unsupported`.
pub const PROTOCOL_VERSION: u32 = 1;
/// What every computer service name starts with.
pub const SERVICE_PREFIX: &str = "computer:";
/// The longest service name, its prefix included.
pub const MAX_SERVICE_LEN: usize = 128;

/// Whether `service` names a computer service: `computer:`, then 1 to 119
/// ASCII letters, digits, periods, underscores, colons or hyphens.
pub fn valid_service(service: &str) -> bool {
    service.starts_with(SERVICE_PREFIX)
        && service.len() > SERVICE_PREFIX.len()
        && service.len() <= MAX_SERVICE_LEN
        && service
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
}

/// The computer service of the machine that shares its desktop as
/// `desktop_service`: `computer:` and the same name. None where that name
/// is too long for one.
pub fn service_beside(desktop_service: &str) -> Option<String> {
    let name = desktop_service
        .strip_prefix("desktop:")
        .unwrap_or(desktop_service);
    let service = format!("{SERVICE_PREFIX}{name}");
    valid_service(&service).then_some(service)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_names() {
        assert!(valid_service("computer:win-dev"));
        assert!(!valid_service("computer:"));
        assert!(!valid_service("desktop:win"));
        assert!(!valid_service("computer:a b"));
        assert!(!valid_service(&format!("computer:{}", "a".repeat(120))));
    }
}
