//! Computer use follows this app's own desktop host: it serves agents while
//! the host shares with control allowed, under the host's identity and
//! token, with the commands and files its owner turned on and no others,
//! and stops when control goes or the host does. Turning agent access off
//! lets go of what agents were working.

use super::*;
use crate::desktop::host::LocalIdentity;
use crate::state::AppConfig;
use pb_mapper_computer_proto::ComputerInvitation;
use pb_mapper_core::test_support::TEST_ADMIN_KEY;
use std::io::{Read as _, Write as _};

/// A desktop whose pictures are the header of a 1600x900 JPEG, which is
/// all an agent reads of them.
struct Jpeg;

impl desktop::Backend for Jpeg {
    fn display(&mut self) -> std::io::Result<desktop::Display> {
        Ok(desktop::Display {
            id: 1,
            name: "jpeg".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        })
    }
    fn capture(&mut self) -> std::io::Result<Vec<u8>> {
        let mut jpeg = vec![
            0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x03, 0x84, 0x06, 0x40, 0x03,
        ];
        jpeg.extend_from_slice(&[0; 15]);
        jpeg.extend_from_slice(&[0xff, 0xd9]);
        Ok(jpeg)
    }
    fn input(&mut self, _: &desktop::Input) -> std::io::Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
}

fn computer_use(handle: &PbMapperHandle) -> Value {
    let reply = call_json(handle, json!({"op": "computer_use_status"}));
    assert_eq!(reply["success"], true, "{reply}");
    reply["data"].clone()
}

/// This app's desktop host, shared with control over a relay of its own,
/// and agents let use this computer beside it.
struct Shared {
    // Fields drop in order: the relay, then the hosts, and the process
    // credential's lock last.
    _relay: pb_mapper_testkit::Relay,
    handle: PbMapperHandle,
    /// The desktop host's `pbd1.`.
    desktop: String,
    /// The computer-use host's `pbc1.`.
    invitation: String,
    _credential: tokio::sync::MutexGuard<'static, ()>,
}

fn share_with_control(root: &TempRoot) -> Shared {
    let handle = new_handle(root);
    let credential = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
    let relay = handle
        .runtime
        .block_on(pb_mapper_testkit::Relay::start("ffi-computer-use"));
    handle
        .state
        .blocking_lock()
        .update_config(AppConfig {
            server_address: relay.addr().to_string(),
            msg_header_key: TEST_ADMIN_KEY.into(),
            ..AppConfig::default()
        })
        .unwrap();
    let client = handle.state.blocking_lock().relay_client().unwrap();

    // This app's host, held as `host_start` holds one.
    let identity = desktop::HostIdentity::generate().unwrap();
    let mut options = desktop::HostOptions::new("desktop:ffi-cu");
    options.allow_control = true;
    options.allow_direct = false;
    let host = handle
        .runtime
        .block_on(
            desktop::Host::builder(options)
                .identity(identity.clone())
                .backend(|| Ok(Jpeg))
                .start(&client),
        )
        .unwrap();
    let desktop = host.invitation().encode();
    {
        let mut slot = handle.desktop.host.blocking_lock();
        slot.host = Some(host);
        slot.identity = Some(LocalIdentity {
            scope: trust::Scope {
                directory: root.path().to_path_buf(),
                relay: relay.addr().to_string(),
                namespace: client.credential_namespace(),
            },
            identity,
            settings: trust::Settings {
                service: "desktop:ffi-cu".into(),
                display_id: 1,
                allow_control: true,
                relay_only: true,
                privileged: false,
                auto_start: false,
                background: false,
            },
            remembered: false,
            relay: HostRelay::new(client.clone(), crate::state::process_credential().unwrap()),
        });
    }

    // On: it serves at once, its invitation carrying the desktop's, and it
    // lists this computer.
    let enable =
        json!({"op": "computer_use_set_host", "enabled": true, "shell": false, "files": false});
    let reply = call_json(&handle, enable);
    assert_eq!(reply["success"], true, "{reply}");
    let status = reply["data"].clone();
    assert_eq!(
        (
            &status["host"]["running"],
            &status["host"]["service"],
            &status["host"]["blocked"]
        ),
        (&json!(true), &json!("computer:ffi-cu"), &Value::Null),
        "{status}"
    );
    let invitation = status["host"]["invitation"].as_str().unwrap().to_string();
    assert_eq!(
        status["computers"],
        json!([{"id": "this", "name": "ffi-cu", "source": "this", "native": true,
            "desktop": true, "connected": false}])
    );
    Shared {
        handle,
        desktop,
        invitation,
        _relay: relay,
        _credential: credential,
    }
}

