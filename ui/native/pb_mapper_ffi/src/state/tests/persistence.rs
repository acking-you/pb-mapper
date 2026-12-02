//! The saved settings and tunnel list: what a damaged, empty, newer or unwritable one reads as.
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

/// A new handle's state holds the defaults and no credential until it is
/// told its directory, and then takes that directory's configuration.
#[tokio::test]
async fn a_state_reads_nothing_until_its_directory_arrives() {
    let _guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    set_process_msg_header_key(None).unwrap();
    let root = TempRoot::new("unloaded");
    std::fs::create_dir_all(root.path().join("pb-mapper-ui")).unwrap();
    let saved = AppConfig {
        server_address: "relay.example:7666".into(),
        msg_header_key: TEST_ADMIN_KEY.into(),
        ..AppConfig::default()
    };
    std::fs::write(
        root.path().join("pb-mapper-ui").join("config.json"),
        serde_json::to_vec(&saved).unwrap(),
    )
    .unwrap();

    let mut state = PbMapperState::unloaded();
    assert!(state.config == AppConfig::default());
    assert!(!pb_mapper_core::checksum::process_credential_configured());

    state
        .set_app_directory_path(Some(root.path().to_string_lossy().into_owned()))
        .unwrap();
    assert!(state.config == saved);
    assert!(pb_mapper_core::checksum::process_credential_configured());

    set_process_msg_header_key(None).unwrap();
}

/// A connection asked for under `key`, listening on `port`, through
/// whatever relay the state names.
fn connection(key: &str, port: std::net::SocketAddr) -> ConnectSpec {
    ConnectSpec {
        service_key: key.into(),
        local_address: port.to_string(),
        protocol: "TCP".into(),
        enable_keep_alive: false,
        namespace: None,
        direct: DirectOptions {
            allow_direct: true,
            port_mapping: PortMapping::Auto,
        },
    }
}

/// A tunnel list that does not parse is refused, not taken for an empty
/// one: a save would write it over with the one tunnel it saves, and every
/// other one in the file would be gone. Nor does a tunnel start while it is
/// refused: the window lists what is saved, so it could neither show nor
/// stop the tunnel, and says why instead.
#[tokio::test]
async fn a_tunnel_list_that_does_not_parse_is_kept() {
    let (_guard, state, _root) = temp_state("unparsed-lists").await;
    set_process_msg_header_key(Some(TEST_ADMIN_KEY)).unwrap();
    let (services, clients) = {
        let mut state = state.lock().await;
        // Nothing answers there: only the list may refuse these tunnels.
        state.config.server_address = "127.0.0.1:1".into();
        (
            state.config_dir.join("services.json"),
            state.config_dir.join("clients.json"),
        )
    };
    let broken = br#"{"services": {"web": {"service_key": "web","#;
    std::fs::write(&services, broken).unwrap();
    std::fs::write(&clients, broken).unwrap();
    let share = || ShareSpec {
        service_key: "cam".into(),
        local_address: "127.0.0.1:8080".into(),
        protocol: "TCP".into(),
        enable_encryption: true,
        enable_keep_alive: false,
        direct: DirectOptions {
            allow_direct: true,
            port_mapping: PortMapping::Auto,
        },
    };
    let port = pb_mapper_testkit::reserve_addr(pb_mapper_testkit::Transport::Tcp).await;

    let shared = register_service(&state, share()).await;
    let connected = connect_service(&state, connection("cam", port)).await;
    let _ = set_process_msg_header_key(None);
    assert_eq!(connected.err().map(|e| e.code()), Some(ErrorCode::Io));
    assert_eq!(shared.err().map(|e| e.code()), Some(ErrorCode::Io));
    let state = state.lock().await;
    assert!(state.service_runtime.is_empty() && state.client_runtime.is_empty());

    let saved = state.save_service_config(&share());
    assert_eq!(saved.unwrap_err().code(), ErrorCode::Io);
    let saved = state.save_client_config(&connection("cam", port));
    assert_eq!(saved.unwrap_err().code(), ErrorCode::Io);
    assert_eq!(
        state.delete_service_config("web").unwrap_err().code(),
        ErrorCode::Io
    );
    assert_eq!(std::fs::read(&services).unwrap(), broken);
    assert_eq!(std::fs::read(&clients).unwrap(), broken);
    // The lists say why they cannot be shown.
    assert_eq!(
        state.get_service_configs().err().map(|e| e.code()),
        Some(ErrorCode::Io)
    );
    assert_eq!(
        state.get_client_configs().err().map(|e| e.code()),
        Some(ErrorCode::Io)
    );
}

