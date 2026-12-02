//! The desktop transport: one framed JSON record per message, and its
//! payload, over TLS 1.3 that pins the host's certificate from its invitation
//! (`wire`, `security`); and the host identity that certificate belongs to.

pub mod security;
pub mod wire;

use std::io;

pub use security::HostIdentity;

pub(crate) use pb_mapper_desktop_proto::Invitation;
pub(crate) type Result<T> = io::Result<T>;
/// A failure as `ErrorKind::Other`: a message this crate writes, or an
/// error value, which stays the cause; either way its text is the failure's.
pub(crate) fn error(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(e)
}
