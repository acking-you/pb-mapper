//! The computer-use ops as the app calls them: the computers added for
//! agents and how they are kept.

use super::live::ComputerUse;
use crate::handle::PbMapperHandle;
use crate::test_support::{TempRoot, take_reply, test_handle};
use base64::Engine;
use pb_mapper::desktop::{HostIdentity, trust::Sealer};
use pb_mapper_computer_proto::ComputerInvitation;
use pb_mapper_core::test_support::PROCESS_CREDENTIAL_TEST_LOCK;
use serde_json::{Value, json};
use std::ffi::CString;
use std::sync::Arc;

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
    for broken in ["pbd1.AAAA", "pbc1.AAAA"] {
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
    // Nothing to add without a live viewer session: the page says so.
    assert_eq!(
        code(&call(&reopened, json!({"op": "computer_use_add_session"}))),
        "NOT_FOUND"
    );
}
