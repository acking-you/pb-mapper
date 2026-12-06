//! The gateway's secrets: its bearer token and its session ids, random, and
//! the token compared in constant time.

use crate::GatewayError;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom, SystemRandom};
use subtle::ConstantTimeEq;

/// The shortest token a gateway takes.
pub(crate) const MIN_TOKEN: usize = 16;

/// A new bearer token: 32 random bytes as base64url, 43 characters.
pub fn generate_token() -> Result<String, GatewayError> {
    random::<32>()
}

/// `N` random bytes as base64url.
pub(crate) fn random<const N: usize>() -> Result<String, GatewayError> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| GatewayError::Random)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Whether `presented` is `expected`, taking as long whichever byte
/// differs.
pub(crate) fn matches(expected: &str, presented: &str) -> bool {
    bool::from(expected.as_bytes().ct_eq(presented.as_bytes()))
}