/// A tunnel list that holds nothing, as an earlier version's interrupted
/// write could leave it (empty, or zero-filled after a crash), is an empty
/// list, and a save writes over it: there is no tunnel in it to keep.
#[tokio::test]
async fn a_tunnel_list_that_holds_nothing_is_empty() {
    let (_guard, state, _root) = temp_state("empty-lists").await;
    let state = state.lock().await;
    std::fs::write(state.config_dir.join("services.json"), b"").unwrap();
    std::fs::write(state.config_dir.join("clients.json"), b"\0\0\0\0\n").unwrap();
    assert!(state.get_service_configs().unwrap().is_empty());
    assert!(state.get_client_configs().unwrap().is_empty());

    let port = "127.0.0.1:9090".parse().unwrap();
    state.save_client_config(&connection("cam", port)).unwrap();
    assert_eq!(state.get_client_configs().unwrap()[0].service_key, "cam");
}

/// A tunnel is saved only when it changed, and one whose change cannot be
/// saved is refused, and stopped: the window lists what is saved, so it
/// would show a connection as it was before, or not at all. One that
/// changes nothing needs no write, so it starts on a list that cannot be
/// written: a saved connection resumed, as it always did, and now a share.
#[tokio::test]
async fn a_tunnel_the_list_cannot_hold_as_it_runs_is_refused() {
    let (_guard, state, _root) = temp_state("unsaved-tunnels").await;
    set_process_msg_header_key(Some(TEST_ADMIN_KEY)).unwrap();
    let mut ports = Vec::new();
    for _ in 0..4 {
        ports.push(pb_mapper_testkit::reserve_addr(pb_mapper_testkit::Transport::Tcp).await);
    }
    let [same, moved, elsewhere, new] = ports[..] else {
        unreachable!("four ports were reserved")
    };
    let share = |local: &str| ShareSpec {
        service_key: "web".into(),
        local_address: local.into(),
        protocol: "TCP".into(),
        enable_encryption: true,
        enable_keep_alive: false,
        direct: DirectOptions {
            allow_direct: true,
            port_mapping: PortMapping::Auto,
        },
    };
    let lists = {
        let mut state = state.lock().await;
        // Nothing answers there: a connection waits for its relay.
        state.config.server_address = "127.0.0.1:1".into();
        state.save_client_config(&connection("same", same)).unwrap();
        state
            .save_client_config(&connection("moved", moved))
            .unwrap();
        state.save_service_config(&share("127.0.0.1:8080")).unwrap();
        [
            state.config_dir.join("clients.json"),
            state.config_dir.join("services.json"),
        ]
    };
    let lock = |on| lists.iter().for_each(|list| read_only(list, on));
    lock(true);
    if lists
        .iter()
        .any(|list| std::fs::OpenOptions::new().write(true).open(list).is_ok())
    {
        // Root writes them anyway: nothing here fails to save.
        lock(false);
        let _ = set_process_msg_header_key(None);
        return;
    }

    let resumed = connect_service(&state, connection("same", same)).await;
    let changed = connect_service(&state, connection("moved", elsewhere)).await;
    let added = connect_service(&state, connection("new", new)).await;
    let (share_resumed, share_changed) = {
        let state = state.lock().await;
        (
            state.save_service_config(&share("127.0.0.1:8080")),
            state.save_service_config(&share("127.0.0.1:8081")),
        )
    };
    lock(false);
    let _ = set_process_msg_header_key(None);
    resumed.unwrap();
    assert_eq!(changed.err().map(|e| e.code()), Some(ErrorCode::Io));
    assert_eq!(added.err().map(|e| e.code()), Some(ErrorCode::Io));
    share_resumed.unwrap();
    assert_eq!(share_changed.err().map(|e| e.code()), Some(ErrorCode::Io));
    let state = state.lock().await;
    assert!(state.running_tunnel(false, "same").is_ok());
    assert!(state.running_tunnel(false, "moved").is_err());
    assert!(state.running_tunnel(false, "new").is_err());
}

