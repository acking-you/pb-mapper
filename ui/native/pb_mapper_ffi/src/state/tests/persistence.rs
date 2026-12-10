//! The saved settings: one saved before LAN-first could be switched off.
use super::*;

/// A config.json saved before LAN-first could be switched off, or the
/// LAN transport chosen, loads with LAN-first on over QUIC; and a change
/// of either alone leaves the relay settings the same.
#[test]
fn a_config_saved_before_the_switch_tries_the_lan_first() {
    let saved: AppConfig = serde_json::from_str(
        r#"{"server_address":"relay.example:7666","keep_alive_enabled":true,
                "msg_header_key":"","relay_transport":"quic"}"#,
    )
    .unwrap();
    assert!(saved.lan_first);
    assert_eq!(saved.lan_transport, LanTransport::Quic);
    let off = AppConfig {
        lan_first: false,
        lan_transport: LanTransport::Tcp,
        ..saved.clone()
    };
    assert!(off.same_relay(&saved));
    let written = serde_json::to_string(&off).unwrap();
    assert!(written.contains(r#""lan_transport":"tcp""#));
    assert!(serde_json::from_str::<AppConfig>(&written).unwrap() == off);
    assert!(!off.same_relay(&AppConfig {
        relay_transport: RelayTransport::Tcp,
        ..saved
    }));
}
