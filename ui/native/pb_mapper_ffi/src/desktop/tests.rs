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

fn eventually(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !condition() {
        assert!(Instant::now() < deadline, "condition not reached");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A snapshot as the app reads it.
fn json(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

mod background;
#[cfg(any(target_os = "macos", windows))]
mod computer_use;
mod connect;
mod host;
mod viewer;