/// Settings whose directory cannot be made are not saved at all, rather
/// than saved, credential and all, in whatever directory the app runs in.
#[tokio::test]
async fn settings_whose_directory_cannot_be_made_are_refused() {
    let _guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let root = TempRoot::new("no-config-dir");
    std::fs::write(
        root.path().join("pb-mapper-ui"),
        b"where the directory goes",
    )
    .unwrap();
    let mut state = PbMapperState::new(Some(root.path().to_string_lossy().into_owned()));
    let saved = state.update_config(AppConfig {
        msg_header_key: TEST_ADMIN_KEY.into(),
        ..AppConfig::default()
    });
    set_process_msg_header_key(None).unwrap();
    assert_eq!(saved.err().map(|e| e.code()), Some(ErrorCode::Io));
    assert!(!std::path::Path::new("pb_mapper_config.json").exists());
}

/// A tunnel's `updatedAtMs` is when its settings last changed: its creation
/// until they do, whenever the list is read, and not when it is started
/// again as it was.
#[tokio::test]
async fn a_tunnel_reads_as_updated_when_its_settings_change() {
    let (_guard, state, _root) = temp_state("updated-at").await;
    let state = state.lock().await;
    let created = r#""created_at":{"secs_since_epoch":1,"nanos_since_epoch":0}"#;
    std::fs::write(
        state.config_dir.join("services.json"),
        format!(
            r#"{{"services":{{"web":{{"service_key":"web","local_address":"127.0.0.1:8080",
            "protocol":"TCP","enable_encryption":true,"enable_keep_alive":false,{created}}}}}}}"#
        ),
    )
    .unwrap();
    std::fs::write(
        state.config_dir.join("clients.json"),
        format!(
            r#"{{"clients":{{"web":{{"service_key":"web","local_address":"127.0.0.1:9090",
            "protocol":"TCP","enable_keep_alive":false,{created}}}}}}}"#
        ),
    )
    .unwrap();
    let times = |state: &PbMapperState| {
        let share = &state.get_service_configs().unwrap()[0];
        let connection = &state.get_client_configs().unwrap()[0];
        [
            (share.created_at_ms, share.updated_at_ms),
            (connection.created_at_ms, connection.updated_at_ms),
        ]
    };
    assert_eq!(times(&state), [(1000, 1000); 2]);
    let share = |local: &str| ShareSpec {
        service_key: "web".into(),
        local_address: local.into(),
        protocol: "TCP".into(),
        enable_encryption: true,
        enable_keep_alive: false,
        direct: DirectOptions {
            allow_direct: true,
            port_mapping: PortMapping::Auto,
        },
    };
    let unchanged = |port: u16| ConnectSpec {
        enable_keep_alive: false,
        direct: DirectOptions {
            allow_direct: true,
            port_mapping: PortMapping::Auto,
        },
        ..connection("web", std::net::SocketAddr::from(([127, 0, 0, 1], port)))
    };
    state.save_service_config(&share("127.0.0.1:8080")).unwrap();
    state.save_client_config(&unchanged(9090)).unwrap();
    assert_eq!(times(&state), [(1000, 1000); 2]);

    let before = pb_mapper_core::time::unix_millis();
    state.save_service_config(&share("127.0.0.1:8081")).unwrap();
    state.save_client_config(&unchanged(9091)).unwrap();
    let after = times(&state);
    for (created, updated) in after {
        assert_eq!(created, 1000);
        assert!(updated >= before, "{updated} < {before}");
    }
    assert_eq!(times(&state), after, "a read changes nothing");
}

