use super::background::*;
use super::host::*;
use super::viewer::*;
use super::*;
use crate::error::ErrorCode;
use crate::test_support::{TempRoot, take_reply, test_handle};
use base64::Engine as _;
use pb_mapper::desktop::{
    ConnectStage, DesktopView, QualityPreset, Resolution, VideoCodec, VideoLimits, Viewer,
    ViewerConfig,
};
use pb_mapper_core::test_support::PROCESS_CREDENTIAL_TEST_LOCK;
use std::{
    ffi::CString,
    future::Future,
    sync::atomic::Ordering,
    task::{Context, Waker},
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

/// A handle rooted in `root`. A new state writes the process credential,
/// which a live relay's framing reads, so it is made under the lock such
/// tests hold.
fn new_handle(root: &TempRoot) -> PbMapperHandle {
    let _credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
    test_handle(root.path())
}

/// The lifecycle export, as a Dart worker calls it.
fn call_json(handle: &PbMapperHandle, request: Value) -> Value {
    let request = CString::new(request.to_string()).unwrap();
    take_reply(unsafe {
        pb_mapper_desktop_call_json(std::ptr::from_ref(handle).cast_mut(), request.as_ptr())
    })
}

/// The power request outlives an idle host and follows the owner's saved
/// preference on startup. No relay or viewer is needed to acquire it.
#[cfg(target_os = "macos")]
#[test]
fn idle_power_follows_the_app_lifetime() {
    let root = TempRoot::new("idle-power");
    let handle = new_handle(&root);
    let set = |handle: &PbMapperHandle, enabled| {
        let reply = call_json(handle, json!({"op": "set_keep_awake", "enabled": enabled}));
        assert_eq!(reply["success"], true, "{reply}");
        assert_eq!(handle.state.blocking_lock().awake.is_some(), enabled);
    };
    assert!(handle.state.blocking_lock().awake.is_none());
    set(&handle, true);
    drop(handle);
    let reopened = new_handle(&root);
    reopened
        .runtime
        .block_on(reopened.desktop.restore_keep_awake(&reopened.state));
    assert!(reopened.state.blocking_lock().awake.is_some());
    set(&reopened, false);
    drop(reopened);
    let off = new_handle(&root);
    off.runtime
        .block_on(off.desktop.restore_keep_awake(&off.state));
    assert!(off.state.blocking_lock().awake.is_none());
}

/// The hot export, as the UI isolate calls it.
fn hot(handle: &PbMapperHandle, request: Value) -> Value {
    let request = CString::new(request.to_string()).unwrap();
    take_reply(unsafe {
        pb_mapper_desktop_viewer_call_json(std::ptr::from_ref(handle).cast_mut(), request.as_ptr())
    })
}

fn view(handle: &PbMapperHandle) -> (i32, PbDesktopViewV1) {
    let mut view = PbDesktopViewV1 {
        generation: 9,
        ..Default::default()
    };
    let code =
        unsafe { pb_mapper_desktop_view_v1(std::ptr::from_ref(handle).cast_mut(), &mut view) };
    (code, view)
}

fn invitation() -> Invitation {
    desktop::HostIdentity::generate()
        .unwrap()
        .invitation("desktop:test".into())
        .unwrap()
}

fn connected() -> Connected {
    Connected {
        invitation: invitation(),
        relay: "relay:7666".into(),
        namespace: 0,
    }
}

/// One host record: a `u32` big-endian length, then JSON.
async fn send(host: &mut DuplexStream, message: Value) {
    let bytes = serde_json::to_vec(&message).unwrap();
    host.write_u32(bytes.len() as u32).await.unwrap();
    host.write_all(&bytes).await.unwrap();
}

/// A viewer whose scripted host accepted at once and streams the first
/// generation. The host side stays open and silent, so `stop()` waits out
/// the viewer's close grace, seconds long: a held stop.
async fn scripted_viewer() -> (Viewer, DuplexStream) {
    scripted_viewer_listing(json!([])).await
}

/// [`scripted_viewer`], whose host listed `capabilities`.
async fn scripted_viewer_listing(capabilities: Value) -> (Viewer, DuplexStream) {
    let (stream, mut host) = tokio::io::duplex(1 << 20);
    let connecting = tokio::spawn(Viewer::over_stream_for_test(
        stream,
        "t".repeat(43),
        ViewerConfig {
            codecs: vec![VideoCodec::H264],
            limits: VideoLimits::for_viewer(60.0),
            fps_override: false,
            quality: QualityPreset::Balanced,
            progress: None,
        },
    ));
    let authenticate = host.read_u32().await.unwrap();
    host.read_exact(&mut vec![0; authenticate as usize])
        .await
        .unwrap();
    send(
        &mut host,
        json!({"t": "accepted", "codec": "h264", "nominal_fps": 60, "quality": "balanced",
            "limits": {"max_width": 1920, "max_height": 1080, "max_fps": 60},
            "capabilities": capabilities}),
    )
    .await;
    send(
        &mut host,
        json!({"t": "state", "state": "streaming", "message": "", "control_allowed": true,
            "controlling": false, "generation": 1, "desktop": "ordinary",
            "display": {"id": 1, "name": "scripted", "x": 0, "y": 0, "width": 1920, "height": 1080},
            "video": {"width": 1920, "height": 1080}}),
    )
    .await;
    (connecting.await.unwrap().unwrap(), host)
}

/// How soon a call that waits for nothing returns: longer than a loaded
/// machine may take to run it, and well short of what waiting would cost, a
/// blocked pull's 1 s or the disconnect's 3 s drain.
const PROMPT: Duration = Duration::from_millis(500);

fn eventually(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !condition() {
        assert!(Instant::now() < deadline, "condition not reached");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn hot_ops_never_wait_for_a_slow_disconnect() {
    let root = TempRoot::new("desktop-hot-ops");
    let handle = new_handle(&root);
    let handle = &handle;
    let _host = handle.runtime.block_on(async {
        let (viewer, host) = scripted_viewer().await;
        let (open, opened) = tokio::sync::oneshot::channel::<()>();
        let connecting = handle.desktop.connect_viewer(|_| async {
            opened.await.unwrap();
            Ok((viewer, connected()))
        });
        // Hidden while connecting: the session starts paused.
        let hiding = async {
            let status = hot(handle, json!({"op": "viewer_status"}));
            assert_eq!(
                status["data"],
                json!({"state": "connecting", "stage": null})
            );
            assert_eq!(hot(handle, json!({"op": "pause"}))["success"], true);
            open.send(()).unwrap();
        };
        let (connected, ()) = tokio::join!(connecting, hiding);
        connected.unwrap();
        host
    });
    assert_eq!(view(handle).1.state, DesktopView::STATE_PAUSED);
    assert_eq!(hot(handle, json!({"op": "resume"}))["success"], true);

    // Live: every op reaches the viewer.
    eventually(|| view(handle).1.state == DesktopView::STATE_STREAMING);
    let (code, live) = view(handle);
    assert_eq!(code, 1);
    assert_eq!(
        (live.generation, live.display_width, live.video_height),
        (1, 1920, 1080)
    );
    assert_eq!(
        hot(handle, json!({"op": "viewer_status"}))["data"]["state"],
        "streaming"
    );
    let input =
        json!({"op": "input", "generation": 1, "inputs": [{"kind": "move", "x": 1, "y": 1}]});
    assert_eq!(hot(handle, input.clone())["code"], "NOT_FRESH");
    // This host offers no display modes, and says nothing of its OS.
    let fit =
        json!({"op": "display_mode", "target": {"fit_local": {"width": 1280, "height": 720}}});
    assert_eq!(hot(handle, fit.clone())["code"], "DISPLAY_MODE_NOT_OFFERED");
    // Nor another display to share.
    let switch = json!({"op": "select_display", "id": 2});
    assert_eq!(
        hot(handle, switch.clone())["code"],
        "DISPLAY_SWITCH_NOT_OFFERED"
    );
    // Nor physical keys: a batch holding one is refused before it waits for
    // a picture.
    let physical = json!({"op": "input", "generation": 1,
        "inputs": [{"kind": "physical_key", "usage": 4, "down": true}]});
    assert_eq!(hot(handle, physical)["code"], "INVALID_ARGUMENT");
    let local = json!({"op": "viewer_status", "local": {"width": 1280, "height": 720}});
    let status = &hot(handle, local)["data"];
    assert!(status.get("modes").is_none() && status["host_os"].is_null());
    assert!(status.get("displays").is_none());
    for request in [
        json!({"op": "control", "enabled": true}),
        json!({"op": "keyframe"}),
        json!({"op": "quality", "preset": "smooth"}),
        json!({"op": "display_refresh", "hz": 59.94}),
        json!({"op": "pause"}),
        json!({"op": "resume"}),
        json!({"op": "release"}),
        json!({"op": "control", "enabled": false}),
    ] {
        assert_eq!(hot(handle, request.clone())["success"], true, "{request}");
    }
    assert_eq!(
        hot(
            handle,
            json!({"op": "presented", "generation": 1, "frame_id": 1})
        )["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        unsafe { pb_mapper_desktop_view_v1(std::ptr::null_mut(), &mut Default::default()) },
        -1
    );
    assert_eq!(
        unsafe {
            pb_mapper_desktop_view_v1(std::ptr::from_ref(handle).cast_mut(), std::ptr::null_mut())
        },
        -1
    );

    let source = handle.desktop.viewer.read().as_ref().unwrap().source;
    let consumer = desktop_video::attach(source);
    assert!(consumer > 0);
    std::thread::scope(|scope| {
        let pulling = scope.spawn(move || {
            let mut meta = desktop_video::PbDesktopVideoMetaV1::default();
            let mut buffer = [0u8; 16];
            let code = unsafe {
                desktop_video::pb_mapper_desktop_video_next_v1(
                    consumer as u64,
                    1000,
                    buffer.as_mut_ptr(),
                    16,
                    &mut meta,
                )
            };
            (code, Instant::now())
        });
        std::thread::sleep(Duration::from_millis(50));
        let disconnected_at = Instant::now();
        let disconnecting = scope.spawn(|| call_json(handle, json!({"op": "disconnect"})));
        // The source closes before the viewer's stop starts.
        let (code, returned) = pulling.join().unwrap();
        assert_eq!(code, desktop_video::CLOSED);
        assert!(returned.saturating_duration_since(disconnected_at) < PROMPT);

        // Inside the runtime, where entering it again would panic.
        handle.runtime.block_on(async {
            for (request, expected) in [
                (
                    json!({"op": "viewer_status"}),
                    json!({"success": true, "data": null}),
                ),
                (
                    json!({"op": "control", "enabled": false}),
                    json!({"success": true, "data": {}}),
                ),
                (
                    json!({"op": "release"}),
                    json!({"success": true, "data": {}}),
                ),
                (
                    json!({"op": "keyframe"}),
                    json!({"success": true, "data": {"requested": false}}),
                ),
                (
                    json!({"op": "quality", "preset": "quality"}),
                    json!({"success": true, "data": {}}),
                ),
                (
                    json!({"op": "display_refresh", "hz": 120}),
                    json!({"success": true, "data": {}}),
                ),
                (json!({"op": "pause"}), json!({"success": true, "data": {}})),
                (
                    json!({"op": "resume"}),
                    json!({"success": true, "data": {}}),
                ),
            ] {
                let started = Instant::now();
                assert_eq!(hot(handle, request.clone()), expected, "{request}");
                assert!(started.elapsed() < PROMPT, "{request}");
            }
            for request in [
                json!({"op": "control", "enabled": true}),
                input,
                fit,
                switch,
            ] {
                let started = Instant::now();
                assert_eq!(hot(handle, request.clone())["code"], "IO", "{request}");
                assert!(started.elapsed() < PROMPT, "{request}");
            }
            let started = Instant::now();
            assert_eq!(view(handle), (0, PbDesktopViewV1::default()));
            assert!(started.elapsed() < PROMPT);
        });
        assert!(
            !disconnecting.is_finished(),
            "the viewer's stop was meant to be still running"
        );
        assert_eq!(disconnecting.join().unwrap()["success"], true);
    });
}

/// `display_refresh` hands the viewer its window's display rate exactly: a
/// 50 Hz display caps a 60 fps session at 50, and 59.94 Hz then sends the
/// session's 60, which clears the cap, where a whole hertz read as 59 would
/// hold the host below its display; a 30 Hz display caps it at 30. A rate
/// that is no positive number is refused.
#[test]
fn display_refresh_caps_the_host_at_the_window_display() {
    let root = TempRoot::new("desktop-display-refresh");
    let handle = new_handle(&root);
    let handle = &handle;
    let mut host = handle.runtime.block_on(async {
        let (viewer, host) = scripted_viewer().await;
        handle
            .desktop
            .connect_viewer(|_| async { Ok((viewer, connected())) })
            .await
            .unwrap();
        host
    });
    for hz in [json!(0), json!(-60.0), json!("60"), Value::Null] {
        let refused = hot(handle, json!({"op": "display_refresh", "hz": hz}));
        assert_eq!(refused["code"], "INVALID_ARGUMENT", "{hz}");
    }
    // Each rate is told once the host has the one before.
    let mut caps = Vec::new();
    for hz in [50.0, 59.94, 30.0] {
        let told = hot(handle, json!({"op": "display_refresh", "hz": hz}));
        assert_eq!(told, json!({"success": true, "data": {}}));
        caps.push(handle.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let length = host.read_u32().await.unwrap();
                    let mut record = vec![0; length as usize];
                    host.read_exact(&mut record).await.unwrap();
                    let message: Value = serde_json::from_slice(&record).unwrap();
                    if message["op"] == "fps_cap" {
                        return message["fps"].clone();
                    }
                }
            })
            .await
            .unwrap()
        }));
    }
    assert_eq!(caps, [50, 60, 30]);
    drop(host);
    call_json(handle, json!({"op": "disconnect"}));
}