/// The status and the whole answer of a POST of `body` to the gateway at
/// `port`, holding `token`.
fn post(port: u16, path: &str, token: &str, body: &Value) -> (u16, String) {
    let body = body.to_string();
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let status = answer
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    (status, answer)
}

#[test]
fn computer_use_serves_beside_the_apps_host_while_it_allows_control() {
    let root = TempRoot::new("computer-use-follows");
    let shared = share_with_control(&root);
    let (handle, invitation) = (&shared.handle, shared.invitation.as_str());
    // The device preference applies to the running host immediately and
    // survives the native service being stopped and started again.
    let limits = json!({"total": 2, "humans": 2, "agents": 1});
    let changed = call_json(handle, json!({"op":"host_control_limits", "limits":limits}));
    assert_eq!(changed["data"]["roster"]["limits"], limits, "{changed}");
    let decoded = ComputerInvitation::decode(invitation).unwrap();
    assert_eq!(decoded.desktop.as_deref(), Some(shared.desktop.as_str()));
    // Both paths answer, under the desktop host's identity.
    let check = call_json(handle, json!({"op": "computer_use_check", "id": "this"}));
    assert_eq!(check["success"], true, "{check}");
    assert_eq!(check["data"]["path"], "native", "{check}");
    assert_eq!(check["data"]["desktop"]["ok"], true, "{check}");
    // Listed as this computer, its own invitation adds no second one.
    let again = call_json(
        handle,
        json!({"op": "computer_use_add", "invitation": invitation}),
    );
    assert_eq!(again["code"], "ALREADY_EXISTS", "{again}");

    // Through the endpoint, agents get what the owner turned on and no
    // more: commands only once they are on, files not with them, and
    // commands no longer once they are off again.
    let on = call_json(
        handle,
        json!({"op": "computer_use_set_gateway", "enabled": true, "port": 0}),
    );
    assert_eq!(on["success"], true, "{on}");
    let port = u16::try_from(on["data"]["gateway"]["port"].as_u64().unwrap()).unwrap();
    let token = on["data"]["gateway"]["token"].as_str().unwrap().to_string();
    let run = |allowed: u16| {
        let command = json!({"command": "exit 0"});
        let (status, answer) = post(
            port,
            "/v1/computers/this/tools/run_command",
            &token,
            &command,
        );
        assert_eq!(status, allowed, "{answer}");
    };
    let powers = |shell: bool| {
        let set = json!({"op": "computer_use_set_host", "enabled": true, "shell": shell,
            "files": false});
        let reply = call_json(handle, set);
        assert_eq!(reply["data"]["host"]["running"], true, "{reply}");
    };
    run(403);
    powers(true);
    run(200);
    let read = json!({"path": "~/nothing-here"});
    let (status, answer) = post(port, "/v1/computers/this/tools/read_file", &token, &read);
    assert_eq!(status, 403, "{answer}");
    powers(false);
    run(403);

    // Owner-selected files can cross from the ordinary host UI to the
    // workbench while the machine's general file API is disabled.
    let enabled = call_json(
        handle,
        json!({
            "op":"exchange_enable","directory":root.path(),"ssh":false,
            "clipboard":true
        }),
    );
    let session = enabled["data"]["snapshot"]["session"].as_str().unwrap();
    let joined = call_json(
        handle,
        json!({
            "op":"exchange_snapshot","host":false,"computer":"this"
        }),
    );
    assert_eq!(joined["data"]["snapshot"]["session"], session, "{joined}");
    let source = root.path().join("sample");
    let saved = root.path().join("received");
    std::fs::write(&source, [0, 1, 255]).unwrap();
    let sent = call_json(
        handle,
        json!({
            "op":"exchange_transfer","host":true,"session":session,
            "transfer":"send","path":source,"name":"sample.bin"
        }),
    );
    let id = sent["data"]["file"]["id"].as_str().unwrap();
    let downloaded = call_json(
        handle,
        json!({
            "op":"exchange_transfer","host":false,"session":session,"computer":"this",
            "transfer":"save","path":saved,"id":id
        }),
    );
    assert_eq!(downloaded["success"], true, "{downloaded}");
    assert_eq!(std::fs::read(&saved).unwrap(), [0, 1, 255]);
    let published = call_json(
        handle,
        json!({
            "op":"computer_use_tool","id":"this","name":"share_clipboard",
            "arguments":{"text":" 000004 ","exchange_session":session}
        }),
    );
    assert_eq!(published["data"]["ok"], true, "{published}");
    let host = call_json(
        handle,
        json!({"op":"exchange_snapshot","host":true,"session":session}),
    );
    assert_eq!(host["data"]["snapshot"]["clipboard"]["text"], " 000004 ");
    let history = call_json(handle, json!({"op":"computer_use_activity","id":"this"}));
    assert_eq!(history["data"]["events"][0]["name"], "share_clipboard");
    assert_eq!(history["data"]["events"][0]["mine"], true);
    assert!(!history.to_string().contains("000004 "));

    // Agent access off lets go of what agents worked: the computer stays
    // listed, its connections do not.
    assert_eq!(computer_use(handle)["computers"][0]["connected"], true);
    let off = call_json(
        handle,
        json!({"op": "computer_use_set_gateway", "enabled": false}),
    );
    assert_eq!(
        (
            &off["data"]["computers"][0]["id"],
            &off["data"]["computers"][0]["connected"]
        ),
        (&json!("this"), &json!(false)),
        "{off}"
    );

    // View-only: it stops, and says why.
    let view_only = call_json(
        handle,
        json!({"op": "host_permission", "allow_control": false}),
    );
    assert_eq!(view_only["success"], true, "{view_only}");
    let ended = call_json(
        handle,
        json!({"op":"exchange_snapshot","host":true,"session":session}),
    );
    assert_eq!(ended["success"], false);
    let status = computer_use(handle);
    assert_eq!(
        (&status["host"]["running"], &status["host"]["blocked"]),
        (&json!(false), &json!("view_only"))
    );
    assert_eq!(status["computers"], json!([]));

    // Control again: it serves again, under the same invitation.
    let control = call_json(
        handle,
        json!({"op": "host_permission", "allow_control": true}),
    );
    assert_eq!(control["success"], true, "{control}");
    let status = computer_use(handle);
    assert_eq!(status["host"]["running"], true, "{status}");
    assert_eq!(status["host"]["invitation"], invitation);

    let current = call_json(handle, json!({"op":"host_operators"}));
    assert_eq!(current["data"]["roster"]["limits"], limits);
    assert_eq!(current["data"]["run"], changed["data"]["run"]);
    let saved = handle.state.blocking_lock().load_config().unwrap();
    assert_eq!(json!(saved.control_limits), limits);

    // The desktop host stops, and computer use with it.
    let stopped = call_json(handle, json!({"op": "host_stop", "on_exit": true}));
    assert_eq!(stopped["success"], true, "{stopped}");
    let status = computer_use(handle);
    assert_eq!(
        (
            &status["host"]["enabled"],
            &status["host"]["running"],
            &status["host"]["blocked"]
        ),
        (&json!(true), &json!(false), &json!("no_desktop_host"))
    );
    assert_eq!(status["computers"], json!([]));
}
