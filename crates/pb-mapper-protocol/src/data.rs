//! Optional data encryption, negotiated independently on each relay leg.
//! The authenticated setup response selects a format before application I/O.
//!
//! ```text
//!                  one shared key K per relay leg
//! Endpoint  ---- nonce = 00000000 | counter:u64be ----> Relay
//! Endpoint  <--- nonce = 00000001 | counter:u64be ----- Relay
//!                        4 bytes       8 bytes
//!
//! Setup:    install K and a fixed prefix; no data-key derivation or extra RTT.
//! Per frame: increment the local counter, then one AES-GCM operation.
//! Wire:     checksum:u32 | length:u32 | ciphertext | tag[16] (unchanged).
//! ```
//!
//! Counters start at zero independently. Prefixes keep their nonce spaces
//! disjoint under K. The other relay leg has its own fresh key and counters.

use pb_mapper_core::checksum::AesKeyType;
use pb_mapper_core::codec::{Aes256GcmDeCodec, Aes256GcmEnCodec};
use pb_mapper_core::error::Result;

use crate::secure::{HeaderProtocol, protocol_error};

/// Version with disjoint directional nonce prefixes and checked 64-bit counters.
pub const DATA_PROTOCOL_V2: u16 = 2;

/// Negotiated key material for exactly one endpoint-to-relay connection.
/// Debug output intentionally never includes the secret.
#[derive(Clone, Copy)]
pub struct DataCodec {
    key: AesKeyType,
    protocol: Option<u16>,
}

impl DataCodec {
    /// Wrap an existing legacy key without changing its wire encoding.
    pub fn legacy(key: AesKeyType) -> Self {
        Self {
            key,
            protocol: None,
        }
    }

    /// Validate an authenticated response. Unknown selections are errors and
    /// must never cause another connection in a weaker mode.
    pub fn from_response(
        key: Option<AesKeyType>,
        protocol: Option<u16>,
        offered_v2: bool,
    ) -> Result<Option<Self>> {
        if protocol.is_some()
            && (protocol != Some(DATA_PROTOCOL_V2) || !offered_v2 || key.is_none())
        {
            return Err(protocol_error("invalid data protocol selection"));
        }
        Ok(key.map(|key| Self { key, protocol }))
    }

    /// Select only a capability received through authenticated control-v2.
    pub fn negotiate(key: AesKeyType, offer: Option<u16>, header: HeaderProtocol) -> Result<Self> {
        Self::validate_offer(offer, header)?;
        Ok(Self {
            key,
            protocol: offer,
        })
    }

    /// Reject unknown or unauthenticated selections before any setup response.
    pub fn validate_offer(offer: Option<u16>, header: HeaderProtocol) -> Result<()> {
        if offer.is_some() && (offer != Some(DATA_PROTOCOL_V2) || header != HeaderProtocol::V2) {
            return Err(protocol_error("unsupported data protocol offer"));
        }
        Ok(())
    }

    /// The per-leg secret sent inside the authenticated setup response.
    pub fn key(self) -> AesKeyType {
        self.key
    }

    /// Omit the field completely when interoperating with a legacy peer.
    pub fn protocol(self) -> Option<u16> {
        self.protocol
    }

    /// Receiving and sending codecs from the local endpoint's perspective.
    pub fn endpoint_codecs(self) -> Result<(Aes256GcmDeCodec, Aes256GcmEnCodec)> {
        self.codecs(false)
    }

    /// Receiving and sending codecs from the relay's perspective.
    pub fn relay_codecs(self) -> Result<(Aes256GcmDeCodec, Aes256GcmEnCodec)> {
        self.codecs(true)
    }

    fn codecs(self, relay: bool) -> Result<(Aes256GcmDeCodec, Aes256GcmEnCodec)> {
        if self.protocol.is_none() {
            return Ok((
                crate::get_decodec(&self.key)?,
                crate::get_encodec(&self.key)?,
            ));
        }
        // Both directions reuse the per-leg key. Disjoint nonce prefixes avoid
        // key derivation at setup and leave the per-frame encryption path intact.
        let (read_prefix, write_prefix) = if relay {
            ([0; 4], [0, 0, 0, 1])
        } else {
            ([0, 0, 0, 1], [0; 4])
        };
        Ok((
            Aes256GcmDeCodec::try_new_data_v2(&self.key, read_prefix)
                .map_err(|_| protocol_error("invalid data-v2 read key"))?,
            Aes256GcmEnCodec::try_new_data_v2(&self.key, write_prefix)
                .map_err(|_| protocol_error("invalid data-v2 write key"))?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_mapper_core::codec::Encryptor;

    fn seal(codec: &mut Aes256GcmEnCodec, bytes: &[u8]) -> Vec<u8> {
        let mut bytes = bytes.to_vec();
        let tag = codec.encrypt(&mut bytes).unwrap();
        bytes.extend_from_slice(tag.as_ref());
        bytes
    }

    #[test]
    fn data_v2_wire_vectors_reuse_the_leg_key_with_direction_prefixes() {
        // Independently generated AES-256-GCM vectors: key = [41; 32],
        // plaintext = "same bytes", counter = 0, empty additional data.
        let codec = DataCodec::negotiate([41; 32], Some(2), HeaderProtocol::V2).unwrap();
        let (_, mut endpoint) = codec.endpoint_codecs().unwrap();
        let (_, mut relay) = codec.relay_codecs().unwrap();
        for (writer, expected) in [
            (
                &mut endpoint,
                "c510ef0e480d4056924b6e20a9b85e00b219337e7a0a7efa4764",
            ),
            (
                &mut relay,
                "11bab01eb9f5caa4320d07b0ca94af01960d51d3873d8e7a09be",
            ),
        ] {
            let actual: String = seal(writer, b"same bytes")
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(actual, expected);
        }
    }
}
