//! The viewer's operations: hot ops that never wait, and the view.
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
