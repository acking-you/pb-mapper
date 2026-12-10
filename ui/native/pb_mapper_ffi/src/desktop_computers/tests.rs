use super::*;
use crate::error::ErrorCode;
use crate::test_support::TempRoot;
use pb_mapper::desktop::HostIdentity;

const KEY: [u8; 32] = [7; 32];

fn request(value: Value) -> Request {
    serde_json::from_value(value).unwrap()
}

fn remember(id: &str, service: &str, fingerprint: &str) -> Request {
    request(
        json!({"op": "computers_remember", "id": id, "name": "Office",
        "service": service, "fingerprint": fingerprint, "relay_only": false,
        "quality": "balanced"}),
    )
}

#[test]
fn vault_round_trip_hides_secrets_and_rejects_tampering() {
    let temp = TempRoot::new("desktop-computers");
    let directory = temp.path().join("profile");
    let unlock = || {
        request(
            json!({"op": "computers_unlock", "key": STANDARD.encode(KEY),
            "wrapped": STANDARD.encode(b"wrapped by the keystore")}),
        )
    };
    let platform = Platform::Keystore;
    let mut slot = None;
    let current = Connected {
        invitation: HostIdentity::generate()
            .unwrap()
            .invitation("desktop:office".into())
            .unwrap(),
        relay: "relay-a:7666".into(),
        namespace: 9,
    };
    let fingerprint = current.invitation.short_fingerprint();
    let id = "0123456789abcdef0123456789abcdef";
    let run = |slot: &mut Option<Vault>, current: Option<&Connected>, request: Request| {
        apply(slot, &directory, platform, current.cloned(), request)
    };

    // Locked until Dart hands over the unwrapped key.
    let locked = run(&mut slot, None, request(json!({"op": "computers_list"})));
    assert_eq!(locked.unwrap_err().code(), ErrorCode::VaultUnavailable);
    assert_eq!(
        lookup(&mut slot, &directory, platform, id)
            .unwrap_err()
            .code(),
        ErrorCode::VaultUnavailable
    );
    run(&mut slot, None, unlock()).unwrap();
    let wrapped = run(&mut slot, None, request(json!({"op": "computers_key"}))).unwrap();
    assert_eq!(
        wrapped["wrapped"],
        STANDARD.encode(b"wrapped by the keystore")
    );

    // Only the live session's own computer is remembered.
    for (session, service, print) in [
        (None, "desktop:office", fingerprint.as_str()),
        (Some(&current), "desktop:other", fingerprint.as_str()),
        (Some(&current), "desktop:office", "0000-0000-0000-0000"),
    ] {
        let refused = run(&mut slot, session, remember(id, service, print));
        assert_eq!(refused.unwrap_err().code(), ErrorCode::InvalidArgument);
    }
    assert!(!directory.join(SEALED_FILE).exists());

    let record = run(
        &mut slot,
        Some(&current),
        remember(id, "desktop:office", &fingerprint),
    )
    .unwrap();
    assert!(record.get("invitation").is_none());
    // Remembered under the relay and credential the session went
    // through, which Dart cannot name.
    assert_eq!(
        (&record["relay"], &record["namespace"]),
        (&json!("relay-a:7666"), &json!(9))
    );
    let scoped = json!({"op": "computers_remember", "id": id, "name": "Office",
        "service": "desktop:office", "fingerprint": fingerprint, "relay_only": false,
        "quality": "balanced", "relay": "relay-b:7666"});
    assert!(serde_json::from_value::<Request>(scoped).is_err());
    // Nothing chosen yet: no resolution, and Auto.
    assert_eq!(
        (record.get("resolution"), &record["max_fps"]),
        (None, &json!(0))
    );
    let renamed = request(json!({"op": "computers_update", "id": id, "name": "Desk",
        "last_connected_ms": 5, "resolution": "1440p", "max_fps": 120,
        "display_mode": "fit_local"}));
    run(&mut slot, None, renamed).unwrap();
    let unbounded = request(json!({"op": "computers_update", "id": id, "max_fps": 240}));
    let refused = run(&mut slot, None, unbounded);
    assert_eq!(refused.unwrap_err().code(), ErrorCode::InvalidArgument);
    let listed = run(&mut slot, None, request(json!({"op": "computers_list"}))).unwrap();
    assert_eq!(listed[0]["name"], "Desk");
    assert_eq!(
        (
            &listed[0]["resolution"],
            &listed[0]["max_fps"],
            &listed[0]["display_mode"]
        ),
        (&json!("1440p"), &json!(120), &json!("fit_local"))
    );
    assert!(listed[0].get("invitation").is_none());
    // Back to the default is a null; a field left out stays.
    let reset = request(json!({"op": "computers_update", "id": id, "resolution": null}));
    let record = run(&mut slot, None, reset).unwrap();
    assert_eq!(
        (record.get("resolution"), &record["display_mode"]),
        (None, &json!("fit_local"))
    );

    // Version 1 wrote 1080p, its default, whether chosen or not: that,
    // or nothing, follows today's default; another size was chosen.
    // The vault is written back as version 2.
    let earlier = |resolution: Value| {
        let mut entry = json!({"id": id, "name": "Office", "service": "desktop:office",
            "fingerprint": fingerprint, "relay": "relay:7666", "namespace": 3,
            "relay_only": false, "quality": "balanced", "invitation": current.invitation.encode()});
        if !resolution.is_null() {
            entry["resolution"] = resolution;
        }
        entry
    };
    let v1 = json!({"version": 1, "computers":
        [earlier(json!("1080p")), earlier(Value::Null), earlier(json!("1440p"))]});
    let decoded = decode(&serde_json::to_vec(&v1).unwrap()).unwrap();
    let resolutions: Vec<_> = decoded.iter().map(|c| c.record.resolution).collect();
    assert_eq!(resolutions, [None, None, Some(Resolution::P1440)]);
    let rewritten: Value = serde_json::from_slice(&encode(&decoded).unwrap()).unwrap();
    assert_eq!(rewritten["version"], 2);
    assert!(rewritten["computers"][0].get("resolution").is_none());

    // The file holds neither the record nor the invitation in the clear.
    let sealed = std::fs::read(directory.join(SEALED_FILE)).unwrap();
    for secret in [
        b"desktop:office".as_slice(),
        current.invitation.encode().as_bytes(),
    ] {
        assert!(!sealed.windows(secret.len()).any(|bytes| bytes == secret));
    }

    // A new process unlocks with the same key and finds the invitation.
    let mut reopened = None;
    run(&mut reopened, None, unlock()).unwrap();
    let found = lookup(&mut reopened, &directory, platform, id)
        .unwrap()
        .unwrap();
    assert_eq!(found.encode(), current.invitation.encode());
    assert!(
        lookup(&mut reopened, &directory, platform, &"f".repeat(32))
            .unwrap()
            .is_none()
    );

    // One flipped byte and nothing decrypts.
    let mut tampered = sealed;
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    std::fs::write(directory.join(SEALED_FILE), tampered).unwrap();
    let mut reopened = None;
    run(&mut reopened, None, unlock()).unwrap();
    let failed = run(
        &mut reopened,
        None,
        request(json!({"op": "computers_list"})),
    );
    assert_eq!(failed.unwrap_err().code(), ErrorCode::Protocol);
    assert_eq!(
        lookup(&mut reopened, &directory, platform, id)
            .unwrap_err()
            .code(),
        ErrorCode::VaultUnavailable
    );

    // A reset starts it empty instead of locking it for good.
    run(
        &mut reopened,
        None,
        request(json!({"op": "computers_reset"})),
    )
    .unwrap();
    let listed = run(
        &mut reopened,
        None,
        request(json!({"op": "computers_list"})),
    )
    .unwrap();
    assert_eq!(listed, json!([]));
}

