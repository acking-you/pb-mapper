//! Relays and their tunnels: the relay this computer runs, and the path each tunnel takes.
use super::*;

#[tokio::test]
async fn ui_server_uses_its_writable_config_directory_and_reports_readiness() {
    let (_process_credential_guard, state, _root) = temp_state("server-auth-path").await;
    let quic_port = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|socket| socket.local_addr())
        .unwrap()
        .port();
    let auth_dir = {
        let mut state = state.lock().await;
        let auth_dir = state.config_dir.join("auth");
        state
            .start_server(0, false, Some(quic_port))
            .await
            .expect("UI server should bind and initialize authentication");
        assert!(state.embedded_relay.is_some());
        let status = state.get_local_server_status();
        assert!(status.is_running);
        assert_eq!(status.quic_port, Some(quic_port));
        // Pointing this computer at another relay leaves this one running,
        // and the window keeps saying so.
        let elsewhere = AppConfig {
            server_address: "relay.example:7666".into(),
            ..state.get_config_status()
        };
        state.update_config(elsewhere).unwrap();
        assert!(state.get_local_server_status().is_running);
        auth_dir
    };

    assert!(auth_dir.join("admin.key").is_file());
    let isolated = state
        .lock()
        .await
        .isolated_admin_key()
        .expect("embedded relay should expose its administrator key");
    assert_eq!(isolated.len(), 32);
    state
        .lock()
        .await
        .stop_server()
        .await
        .expect("UI server should stop cleanly");
}

/// Each session of a tunnel goes direct when both ends allow it, and the
/// list says so; a share that keeps to the relay sends its connections
/// there, and the list says at which stage direct gave way.
#[tokio::test]
async fn the_list_says_which_path_each_tunnel_takes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (_process_credential_guard, state, _root) = temp_state("paths").await;
    let relay = pb_mapper_testkit::Relay::start_with_direct(
        "ffi-paths",
        Some(pb_mapper_testkit::loopback_direct()),
    )
    .await;
    set_process_msg_header_key(Some(TEST_ADMIN_KEY)).unwrap();
    state.lock().await.config.server_address = relay.addr().to_string();
    let echo = pb_mapper_testkit::tcp_echo(None).await;
    let backend = echo.addr().to_string();

    let mut ports = Vec::new();
    for (key, direct) in [("direct", true), ("relayed", false)] {
        register_service(
            &state,
            ShareSpec {
                service_key: key.into(),
                local_address: backend.clone(),
                protocol: "TCP".into(),
                enable_encryption: true,
                enable_keep_alive: false,
                direct: DirectOptions {
                    allow_direct: direct,
                    port_mapping: PortMapping::Off,
                },
            },
        )
        .await
        .unwrap();
        let port = pb_mapper_testkit::reserve_addr(pb_mapper_testkit::Transport::Tcp).await;
        connect_service(
            &state,
            ConnectSpec {
                service_key: key.into(),
                local_address: port.to_string(),
                protocol: "TCP".into(),
                enable_keep_alive: false,
                namespace: None,
                direct: DirectOptions {
                    allow_direct: true,
                    port_mapping: PortMapping::Off,
                },
            },
        )
        .await
        .unwrap();
        ports.push(port);
    }
    until_connected(&state, &["direct", "relayed"]).await;

    // One session through each, held open while the list is read.
    let mut sessions = Vec::new();
    for port in ports {
        let mut socket = tokio::net::TcpStream::connect(port).await.unwrap();
        socket.write_all(b"path").await.unwrap();
        let mut echoed = [0; 4];
        tokio::time::timeout(
            pb_mapper_testkit::READY_TIMEOUT,
            socket.read_exact(&mut echoed),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&echoed, b"path");
        sessions.push(socket);
    }

    let state = state.lock().await;
    let path = |key: &str, infos: &[(String, Option<PathInfo>)]| {
        infos
            .iter()
            .find(|(name, _)| name == key)
            .and_then(|(_, path)| path.clone())
            .unwrap_or_else(|| panic!("{key} reports no path"))
    };
    let clients: Vec<_> = state
        .get_client_configs()
        .unwrap()
        .into_iter()
        .map(|client| (client.service_key, client.path))
        .collect();
    let shares: Vec<_> = state
        .get_service_configs()
        .unwrap()
        .into_iter()
        .map(|share| (share.service_key, share.path))
        .collect();

    let direct = path("direct", &clients);
    assert_eq!((direct.active_direct, direct.active_relay), (1, 0));
    assert!(matches!(
        direct.last,
        Some(PathOutcome::Direct { kind: Some(_), .. })
    ));
    assert!(
        direct.link.is_some(),
        "an open direct session reports its link"
    );
    assert_eq!(path("direct", &shares).active_direct, 1);

    // The relay asked the share, which declined: no grant came back.
    let relayed = path("relayed", &clients);
    assert_eq!((relayed.active_direct, relayed.active_relay), (0, 1));
    assert_eq!(
        relayed.last,
        Some(PathOutcome::Relay {
            stage: DirectStage::Discovering
        })
    );
    // As the window reads it; `store_test.dart` parses this same shape.
    assert_eq!(
        serde_json::to_value(&relayed).unwrap()["last"],
        serde_json::json!({ "path": "relay", "stage": "discovering" })
    );
    assert_eq!(relayed.traffic.relay.sent, 4);
    // The share counts the session the relay brought it, too.
    let reached = path("relayed", &shares);
    assert_eq!((reached.active_direct, reached.active_relay), (0, 1));

    drop(sessions);
    drop(state);
    drop((relay, echo));
    let _ = set_process_msg_header_key(None);
}