/// The view names the pointer's shape by a number, which the hot op
/// resolves to the definition the host sent; a number the viewer no longer
/// holds resolves to nothing.
#[test]
fn the_view_names_a_shape_the_hot_op_resolves() {
    let root = TempRoot::new("desktop-cursor-shape");
    let handle = new_handle(&root);
    let handle = &handle;
    let host = handle.runtime.block_on(async {
        let (viewer, mut host) =
            scripted_viewer_listing(json!(["cursor_shape", "peer_cursors"])).await;
        handle
            .desktop
            .connect_viewer(|_| async { Ok((viewer, connected())) })
            .await
            .unwrap();
        send(
            &mut host,
            json!({"t": "cursor_shape", "id": 3, "kind": "ibeam",
                "hot_x": 1, "hot_y": 0, "width": 2, "height": 1}),
        )
        .await;
        host.write_u32(8).await.unwrap();
        host.write_all(&[1, 2, 3, 4, 5, 6, 7, 8]).await.unwrap();
        send(
            &mut host,
            json!({"t": "cursor", "generation": 1, "x": 4, "y": 5, "visible": true, "shape": 3}),
        )
        .await;
        send(
            &mut host,
            json!({"t": "peer_cursor", "generation": 1, "peer": 1, "color": 2,
                "x": 120, "y": 340, "visible": true}),
        )
        .await;
        host
    });
    let peers = || {
        let mut view = PbDesktopViewV2::default();
        assert_eq!(
            unsafe { pb_mapper_desktop_view_v2(std::ptr::from_ref(handle).cast_mut(), &mut view) },
            1
        );
        view
    };
    eventually(|| {
        let snapshot = peers();
        snapshot.base.cursor_shape != 0 && snapshot.peer_count == 1
    });
    let snapshot = peers();
    assert_eq!(
        (
            snapshot.peer_x[0],
            snapshot.peer_y[0],
            snapshot.peer_color[0]
        ),
        (120, 340, 2)
    );
    let shape = snapshot.base.cursor_shape;
    let resolved = hot(handle, json!({"op": "cursor_shape", "shape": shape}));
    assert_eq!(
        resolved["data"],
        json!({"kind": "ibeam", "width": 2, "height": 1, "hot_x": 1, "hot_y": 0,
            "rgba": base64::engine::general_purpose::STANDARD.encode([1, 2, 3, 4, 5, 6, 7, 8])})
    );
    let gone = hot(handle, json!({"op": "cursor_shape", "shape": shape + 1}));
    assert_eq!(gone, json!({"success": true, "data": null}));
    drop(host);
    call_json(handle, json!({"op": "disconnect"}));
}