/// A key of the user's own beside the vault, as Linux keeps one.
fn key_file(directory: &Path) -> Option<BoxedSealer> {
    Some(Box::new(pb_mapper::desktop::trust::KeyFile {
        path: directory.join("vault.key"),
        purpose: PURPOSE,
    }))
}

/// A computer remembers under its system's sealer with nothing to
/// unlock: what is remembered is there for the next process, sealed, and
/// a vault whose key is gone, as after a restored profile, is one no op
/// reads; only a reset leaves.
#[test]
fn a_computers_own_sealer_remembers_across_processes() {
    let temp = TempRoot::new("desktop-computers-sealer");
    let directory = temp.path().join("profile");
    let platform = Platform::Sealer(key_file);
    let current = Connected {
        invitation: HostIdentity::generate()
            .unwrap()
            .invitation("desktop:office".into())
            .unwrap(),
        relay: "relay-a:7666".into(),
        namespace: 9,
    };
    let fingerprint = current.invitation.short_fingerprint();
    let id = "0123456789abcdef0123456789abcdef";
    let list = |slot: &mut Option<Vault>| {
        let listing = request(json!({"op": "computers_list"}));
        apply(slot, &directory, platform, None, listing)
    };

    let mut slot = None;
    assert_eq!(support(platform)["available"], true);
    let remembering = remember(id, "desktop:office", &fingerprint);
    apply(
        &mut slot,
        &directory,
        platform,
        Some(current.clone()),
        remembering,
    )
    .unwrap();
    let sealed = std::fs::read(directory.join(SEALER_FILE)).unwrap();
    let secret = current.invitation.encode();
    assert!(
        !sealed
            .windows(secret.len())
            .any(|bytes| bytes == secret.as_bytes())
    );

    // The next process finds it, with nothing to unlock.
    let mut next = None;
    assert_eq!(list(&mut next).unwrap()[0]["name"], "Office");
    let found = lookup(&mut next, &directory, platform, id).unwrap();
    assert_eq!(found.unwrap().encode(), secret);

    std::fs::remove_file(directory.join("vault.key")).unwrap();
    let mut lost = None;
    assert_eq!(list(&mut lost).unwrap_err().code(), ErrorCode::Protocol);
    let reset = request(json!({"op": "computers_reset"}));
    apply(&mut lost, &directory, platform, None, reset).unwrap();
    assert_eq!(list(&mut lost).unwrap(), json!([]));
}