/// Keys a newer build wrote survive this build's saves, at every level it
/// rewrites: the settings the window saves, both tunnel lists, and each
/// share's and connection's entry, saved again or after another's delete.
#[test]
fn keys_a_newer_build_wrote_survive_a_save() {
    use std::ffi::CString;

    let _guard = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
    let root = TempRoot::new("newer-keys");
    let dir = root.path().join("pb-mapper-ui");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        r#"{"server_address":"relay.example:7666","newer":{"kept":[1,2]}}"#,
    )
    .unwrap();
    let entry = |local: &str| {
        format!(
            r#"{{"service_key":"web","local_address":"{local}","protocol":"TCP",
            "enable_encryption":true,"enable_keep_alive":false,
            "created_at":{{"secs_since_epoch":1,"nanos_since_epoch":0}},"newer":"kept"}}"#
        )
    };
    let list = |name: &str, entry: String| {
        let text = format!(r#"{{"{name}":{{"web":{entry}}},"newer":"kept"}}"#);
        std::fs::write(dir.join(format!("{name}.json")), text).unwrap();
    };
    list("services", entry("127.0.0.1:8080"));
    list("clients", entry("127.0.0.1:9090"));
    let read = |name: &str| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(dir.join(name)).unwrap()).unwrap()
    };

    let handle = crate::test_support::test_handle(root.path());
    let text = |value: &str| CString::new(value).unwrap();
    let (server, key, carrier, lan) = (
        text("relay.example:7667"),
        text(""),
        text("tcp"),
        text("quic"),
    );
    // SAFETY: a live handle, and NUL-terminated strings that outlive the call.
    let saved = crate::test_support::take_reply(unsafe {
        crate::config::pb_mapper_update_config(
            std::ptr::from_ref(&handle).cast_mut(),
            server.as_ptr(),
            1,
            key.as_ptr(),
            carrier.as_ptr(),
            1,
            lan.as_ptr(),
        )
    });
    assert_eq!(saved["success"], true, "{saved}");
    let share = |key: &str| ShareSpec {
        service_key: key.into(),
        local_address: "127.0.0.1:8081".into(),
        protocol: "TCP".into(),
        enable_encryption: true,
        enable_keep_alive: false,
        direct: DirectOptions {
            allow_direct: true,
            port_mapping: PortMapping::Auto,
        },
    };
    let port = "127.0.0.1:9091".parse().unwrap();
    handle.runtime.block_on(async {
        let state = handle.state.lock().await;
        for key in ["web", "cam"] {
            state.save_service_config(&share(key)).unwrap();
            state.save_client_config(&connection(key, port)).unwrap();
        }
        state.delete_service_config("cam").unwrap();
    });
    drop(handle);
    set_process_msg_header_key(None).unwrap();

    let config = read("config.json");
    assert_eq!(config["server_address"], "relay.example:7667");
    assert_eq!(config["newer"], serde_json::json!({ "kept": [1, 2] }));
    for (name, list) in [
        ("services", read("services.json")),
        ("clients", read("clients.json")),
    ] {
        assert_eq!(list["newer"], "kept", "{name}");
        let web = &list[name]["web"];
        assert_eq!(web["newer"], "kept", "{name}");
        assert_eq!(web["created_at"]["secs_since_epoch"], 1, "{name}");
    }
    assert_eq!(
        read("services.json")["services"]["web"]["local_address"],
        "127.0.0.1:8081"
    );
    assert!(read("services.json")["services"].get("cam").is_none());
    assert!(
        read("clients.json")["clients"]["cam"]
            .get("newer")
            .is_none()
    );
}

/// The states the window matches on, as it reads them.
#[test]
fn tunnel_states_keep_their_names_on_the_wire() {
    let names = [
        TunnelState::Running,
        TunnelState::Retrying,
        TunnelState::Failed,
        TunnelState::Stopped,
    ]
    .map(|state| serde_json::to_value(state).unwrap());
    assert_eq!(names, ["running", "retrying", "failed", "stopped"]);
}
