//! The computer-use ops as the app calls them: what they accept, what
//! STATUS says, the computers added for agents and how they are kept, and
//! the gateway's port, token and restore.

use super::live::{ComputerUse, HOST_SUPPORTED};
use crate::handle::PbMapperHandle;
use crate::test_support::{TempRoot, take_reply, test_handle};
use base64::Engine;
use pb_mapper::desktop::{HostIdentity, trust::Sealer};
use pb_mapper_computer_proto::ComputerInvitation;
use pb_mapper_core::test_support::{PROCESS_CREDENTIAL_TEST_LOCK, TEST_ADMIN_KEY};
use serde_json::{Value, json};
use std::ffi::CString;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// XOR with a key byte, tagged with it: another key opens nothing, as
/// another user's Keychain or DPAPI does not.
struct Xor(u8);

impl Sealer for Xor {
    fn seal(&self, plain: &[u8]) -> pb_mapper::desktop::Result<Vec<u8>> {
        let mut sealed: Vec<u8> = plain.iter().map(|byte| byte ^ self.0).collect();
        sealed.push(self.0);
        Ok(sealed)
    }
    fn open(&self, sealed: &[u8]) -> pb_mapper::desktop::Result<Vec<u8>> {
        match sealed.split_last() {
            Some((&key, body)) if key == self.0 => Ok(body.iter().map(|byte| byte ^ key).collect()),
            _ => Err(std::io::Error::other("sealed by another key")),
        }
    }
}

/// A Keychain the owner may leave locked, or deny: while `locked`, every
/// seal and open fails, as a Keychain call does then; else `Xor`.
struct Lockable {
    locked: Arc<AtomicBool>,
    key: Xor,
}

impl Sealer for Lockable {
    fn seal(&self, plain: &[u8]) -> pb_mapper::desktop::Result<Vec<u8>> {
        if self.locked.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("the Keychain is locked"));
        }
        self.key.seal(plain)
    }
    fn open(&self, sealed: &[u8]) -> pb_mapper::desktop::Result<Vec<u8>> {
        if self.locked.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("the Keychain is locked"));
        }
        self.key.open(sealed)
    }
}

/// A handle rooted in `root` whose added computers `Xor` seals, never the
/// login Keychain.
fn handle(root: &TempRoot) -> PbMapperHandle {
    sealed_by(root, Xor(0x5a))
}

/// A handle rooted in `root` whose added computers `sealer` seals.
fn sealed_by(root: &TempRoot, sealer: impl Sealer + Send + Sync + 'static) -> PbMapperHandle {
    let mut handle = {
        let _credential = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
        test_handle(root.path())
    };
    handle.computer_use = Arc::new(ComputerUse::with_sealer(Some(Box::new(sealer))));
    handle
}

fn call(handle: &PbMapperHandle, request: Value) -> Value {
    let request = CString::new(request.to_string()).unwrap();
    // SAFETY: a live handle and a NUL-terminated request.
    take_reply(unsafe {
        crate::pb_mapper_desktop_call_json(std::ptr::from_ref(handle).cast_mut(), request.as_ptr())
    })
}

fn ok(reply: Value) -> Value {
    assert_eq!(reply["success"], true, "{reply}");
    reply["data"].clone()
}

fn code(reply: &Value) -> String {
    assert_eq!(reply["success"], false, "{reply}");
    reply["code"].as_str().unwrap_or_default().to_string()
}

fn status(handle: &PbMapperHandle) -> Value {
    ok(call(handle, json!({"op": "computer_use_status"})))
}

fn desktop_invitation(name: &str) -> String {
    HostIdentity::generate()
        .unwrap()
        .invitation(format!("desktop:{name}"))
        .unwrap()
        .encode()
}

