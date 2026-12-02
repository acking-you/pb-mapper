//! The viewer's operations: hot ops that never wait, the view, invitations and strict requests.
use super::*;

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

/// How soon a call that waits for nothing returns: longer than a loaded
/// machine may take to run it, and well short of what waiting would cost, a
/// blocked pull's 1 s or the disconnect's 3 s drain.
const PROMPT: Duration = Duration::from_millis(500);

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
