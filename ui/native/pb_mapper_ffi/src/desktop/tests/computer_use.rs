//! Computer use follows this app's own desktop host: it serves agents while
//! the host shares with control allowed, under the host's identity and
//! token, and stops when control goes or the host does.

use super::*;
use crate::state::AppConfig;
use pb_mapper_computer_proto::ComputerInvitation;
use pb_mapper_core::test_support::TEST_ADMIN_KEY;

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

#[test]
fn computer_use_serves_beside_the_apps_host_while_it_allows_control() {
    let root = TempRoot::new("computer-use-follows");
    let handle = new_handle(&root);
    let _credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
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
    let shared = host.invitation().encode();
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
    let decoded = ComputerInvitation::decode(&invitation).unwrap();
    assert_eq!(decoded.desktop.as_deref(), Some(shared.as_str()));
    assert_eq!(
        status["computers"],
        json!([{"id": "this", "name": "ffi-cu", "source": "this", "native": true,
            "desktop": true, "connected": false}])
    );
    // Both paths answer, under the desktop host's identity.
    let check = call_json(&handle, json!({"op": "computer_use_check", "id": "this"}));
    assert_eq!(check["success"], true, "{check}");
    assert_eq!(check["data"]["path"], "native", "{check}");
    assert_eq!(check["data"]["desktop"]["ok"], true, "{check}");

    // An op that withdraws control runs with it stopped already: agents
    // lose this computer no later than a viewer does. Control kept, it
    // serves again after.
    let during = handle
        .runtime
        .block_on(crate::computer_use::withdrawing(&handle, async {
            crate::computer_use::call(&handle, json!({"op": "computer_use_status"})).await
        }))
        .unwrap();
    assert_eq!(
        (&during["host"]["running"], &during["computers"]),
        (&json!(false), &json!([]))
    );
    handle
        .runtime
        .block_on(crate::computer_use::desktop_host_changed(&handle));
    let status = computer_use(&handle);
    assert_eq!(status["host"]["invitation"], invitation, "{status}");
    for (op, withdraws) in [
        (
            json!({"op": "host_permission", "allow_control": false}),
            true,
        ),
        (
            json!({"op": "host_permission", "allow_control": true}),
            false,
        ),
        (json!({"op": "host_stop"}), true),
        (json!({"op": "trust_revoke"}), true),
        (json!({"op": "host_set_display", "display_id": 2}), false),
    ] {
        let request: Request = serde_json::from_value(op.clone()).unwrap();
        assert_eq!(request.withdraws_control(), withdraws, "{op}");
    }

    // View-only: it stops, and says why.
    let view_only = call_json(
        &handle,
        json!({"op": "host_permission", "allow_control": false}),
    );
    assert_eq!(view_only["success"], true, "{view_only}");
    let status = computer_use(&handle);
    assert_eq!(
        (&status["host"]["running"], &status["host"]["blocked"]),
        (&json!(false), &json!("view_only"))
    );
    assert_eq!(status["computers"], json!([]));

    // Control again: it serves again, under the same invitation.
    let control = call_json(
        &handle,
        json!({"op": "host_permission", "allow_control": true}),
    );
    assert_eq!(control["success"], true, "{control}");
    let status = computer_use(&handle);
    assert_eq!(status["host"]["running"], true, "{status}");
    assert_eq!(status["host"]["invitation"], invitation);

    // The desktop host stops, and computer use with it.
    let stopped = call_json(&handle, json!({"op": "host_stop", "on_exit": true}));
    assert_eq!(stopped["success"], true, "{stopped}");
    let status = computer_use(&handle);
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