/// The status line of a GET on the gateway at `port` with `token`.
fn get(port: u16, path: &str, token: &str) -> u16 {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn requests_are_strict_and_status_says_everything_once() {
    let root = TempRoot::new("computer-use-status");
    let handle = handle(&root);
    for refused in [
        json!({"op": "computer_use_status", "verbose": true}),
        json!({"op": "computer_use_launch"}),
        json!({"op": "computer_use_set_host", "enabled": true}),
        json!({"op": "computer_use_set_gateway", "enabled": true, "port": 70000}),
        json!({"op": "computer_use_check"}),
    ] {
        assert_eq!(
            code(&call(&handle, refused.clone())),
            "INVALID_ARGUMENT",
            "{refused}"
        );
    }
    let status = status(&handle);
    assert_eq!(
        status["supported"],
        json!({"host": HOST_SUPPORTED, "gateway": true, "remember": true})
    );
    let blocked = if HOST_SUPPORTED {
        "no_desktop_host"
    } else {
        "unsupported"
    };
    assert_eq!(
        status["host"],
        json!({"enabled": false, "running": false, "service": null, "invitation": null,
            "shell": false, "files": false, "blocked": blocked, "error": null,
            "error_code": null})
    );
    assert_eq!(
        status["gateway"],
        json!({"enabled": false, "running": false, "port": 47391, "url": null,
            "mcp_url": null, "token": null, "error": null, "error_code": null})
    );
    assert_eq!(status["computers"], json!([]));
    assert_eq!(status["added"], "available");
}

/// Agents may use this computer only on a Mac or a Windows PC, and only
/// while the app shares its desktop with control allowed: on, it waits for
/// that and says so.
#[test]
fn the_host_waits_for_the_apps_own_sharing_where_it_can_run() {
    let root = TempRoot::new("computer-use-host-setting");
    let handle = handle(&root);
    let enable =
        json!({"op": "computer_use_set_host", "enabled": true, "shell": true, "files": false});
    if !HOST_SUPPORTED {
        assert_eq!(code(&call(&handle, enable)), "UNSUPPORTED");
        assert_eq!(status(&handle)["host"]["enabled"], false);
        return;
    }
    let host = ok(call(&handle, enable))["host"].clone();
    assert_eq!(
        (
            &host["enabled"],
            &host["running"],
            &host["shell"],
            &host["files"],
            &host["blocked"]
        ),
        (
            &json!(true),
            &json!(false),
            &json!(true),
            &json!(false),
            &json!("no_desktop_host")
        )
    );
    let off =
        json!({"op": "computer_use_set_host", "enabled": false, "shell": false, "files": false});
    assert_eq!(ok(call(&handle, off))["host"]["enabled"], false);
}

#[test]
fn added_computers_are_renamed_kept_sealed_and_removed() {
    let root = TempRoot::new("computer-use-computers");
    let handle = handle(&root);
    let office = desktop_invitation("office");
    let added = ok(call(
        &handle,
        json!({"op": "computer_use_add", "invitation": office}),
    ));
    let id = added["computers"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 32);
    assert_eq!(
        added["computers"],
        json!([{"id": id, "name": "office", "source": "added", "native": false,
            "desktop": true, "connected": false}])
    );
    // The same computer again, and what is no invitation, are refused.
    let again = json!({"op": "computer_use_add", "invitation": office, "name": "Again"});
    assert_eq!(code(&call(&handle, again)), "ALREADY_EXISTS");
    for broken in [
        "pbd1.AAAA",
        "pbc1.AAAA",
        "hello",
        "pbmt1_a-temporary-credential",
    ] {
        let reply = call(
            &handle,
            json!({"op": "computer_use_add", "invitation": broken}),
        );
        assert_eq!(code(&reply), "INVALID_INVITATION", "{broken}");
    }
    // A computer invitation names its computer service.
    let lab = ComputerInvitation {
        service: "computer:lab".into(),
        fingerprint: [1; 32],
        token: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([2u8; 32]),
        desktop: None,
    }
    .encode();
    let added = ok(call(
        &handle,
        json!({"op": "computer_use_add", "invitation": lab, "name": " Lab "}),
    ));
    assert_eq!(
        (
            &added["computers"][1]["name"],
            &added["computers"][1]["native"],
            &added["computers"][1]["desktop"]
        ),
        (&json!("Lab"), &json!(true), &json!(false))
    );
    let renamed = json!({"op": "computer_use_rename", "id": id, "name": "Front office"});
    ok(call(&handle, renamed));
    let empty = json!({"op": "computer_use_rename", "id": id, "name": "  "});
    assert_eq!(code(&call(&handle, empty)), "INVALID_ARGUMENT");

    // Sealed: the file holds neither invitation in the clear, and the next
    // run finds both as they were left.
    let sealed = std::fs::read(
        root.path()
            .join("pb-mapper-ui")
            .join("computer-use-computers.sealed"),
    )
    .unwrap();
    for secret in [office.as_bytes(), lab.as_bytes()] {
        assert!(!sealed.windows(secret.len()).any(|bytes| bytes == secret));
    }
    drop(handle);
    let reopened = self::handle(&root);
    let computers = status(&reopened)["computers"].clone();
    assert_eq!(computers.as_array().unwrap().len(), 2);
    assert_eq!(
        (&computers[0]["id"], &computers[0]["name"]),
        (&json!(id), &json!("Front office"))
    );

    ok(call(
        &reopened,
        json!({"op": "computer_use_remove", "id": id}),
    ));
    assert_eq!(
        code(&call(
            &reopened,
            json!({"op": "computer_use_remove", "id": id})
        )),
        "NOT_FOUND"
    );
    assert_eq!(status(&reopened)["computers"].as_array().unwrap().len(), 1);
    // Nothing to add without a live viewer session, nothing to check that
    // is not listed.
    assert_eq!(
        code(&call(&reopened, json!({"op": "computer_use_add_session"}))),
        "NOT_FOUND"
    );
    assert_eq!(
        code(&call(
            &reopened,
            json!({"op": "computer_use_check", "id": "nobody"})
        )),
        "NOT_FOUND"
    );
    assert_eq!(
        code(&call(
            &reopened,
            json!({"op": "computer_use_preview", "id": "nobody", "max_size": 320})
        )),
        "NOT_FOUND"
    );
}

/// Where nothing seals them (Linux), added computers are told to last for
/// the session, and do: their invitations are bearer secrets, and none is
/// written in the clear.
#[test]
fn where_nothing_seals_them_added_computers_are_never_written() {
    let root = TempRoot::new("computer-use-unsealed");
    let unsealed = |root: &TempRoot| {
        let mut handle = {
            let _credential = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
            test_handle(root.path())
        };
        handle.computer_use = Arc::new(ComputerUse::with_sealer(None));
        handle
    };
    let handle = unsealed(&root);
    let added = ok(call(
        &handle,
        json!({"op": "computer_use_add", "invitation": desktop_invitation("office")}),
    ));
    assert_eq!(added["supported"]["remember"], false);
    assert_eq!(added["computers"][0]["name"], "office");
    let kept: Vec<_> = std::fs::read_dir(root.path().join("pb-mapper-ui"))
        .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
        .unwrap_or_default();
    assert!(
        !kept
            .iter()
            .any(|name| name.to_string_lossy().contains("computers")),
        "{kept:?}"
    );
    drop(handle);
    assert_eq!(status(&unsealed(&root))["computers"], json!([]));
}

/// While what seals the added computers refuses (a locked or denied
/// Keychain, DPAPI failing), they are left as they are: status says they
/// are unavailable, a change is `AGENT_COMPUTERS_UNAVAILABLE` and saves
/// nothing over them, and the first change once it answers finds them. A
/// file only another key opens is set aside instead, and the next change
/// replaces it.
#[test]
fn a_refusing_sealer_leaves_the_added_computers_as_they_were() {
    let root = TempRoot::new("computer-use-refused");
    let locked = Arc::new(AtomicBool::new(false));
    let lockable = |key| Lockable {
        locked: Arc::clone(&locked),
        key: Xor(key),
    };
    let handle = sealed_by(&root, lockable(0x5a));
    let office = desktop_invitation("office");
    let added = ok(call(
        &handle,
        json!({"op": "computer_use_add", "invitation": office}),
    ));
    let id = added["computers"][0]["id"].as_str().unwrap().to_string();
    let file = root
        .path()
        .join("pb-mapper-ui")
        .join("computer-use-computers.sealed");
    let saved = std::fs::read(&file).unwrap();
    drop(handle);

    locked.store(true, Ordering::Relaxed);
    let handle = sealed_by(&root, lockable(0x5a));
    let refused = status(&handle);
    assert_eq!(
        (&refused["added"], &refused["computers"]),
        (&json!("unavailable"), &json!([]))
    );
    let lab = desktop_invitation("lab");
    for change in [
        json!({"op": "computer_use_add", "invitation": lab}),
        json!({"op": "computer_use_rename", "id": id, "name": "Front office"}),
        json!({"op": "computer_use_remove", "id": id}),
    ] {
        let reply = call(&handle, change.clone());
        assert_eq!(code(&reply), "AGENT_COMPUTERS_UNAVAILABLE", "{change}");
    }
    assert_eq!(std::fs::read(&file).unwrap(), saved);

    locked.store(false, Ordering::Relaxed);
    let renamed = ok(call(
        &handle,
        json!({"op": "computer_use_rename", "id": id, "name": "Front office"}),
    ));
    assert_eq!(renamed["added"], "available");
    assert_eq!(
        (
            &renamed["computers"][0]["id"],
            &renamed["computers"][0]["name"]
        ),
        (&json!(id), &json!("Front office"))
    );
    // Refusing again once they were read (a Keychain locked since), a change
    // answers the same and saves nothing.
    let kept = std::fs::read(&file).unwrap();
    locked.store(true, Ordering::Relaxed);
    let reply = call(
        &handle,
        json!({"op": "computer_use_add", "invitation": lab}),
    );
    assert_eq!(code(&reply), "AGENT_COMPUTERS_UNAVAILABLE");
    assert_eq!(std::fs::read(&file).unwrap(), kept);
    locked.store(false, Ordering::Relaxed);
    drop(handle);

    // Another key opens nothing: set aside, and replaced by the next add.
    let other = sealed_by(&root, lockable(0x11));
    let unreadable = status(&other);
    assert_eq!(
        (&unreadable["added"], &unreadable["computers"]),
        (&json!("available"), &json!([]))
    );
    ok(call(
        &other,
        json!({"op": "computer_use_add", "invitation": lab}),
    ));
    assert_ne!(std::fs::read(&file).unwrap(), saved);
}

/// The gateway is saved on only once it listens; its token is the one
/// agents hold until it is reset, which refuses the old one at once; and a
/// new run listens again as saved.
#[test]
fn the_gateway_listens_before_it_is_saved_on_and_follows_its_token() {
    let root = TempRoot::new("computer-use-gateway");
    let handle = handle(&root);
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let refused = call(
        &handle,
        json!({"op": "computer_use_set_gateway", "enabled": true, "port": port}),
    );
    assert_eq!(code(&refused), "ADDRESS_IN_USE");
    let gateway = status(&handle)["gateway"].clone();
    assert_eq!(
        (&gateway["enabled"], &gateway["running"]),
        (&json!(false), &json!(false))
    );
    drop(taken);

    let on = json!({"op": "computer_use_set_gateway", "enabled": true, "port": 0});
    let gateway = ok(call(&handle, on))["gateway"].clone();
    assert_eq!(
        (&gateway["enabled"], &gateway["running"]),
        (&json!(true), &json!(true))
    );
    let port = u16::try_from(gateway["port"].as_u64().unwrap()).unwrap();
    assert_eq!(gateway["url"], format!("http://127.0.0.1:{port}"));
    assert_eq!(gateway["mcp_url"], format!("http://127.0.0.1:{port}/mcp"));
    let token = gateway["token"].as_str().unwrap().to_string();
    assert_eq!(get(port, "/v1/computers", &token), 200);
    // The token is all that keeps another user of this computer out: its
    // file is this user's alone.
    #[cfg(unix)]
    let private = || {
        use std::os::unix::fs::PermissionsExt as _;
        let file = root.path().join("pb-mapper-ui").join("computer-use-token");
        std::fs::metadata(file).unwrap().permissions().mode() & 0o777 == 0o600
    };
    #[cfg(unix)]
    assert!(private());

    let renewed = ok(call(&handle, json!({"op": "computer_use_reset_token"})))["gateway"]["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(renewed, token);
    assert_eq!(get(port, "/v1/computers", &token), 401);
    assert_eq!(get(port, "/v1/computers", &renewed), 200);
    #[cfg(unix)]
    assert!(private());

    // The next run listens again, with the same token.
    drop(handle);
    let reopened = self::handle(&root);
    let gateway = ok(call(&reopened, json!({"op": "computer_use_restore"})))["gateway"].clone();
    assert_eq!(
        (&gateway["running"], &gateway["token"]),
        (&json!(true), &json!(renewed))
    );
    let port = u16::try_from(gateway["port"].as_u64().unwrap()).unwrap();
    assert_eq!(get(port, "/health", ""), 200);

    let off = json!({"op": "computer_use_set_gateway", "enabled": false});
    let gateway = ok(call(&reopened, off))["gateway"].clone();
    assert_eq!(
        (&gateway["enabled"], &gateway["running"]),
        (&json!(false), &json!(false))
    );
    // Free again: binding it cannot be mistaken for another program's
    // answer, as a connection to a port handed on at once could be.
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
}

/// Rotating the administrator key on the Relay page moves the computers
/// agents work onto the new key at once: no page has to read computer use
/// first.
#[test]
fn a_rotated_administrator_key_reaches_the_computers_agents_work_at_once() {
    // The rotation saves the new key as the process credential.
    let _credential = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
    let root = TempRoot::new("computer-use-rotation");
    let mut handle = test_handle(root.path());
    handle.computer_use = Arc::new(ComputerUse::with_sealer(Some(Box::new(Xor(0x5a)))));
    let relay = handle
        .runtime
        .block_on(pb_mapper_testkit::Relay::start("ffi-computer-use-rotation"));
    handle
        .state
        .blocking_lock()
        .update_config(crate::state::AppConfig {
            server_address: relay.addr().to_string(),
            msg_header_key: TEST_ADMIN_KEY.into(),
            ..Default::default()
        })
        .unwrap();
    // The key the fleet reaches computers with.
    let reaching = |handle: &PbMapperHandle| {
        handle.runtime.block_on(async {
            let relay = handle.computer_use.relay.lock().await;
            relay.as_ref().map(|config| config.msg_header_key.clone())
        })
    };
    status(&handle);
    assert_eq!(reaching(&handle).as_deref(), Some(TEST_ADMIN_KEY));

    let request = CString::new(json!({"op": "rotate_root_key"}).to_string()).unwrap();
    // SAFETY: a live handle and a NUL-terminated request.
    let rotated = ok(take_reply(unsafe {
        crate::pb_mapper_relay_call_json(std::ptr::from_ref(&handle).cast_mut(), request.as_ptr())
    }));
    assert_eq!(rotated["saved"], true, "{rotated}");
    let key = rotated["adminKey"].as_str().unwrap();
    assert_ne!(key, TEST_ADMIN_KEY);
    assert_eq!(reaching(&handle).as_deref(), Some(key));
    let _ = pb_mapper_core::checksum::set_process_msg_header_key(None);
}