/// A lifecycle request names its op beside its fields, and nothing else.
#[test]
fn lifecycle_requests_refuse_unknown_fields() {
    let connect = json!({"op": "connect", "invitation": "pbd1", "refresh_hz": 60,
        "decoders": {"h264": [1920, 1080], "h265": null}});
    assert!(matches!(
        serde_json::from_value(connect.clone()),
        Ok(Request::Connect(ConnectRequest { max_fps: 0, .. }))
    ));
    let mut unknown = connect;
    unknown["relay"] = json!("relay:7666");
    assert!(serde_json::from_value::<Request>(unknown).is_err());
}

#[test]
fn inspect_invitation_classifies_without_network() {
    // Nothing listens on the default relay, so any network use would fail.
    let root = TempRoot::new("desktop-inspect");
    let handle = new_handle(&root);
    let inspect = |text: &str| {
        call_json(
            &handle,
            json!({"op": "inspect_invitation", "invitation": text}),
        )
    };
    let invitation = desktop::HostIdentity::generate()
        .unwrap()
        .invitation("desktop:study-pc".into())
        .unwrap();
    assert_eq!(
        inspect(&invitation.encode())["data"],
        json!({"service": "desktop:study-pc", "name": "study-pc",
            "fingerprint": invitation.short_fingerprint(), "format": "pbd1"})
    );
    let base64url = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let v1 = json!({"version": 1, "service": "desktop:study-pc",
        "certificate": base64url.encode(b"certificate"), "token": base64url.encode([7u8; 32])});
    let v1 = inspect(&v1.to_string());
    assert_eq!(
        (&v1["data"]["name"], &v1["data"]["format"]),
        (&json!("study-pc"), &json!("json_v1"))
    );
    let setup = base64::engine::general_purpose::STANDARD
        .encode(json!({"serverAddress": "relay:7666", "msgHeaderKey": "key"}).to_string());
    assert_eq!(inspect(&setup)["code"], "SETUP_STRING");
    assert_eq!(inspect("not an invitation")["code"], "INVALID_INVITATION");
}

