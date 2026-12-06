//! The computer invitation: `pbc1.` and base64url (no padding) of a JSON
//! object holding the computer service, the SHA-256 of the host
//! certificate the controller pins, the bearer token, and, when the host
//! also shares its desktop for the fallback path, that desktop's `pbd1.`
//! invitation. Whoever holds it can drive the computer: deliver it privately,
//! never log it, and never put it in a service name.

use crate::valid_service;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::fmt;

const PREFIX: &str = "pbc1.";
const MAX_TEXT: usize = 4096;

#[derive(Clone, PartialEq, Eq)]
pub struct ComputerInvitation {
    pub service: String,
    /// SHA-256 of the host certificate DER.
    pub fingerprint: [u8; 32],
    /// The bearer token, base64url as the host keeps it.
    pub token: String,
    /// The desktop invitation of the same host, for the fallback path.
    pub desktop: Option<String>,
}

impl fmt::Debug for ComputerInvitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComputerInvitation")
            .field("service", &self.service)
            .field("desktop", &self.desktop.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    v: u8,
    s: String,
    f: String,
    t: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    d: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvitationError {
    /// Not a `pbc1.` string at all.
    NotAnInvitation,
    /// A `pbc1.` string that does not decode: mistyped or cut.
    Malformed,
    /// A version this build does not read.
    Version(u8),
}

impl fmt::Display for InvitationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnInvitation => f.write_str("not a computer invitation (pbc1.…)"),
            Self::Malformed => f.write_str("the computer invitation is damaged"),
            Self::Version(v) => write!(f, "computer invitation version {v} is not supported"),
        }
    }
}
impl std::error::Error for InvitationError {}

impl ComputerInvitation {
    pub fn encode(&self) -> String {
        let wire = Wire {
            v: 1,
            s: self.service.clone(),
            f: URL_SAFE_NO_PAD.encode(self.fingerprint),
            t: self.token.clone(),
            d: self.desktop.clone(),
        };
        // Serialising strings and a byte count cannot fail.
        let json = serde_json::to_vec(&wire).unwrap_or_default();
        format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
    }

    pub fn decode(text: &str) -> Result<Self, InvitationError> {
        let text = text.trim();
        let body = text
            .strip_prefix(PREFIX)
            .ok_or(InvitationError::NotAnInvitation)?;
        if text.len() > MAX_TEXT {
            return Err(InvitationError::Malformed);
        }
        let json = URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|_| InvitationError::Malformed)?;
        let wire: Wire = serde_json::from_slice(&json).map_err(|_| InvitationError::Malformed)?;
        if wire.v != 1 {
            return Err(InvitationError::Version(wire.v));
        }
        let fingerprint = URL_SAFE_NO_PAD
            .decode(&wire.f)
            .ok()
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            .ok_or(InvitationError::Malformed)?;
        let token_ok = URL_SAFE_NO_PAD
            .decode(&wire.t)
            .is_ok_and(|bytes| bytes.len() == 32);
        let desktop_ok = wire
            .d
            .as_deref()
            .is_none_or(|d| d.starts_with("pbd1.") && d.len() <= 1024);
        if !valid_service(&wire.s) || !token_ok || !desktop_ok {
            return Err(InvitationError::Malformed);
        }
        Ok(Self {
            service: wire.s,
            fingerprint,
            token: wire.t,
            desktop: wire.d,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ComputerInvitation {
        ComputerInvitation {
            service: "computer:win-dev".into(),
            fingerprint: [7; 32],
            token: URL_SAFE_NO_PAD.encode([9u8; 32]),
            desktop: Some("pbd1.AAAA".into()),
        }
    }

    #[test]
    fn round_trips() {
        let invitation = sample();
        let text = invitation.encode();
        assert!(text.starts_with("pbc1."));
        assert_eq!(
            ComputerInvitation::decode(&format!(" {text}\n")).unwrap(),
            invitation
        );
        let without = ComputerInvitation {
            desktop: None,
            ..sample()
        };
        assert_eq!(
            ComputerInvitation::decode(&without.encode()).unwrap(),
            without
        );
    }

    #[test]
    fn rejects_damage() {
        assert_eq!(
            ComputerInvitation::decode("pbd1.xyz"),
            Err(InvitationError::NotAnInvitation)
        );
        let mut text = sample().encode();
        text.truncate(text.len() - 3);
        assert_eq!(
            ComputerInvitation::decode(&text),
            Err(InvitationError::Malformed)
        );
        let bad_service = ComputerInvitation {
            service: "desktop:x".into(),
            ..sample()
        };
        assert_eq!(
            ComputerInvitation::decode(&bad_service.encode()),
            Err(InvitationError::Malformed)
        );
    }

    #[test]
    fn debug_hides_secrets() {
        let shown = format!("{:?}", sample());
        assert!(!shown.contains(&sample().token));
    }
}