#[test]
fn background_consent_and_ui_ownership_boundaries() {
    let root = TempRoot::new("desktop-background-boundaries");
    let handle = new_handle(&root);
    handle.runtime.block_on(async {
        let config = handle.state.lock().await;
        let lifecycle = handle.desktop.host.lock().await;
        // Neither an old client nor partial consent may reach the service
        // or even wait for application configuration.
        for (privileged, remember) in [(false, true), (true, false)] {
            let request = Request::HostStart(HostStart {
                service: "desktop:background-test".into(),
                display_id: 1,
                allow_control: false,
                relay_only: false,
                privileged,
                remember,
                auto_start: true,
                background: true,
            });
            let failure = tokio::time::timeout(Duration::from_secs(1), call(&handle, request))
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(failure.code(), ErrorCode::InvalidArgument);
        }

        let snapshot = Background {
            configured: true,
            enabled: true,
            ..unavailable_background("waiting for an interactive session")
        };
        handle.desktop.cache_background(snapshot.clone());
        // A blocked service mutation cannot hold up host status, which
        // reads the held lock as busy and still shows the pending
        // background grant.
        let status =
            tokio::time::timeout(Duration::from_secs(1), call(&handle, Request::HostStatus))
                .await
                .unwrap()
                .unwrap();
        assert!(status["host"].is_null());
        assert_eq!(status["busy"], true);
        assert_eq!(status["background"]["enabled"], true);
        drop(lifecycle);

        // UI exit must not load legacy trust, issue background IPC, or
        // clear the service-owned grant, even while settings are locked.
        tokio::time::timeout(
            Duration::from_secs(1),
            call(&handle, Request::HostStop { on_exit: true }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(cached(&handle.desktop), Some(json(&snapshot)));
        drop(config);
    });
}

/// A snapshot as the app reads it.
fn json(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

/// The cached background snapshot, as the app reads it.
fn cached(state: &DesktopState) -> Option<Value> {
    state.background.lock().snapshot.as_ref().map(json)
}

#[tokio::test]
async fn late_background_discovery_cannot_hide_a_new_grant() {
    let state = DesktopState::default();
    let (reply, pending) = tokio::sync::oneshot::channel();
    let mut discovery = std::pin::pin!(discover_background(&state, async {
        pending.await.map_err(err)
    }));
    assert!(
        discovery
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let configured = Background {
        configured: true,
        enabled: true,
        ..unavailable_background("")
    };
    state.cache_background(configured.clone());
    assert!(reply.send(unavailable_background("")).is_ok());
    assert_eq!(json(discovery.await), json(&configured));
    assert_eq!(cached(&state), Some(json(&configured)));
}

/// What the background card reads, key for key: to it a key that is absent
/// and one that is null differ.
#[test]
fn background_snapshots_keep_their_keys() {
    let unavailable = json!({"configured": false, "enabled": false, "host": null,
        "invitation": null, "settings": null, "server": null, "namespace": null,
        "supported": cfg!(windows), "message": "off"});
    assert_eq!(json(unavailable_background("off")), unavailable);
    let mut failed = unavailable.clone();
    failed["message"] = json!("lost");
    failed["service_disabled"] = json!(false);
    assert_eq!(json(failed_background(None, err("lost"))), failed);

    // As the service answers: no `supported`, and nothing it did not say.
    let configured = json!({"configured": true, "enabled": true, "host": null,
        "invitation": "pbd1.invitation", "settings": null, "server": "relay:7666",
        "namespace": 1, "message": "sharing"});
    let service = Background {
        configured: true,
        enabled: true,
        invitation: Some("pbd1.invitation".into()),
        server: Some("relay:7666".into()),
        namespace: Some(1),
        message: "sharing".into(),
        ..Background::default()
    };
    let state = DesktopState::default();
    assert_eq!(json(state.cache_background(service.clone())), configured);
    let mut lost = configured.clone();
    lost["message"] = json!("lost");
    lost["service_disabled"] = json!(false);
    assert_eq!(json(failed_background(Some(&service), err("lost"))), lost);
    let mut matched = configured.clone();
    matched["matches_relay"] = json!(true);
    let current = RelayScope {
        server: "relay:7666".into(),
        namespace: Some(1),
    };
    assert_eq!(with_relay_match(&service, Some(&current)), matched);
    matched["matches_relay"] = Value::Null;
    assert_eq!(with_relay_match(&service, None), matched);

    // Windows forbids the service to start: the saved grant stays, off.
    let disabled = Background {
        service_disabled: Some(true),
        ..unavailable_background("disabled")
    };
    let mut kept = configured;
    kept["enabled"] = json!(false);
    kept["message"] = json!("disabled");
    kept["service_disabled"] = json!(true);
    assert_eq!(json(state.cache_background(disabled.clone())), kept);
    // With nothing saved, the observation is all there is.
    let mut alone = unavailable;
    alone["message"] = json!("disabled");
    alone["service_disabled"] = json!(true);
    assert_eq!(
        json(DesktopState::default().cache_background(disabled)),
        alone
    );
}

/// The service's own answer reaches the app as the service wrote it.
#[cfg(windows)]
#[test]
fn a_service_snapshot_keeps_its_keys() {
    use desktop::privileged::background::{Settings, Snapshot};
    let snapshot = Snapshot {
        configured: true,
        enabled: false,
        host: None,
        invitation: Some("pbd1.invitation".into()),
        settings: Some(Settings {
            service: "desktop:study".into(),
            display_id: 2,
            display_device: Some(r"\\.\DISPLAY2".into()),
            allow_control: true,
            allow_direct: false,
            keep_awake: false,
            auto_start: true,
        }),
        server: Some("relay:7666".into()),
        namespace: Some(3),
        message: "stopped".into(),
    };
    assert_eq!(json(Background::from(snapshot.clone())), json(snapshot));
}

#[test]
fn a_host_matches_the_settings_only_on_their_relay_and_namespace() {
    let current = RelayScope {
        server: "relay:7666".into(),
        namespace: Some(1),
    };
    assert!(current.holds("relay:7666", Some(1)));
    assert!(!current.holds("old-relay:7666", Some(1)));
    assert!(!current.holds("relay:7666", Some(2)));
    // The background service's host says so; until the settings are
    // read, it says nothing.
    let elsewhere = Background {
        configured: true,
        server: Some("old-relay:7666".into()),
        namespace: Some(1),
        ..unavailable_background("")
    };
    assert_eq!(
        with_relay_match(&elsewhere, Some(&current))["matches_relay"],
        false
    );
    assert_eq!(
        with_relay_match(&elsewhere, None)["matches_relay"],
        Value::Null
    );
}

/// Resuming publishes the saved host where the settings name now: the
/// bug was a resume that kept publishing on the relay the owner had left.
/// Moving it there changes its invitation, so only a confirmed resume
/// may, whatever the card showed.
#[cfg(windows)]
#[test]
fn resume_configures_the_saved_host_from_the_current_settings() {
    use desktop::privileged::background::{Options, Settings};
    use pb_mapper_client::sdk::RelayTransport;
    let config = crate::state::AppConfig {
        keep_awake: Some(true),
        server_address: "new-relay:7666".into(),
        relay_transport: RelayTransport::Quic,
        lan_first: false,
        ..Default::default()
    };
    let nothing = unavailable_background("");
    assert!(resume_options(&nothing, config.clone(), 1, "key".into(), true).is_err());
    let saved = Background {
        configured: true,
        server: Some("old-relay:7666".into()),
        namespace: Some(1),
        settings: Some(Settings {
            service: "desktop:study".into(),
            display_id: 2,
            display_device: None,
            allow_control: true,
            allow_direct: false,
            keep_awake: false,
            auto_start: false,
        }),
        ..unavailable_background("")
    };
    let unconfirmed = resume_options(&saved, config.clone(), 1, "new-key".into(), false);
    assert_eq!(unconfirmed.unwrap_err().code(), ErrorCode::RelayChanged);
    // The same relay in another namespace is elsewhere too; in the same
    // one it resumes unasked.
    let here = Background {
        server: Some("new-relay:7666".into()),
        ..saved.clone()
    };
    let other = resume_options(&here, config.clone(), 2, "new-key".into(), false);
    assert_eq!(other.unwrap_err().code(), ErrorCode::RelayChanged);
    assert!(resume_options(&here, config.clone(), 1, "new-key".into(), false).is_ok());
    assert_eq!(
        resume_options(&saved, config, 1, "new-key".into(), true).unwrap(),
        Options {
            server: "new-relay:7666".into(),
            credential: "new-key".into(),
            relay_transport: RelayTransport::Quic,
            settings: Settings {
                service: "desktop:study".into(),
                display_id: 2,
                display_device: None,
                allow_control: true,
                allow_direct: false,
                keep_awake: true,
                auto_start: true,
            },
            lan_first: false,
        }
    );
}

#[cfg(windows)]
#[test]
fn revocation_waits_for_handoff_and_uses_the_actual_owner() {
    let root = TempRoot::new("desktop-revoke-handoff");
    let handle = new_handle(&root);
    handle.runtime.block_on(async {
        let directory = handle.state.lock().await.desktop_config_dir();
        let scope = trust::Scope {
            directory: directory.clone(),
            relay: "test-relay:7666".into(),
            namespace: 1,
        };
        let pending =
            trust::Saved::for_background(&scope, "desktop:handoff".into(), 1, true, None, None)
                .unwrap();
        trust::save(&directory, &pending).unwrap();
        let lifecycle = handle.desktop.host.lock().await;
        let actual_owner = parking_lot::Mutex::new(false);
        let mut revoke = std::pin::pin!(revoke_trust_with_background(&handle, async {
            assert!(*actual_owner.lock(), "the pending handoff completed first");
            assert!(trust::load(&directory).unwrap().is_none());
            *actual_owner.lock() = false;
            Ok(unavailable_background(""))
        }));
        assert!(
            revoke
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        // Configure completes while the UI still has no background snapshot.
        *actual_owner.lock() = true;
        assert!(handle.desktop.background.lock().snapshot.is_none());
        drop(lifecycle);
        revoke.await.unwrap();
        assert!(!*actual_owner.lock());

        // Failed service revocation stays visible, retaining the observed
        // grant; the removed local pending record cannot resurrect it.
        let configured = Background {
            configured: true,
            enabled: true,
            ..Background::default()
        };
        handle.desktop.cache_background(configured.clone());
        assert!(
            revoke_trust_with_background(&handle, async {
                Err(err("service management unavailable"))
            })
            .await
            .is_err()
        );
        assert_eq!(cached(&handle.desktop), Some(json(&configured)));
        assert!(trust::load(&directory).unwrap().is_none());
        std::fs::remove_dir(&directory).unwrap();
    });
}

#[cfg(windows)]
#[tokio::test]
async fn disabled_service_allows_local_host_but_unknown_background_stays_blocked() {
    let state = DesktopState::default();
    state.cache_background(Background {
        configured: true,
        enabled: true,
        settings: Some(desktop::privileged::background::Settings {
            service: "desktop:study".into(),
            display_id: 1,
            display_device: None,
            allow_control: false,
            allow_direct: true,
            keep_awake: false,
            auto_start: true,
        }),
        ..unavailable_background("")
    });

    // A portable UI may share normally when SCM explicitly forbids service
    // restart. No management IPC is required and the saved grant survives.
    let disabled = tokio::time::timeout(
        Duration::from_secs(1),
        query_background_for_helper(
            desktop::privileged::Status {
                installed: true,
                startup_disabled: true,
                ..Default::default()
            },
            std::future::pending(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let disabled = state.cache_background(disabled);
    assert!(disabled.configured);
    assert!(!disabled.enabled);
    assert!(
        disabled
            .settings
            .as_ref()
            .is_some_and(|settings| settings.auto_start)
    );
    assert_eq!(disabled.service_disabled, Some(true));

    // This app's service stopped with automatic recovery pending, and
    // another user's (whose it is is said first, even while it is stopped),
    // both leave a potentially active grant unknown.
    for (authorized_application, owned_by_user, code) in [
        (true, true, ErrorCode::HelperStopped),
        (false, false, ErrorCode::HelperOtherOwner),
    ] {
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            query_background_for_helper(
                desktop::privileged::Status {
                    installed: true,
                    authorized_application,
                    owned_by_user,
                    ..Default::default()
                },
                std::future::pending(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.as_ref().map_err(CtlError::code).err(), Some(code));
        let observed = discover_background(&state, async { result }).await;
        assert!(observed.configured);
        assert_eq!(observed.service_disabled, Some(false));
    }

    state.cache_background(Background {
        enabled: true,
        service_disabled: Some(false),
        ..disabled
    });
    // An installed/running service is not usable if its image cannot be
    // verified. Fail before management IPC and preserve the unknown grant.
    let unverified = query_background_for_helper(
        desktop::privileged::Status {
            installed: true,
            running: true,
            authorized_application: true,
            ..Default::default()
        },
        async { panic!("unverified service must not receive management requests") },
    )
    .await;
    assert_eq!(
        unverified.as_ref().map_err(CtlError::code).err(),
        Some(ErrorCode::HelperUnverified)
    );
    let observed = discover_background(&state, async { unverified }).await;
    assert!(observed.configured);
    assert!(observed.enabled);
    let disconnected = query_background_for_helper(
        desktop::privileged::Status {
            installed: true,
            running: true,
            authorized_application: true,
            identity_verified: true,
            ..Default::default()
        },
        async { Err(err("management connection lost")) },
    )
    .await;
    assert!(disconnected.is_err());
    let observed = discover_background(&state, async { disconnected }).await;
    assert!(observed.configured);
    assert!(observed.enabled);
}

/// After an upgrade from 0.11 the service is an older build, still sharing
/// the grant it saved, that this app cannot ask: its pipes are another
/// protocol's, and it serves only the copy of the app it was installed from.
/// A cold start sees that grant as held (configured, enabled while the
/// service runs) rather than as nothing, which offered setup; and setup or a
/// resume refuse to configure over it, which would have replaced its policy.
#[cfg(windows)]
#[tokio::test]
async fn an_older_service_keeps_its_grant_held_until_it_is_updated() {
    let older = || desktop::privileged::Status {
        installed: true,
        running: true,
        owned_by_user: true,
        identity_verified: true,
        protocol: desktop::privileged::HELPER_PROTOCOL - 1,
        update_required: true,
        update_available: true,
        background_saved: true,
        ..Default::default()
    };
    let state = DesktopState::default();
    let held = query_background_for_helper(older(), async {
        panic!("an older service's pipes are not this protocol's")
    })
    .await
    .unwrap();
    let held = discover_background(&state, async { Ok(held) }).await;
    assert!(held.held && held.configured && held.enabled);
    assert!(held.settings.is_none() && held.invitation.is_none());
    // Its relay is unknown, not elsewhere: no notice offers to move it.
    let current = RelayScope {
        server: "relay:7666".into(),
        namespace: Some(1),
    };
    assert_eq!(
        with_relay_match(&held, Some(&current))["matches_relay"],
        Value::Null
    );
    // Updating it is the way on, and says so in the code the card explains.
    assert_eq!(
        refuse_held_grant(&older()).map_err(|e| e.code()).err(),
        Some(ErrorCode::HelperOutdated)
    );

    // Stopped or paused it shares nothing now, but its grant stays held.
    let stopped = query_background_for_helper(
        desktop::privileged::Status {
            running: false,
            ..older()
        },
        std::future::pending(),
    )
    .await
    .unwrap();
    assert!(stopped.held && stopped.configured && !stopped.enabled);

    // With no grant saved there is nothing to keep: setup may run, and
    // installs this build as part of it.
    let empty = desktop::privileged::Status {
        background_saved: false,
        ..older()
    };
    assert!(refuse_held_grant(&empty).is_ok());
    let empty = query_background_for_helper(empty, std::future::pending())
        .await
        .unwrap();
    assert!(empty.held && !empty.configured && !empty.enabled);

    // A service of this protocol installed from another copy of the app,
    // where every later upgrade's installer reopens it, is held the same way.
    let other_copy = desktop::privileged::Status {
        protocol: desktop::privileged::HELPER_PROTOCOL,
        update_required: false,
        ..older()
    };
    assert_eq!(
        refuse_held_grant(&other_copy).map_err(|e| e.code()).err(),
        Some(ErrorCode::HelperForeignApp)
    );
    let other_copy = query_background_for_helper(other_copy, std::future::pending())
        .await
        .unwrap();
    assert!(other_copy.held && other_copy.enabled);

    // The service this app was installed for is asked as before.
    let ready = desktop::privileged::Status {
        authorized_application: true,
        protocol: desktop::privileged::HELPER_PROTOCOL,
        update_required: false,
        update_available: false,
        ..older()
    };
    assert!(refuse_held_grant(&ready).is_ok());
    let asked = query_background_for_helper(ready, async {
        Ok(Background {
            configured: true,
            ..unavailable_background("asked")
        })
    })
    .await
    .unwrap();
    assert!(!asked.held && asked.message == "asked");
}

#[cfg(windows)]
#[test]
fn setup_installs_an_outdated_helper_again_and_turns_it_on() {
    use desktop::privileged::Action;
    // Of an older protocol: enabling it again would still refuse to
    // capture, and updating it alone would leave a stopped one off.
    let outdated = desktop::privileged::Status {
        installed: true,
        running: false,
        authorized_application: true,
        identity_verified: true,
        protocol: 2,
        update_required: true,
        ..Default::default()
    };
    assert_eq!(
        helper_setup_action(&outdated),
        Action::Install { enable: true }
    );
    let current = desktop::privileged::Status {
        protocol: desktop::privileged::HELPER_PROTOCOL,
        update_required: false,
        ..outdated
    };
    assert_eq!(helper_setup_action(&current), Action::Enable);
    // Another build, ready: it hosts the old code, so an action the owner
    // started installs this one; startup's restore uses it as it is.
    let other_build = desktop::privileged::Status {
        running: true,
        update_available: true,
        ..current
    };
    assert_eq!(
        helper_setup(&other_build, true),
        Some(Action::Install { enable: true })
    );
    assert_eq!(helper_setup(&other_build, false), None);
    let ready = desktop::privileged::Status {
        update_available: false,
        ..other_build
    };
    assert_eq!(helper_setup(&ready, true), None);
}

#[test]
fn disconnect_cancels_configuration_wait_without_cancelling_reconnect() {
    let root = TempRoot::new("desktop-config-cancel");
    let handle = new_handle(&root);
    handle.runtime.block_on(async {
        // Contend on the real app-state lock used by the FFI call. Setup
        // must be cancelled while the lock is still held, before loading
        // credentials or contacting a relay.
        let config = handle.state.lock().await;
        let connect_at = |invitation: String, max_fps| {
            call(
                &handle,
                Request::Connect(ConnectRequest {
                    invitation: Some(invitation),
                    computer_id: None,
                    relay_only: false,
                    quality: QualityPreset::Balanced,
                    refresh_hz: 60.0,
                    decoders: DecoderOffer {
                        h264: Some([3840, 2160]),
                        h265: Some([2560, 1440]),
                    },
                    resolution: Some(Resolution::P1440),
                    max_fps,
                }),
            )
        };
        let connect = |invitation| connect_at(invitation, 0);
        let invalid = tokio::time::timeout(Duration::from_secs(1), connect(String::new()))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(invalid.code(), ErrorCode::InvalidInvitation);
        let invitation = invitation().encode();
        // A frame rate no viewer asks for is refused before anything waits.
        let unbounded =
            tokio::time::timeout(Duration::from_secs(1), connect_at(invitation.clone(), 240))
                .await
                .unwrap()
                .unwrap_err();
        assert_eq!(unbounded.code(), ErrorCode::InvalidArgument);
        assert!(handle.desktop.connecting.lock().is_none());
        let mut first = std::pin::pin!(connect(invitation.clone()));
        let mut context = Context::from_waker(Waker::noop());
        assert!(first.as_mut().poll(&mut context).is_pending());
        tokio::time::timeout(Duration::from_secs(1), call(&handle, Request::Disconnect))
            .await
            .unwrap()
            .unwrap();

        // A new attempt can start before the cancelled call resumes.
        // Finishing the old call must not unregister the new token.
        let mut second = std::pin::pin!(connect(invitation));
        assert!(second.as_mut().poll(&mut context).is_pending());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), first)
                .await
                .unwrap()
                .is_err()
        );
        assert!(handle.desktop.connecting.lock().is_some());
        call(&handle, Request::Disconnect).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), second)
                .await
                .unwrap()
                .is_err()
        );
        drop(config);
        assert!(handle.desktop.viewer.read().is_none());
        assert!(handle.desktop.connecting.lock().is_none());
    });
}

/// Without a credential no retry can succeed: the attempt ends with a
/// reason the person can act on, not an IO failure the viewer retries.
#[test]
fn connect_without_a_credential_ends_the_attempt() {
    let root = TempRoot::new("desktop-no-credential");
    let handle = new_handle(&root);
    let _credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
    pb_mapper_core::checksum::set_process_msg_header_key(None).unwrap();
    let failure = handle
        .runtime
        .block_on(call(
            &handle,
            Request::Connect(ConnectRequest {
                invitation: Some(invitation().encode()),
                computer_id: None,
                relay_only: false,
                quality: QualityPreset::Balanced,
                refresh_hz: 60.0,
                decoders: DecoderOffer {
                    h264: None,
                    h265: None,
                },
                resolution: None,
                max_fps: 0,
            }),
        ))
        .unwrap_err();
    assert_eq!(failure.code(), ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn disconnect_cancels_setup_while_the_last_viewer_stops() {
    let state = Arc::new(DesktopState::default());
    let (viewer, _host) = scripted_viewer().await;
    state
        .connect_viewer(|_| async { Ok((viewer, connected())) })
        .await
        .unwrap();
    // The last viewer's stop is held: its host never closes.
    let stopping = tokio::spawn({
        let state = state.clone();
        async move { state.disconnect_viewer().await }
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while state.viewer.read().is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // A new attempt registers at once, and the next disconnect cancels it
    // without waiting for that stop.
    let (entered, started) = tokio::sync::oneshot::channel();
    let attempt = tokio::spawn({
        let state = state.clone();
        async move {
            state
                .connect_viewer(|_| async {
                    let _ = entered.send(());
                    std::future::pending::<Result<(Viewer, Connected), CtlError>>().await
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(1), started)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), state.disconnect_viewer())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), attempt)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(!stopping.is_finished());
    stopping.await.unwrap().unwrap();
    assert!(state.viewer.read().is_none());
    assert!(state.connecting.lock().is_none());
}

/// An attempt whose caller gave up on it does not hold the next one off.
#[test]
fn an_abandoned_connect_does_not_stay_pending() {
    let state = DesktopState::default();
    let mut attempt = Box::pin(
        state.connect_viewer(|_| std::future::pending::<Result<(Viewer, Connected), CtlError>>()),
    );
    assert!(
        attempt
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert!(state.connecting.lock().is_some());
    drop(attempt);
    assert!(state.connecting.lock().is_none());
}

#[tokio::test]
async fn disconnect_cancels_pending_setup_without_waiting_for_network() {
    let state = Arc::new(DesktopState::default());
    let (entered, started) = tokio::sync::oneshot::channel();
    let connecting = state.clone();
    let attempt = tokio::spawn(async move {
        connecting
            .connect_viewer(|stage| async move {
                stage.store(stage_code(ConnectStage::Identity), Ordering::Release);
                let _ = entered.send(());
                std::future::pending::<Result<(Viewer, Connected), CtlError>>().await
            })
            .await
    });
    started.await.unwrap();
    // The attempt reports how far it got.
    assert_eq!(
        state.viewer_status(None).unwrap(),
        json!({"state": "connecting", "stage": "identity"})
    );
    tokio::time::timeout(Duration::from_secs(1), state.disconnect_viewer())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), attempt)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(state.viewer.read().is_none());
    assert!(state.connecting.lock().is_none());
    assert_eq!(state.viewer_status(None).unwrap(), Value::Null);
}

/// A blocking task that panicked hit a bug, which trying again would hit
/// again: `INTERNAL`, which ends a viewer's session, wherever it ran, never
/// `IO`, which has the viewer reconnect.
#[tokio::test]
async fn a_panicked_blocking_task_is_internal() {
    let panicked = blocking::<()>(|| panic!("a bug")).await;
    assert_eq!(panicked.unwrap_err().code(), ErrorCode::Internal);
}

/// A still screen for a host a test runs itself.
struct Still;
impl desktop::Backend for Still {
    fn display(&mut self) -> std::io::Result<desktop::Display> {
        Ok(desktop::Display {
            id: 1,
            name: "still".into(),
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        })
    }
    fn capture(&mut self) -> std::io::Result<Vec<u8>> {
        Ok(vec![1; 64])
    }
    fn input(&mut self, _: &desktop::Input) -> std::io::Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
}

type Heard = tokio::sync::mpsc::UnboundedReceiver<Instant>;

/// A forwarder of `host`'s changes that notes when it sent each event.
fn forward_heard(host: &desktop::Host, gap: Duration) -> (tokio::task::JoinHandle<()>, Heard) {
    let (sent, heard) = tokio::sync::mpsc::unbounded_channel();
    let forwarder = forward_changes(host.changes(), gap, move || {
        let _ = sent.send(Instant::now());
    });
    (forwarder, heard)
}

/// The next change event a forwarder sent, when it sent it.
async fn heard(events: &mut Heard) -> Instant {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("a change the window must hear")
        .expect("the host is still forwarding")
}

/// What spares the window a status poll while nobody views this computer:
/// the host's own changes reach it, a viewer's arrival and departure and a
/// stop each as an event after which `host_status` shows them, a burst no
/// more than once per gap with its last change heard, and forwarding ends
/// with the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hosts_changes_reach_the_window_spaced_and_end_with_it() {
    // The relay installs the test credential process-wide.
    let _credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let relay = pb_mapper_testkit::Relay::start("ffi-host-changes").await;
    let client = pb_mapper_testkit::admin_client(relay.addr());
    let mut options = desktop::HostOptions::new("desktop:ffi-changes");
    options.allow_direct = false;
    let host = desktop::Host::builder(options)
        .backend(|| Ok(Still))
        .start(&client)
        .await
        .unwrap();
    let gap = Duration::from_millis(50);

    // A viewer arrives, and leaves.
    let (forwarder, mut events) = forward_heard(&host, gap);
    let viewer = Viewer::connect(
        &client,
        host.invitation(),
        pb_mapper::ConnectOptions {
            path: pb_mapper::PathPolicy::RelayOnly,
            ..Default::default()
        },
        ViewerConfig::new(vec![VideoCodec::Jpeg]),
    )
    .await
    .unwrap();
    heard(&mut events).await;
    assert!(host.status().viewer.is_some(), "heard before it shows");
    viewer.stop().await.unwrap();
    while host.status().viewer.is_some() {
        heard(&mut events).await;
    }
    forwarder.abort();

    // A burst, begun once the forwarder waits out its gap: what follows is
    // heard, though no sooner than the gap after.
    let (forwarder, mut events) = forward_heard(&host, gap);
    host.set_control_allowed(false);
    let first = heard(&mut events).await;
    for allowed in [true, false, true, false, true] {
        host.set_control_allowed(allowed);
    }
    let second = heard(&mut events).await;
    assert!(second - first >= gap, "{:?}", second - first);

    // A stop, and the end of forwarding once the host is gone.
    host.stop().await.unwrap();
    heard(&mut events).await;
    assert_eq!(host.status().state, desktop::HostState::Stopped);
    drop(host);
    tokio::time::timeout(Duration::from_secs(5), forwarder)
        .await
        .expect("forwarding ends with the host")
        .unwrap();
}
