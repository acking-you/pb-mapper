//! A lost or failing helper, and what the client refuses of it.
use super::*;

/// A lost pipe fails the call that met it and every later one with
/// `NotConnected`, which ends the session; nothing is sent again.
#[test]
fn a_lost_helper_fails_every_later_call_as_not_connected() {
    let (pipe, worker) = tokio::io::duplex(1 << 16);
    drop(worker);
    let mut backend = RemoteBackend::new(runtime(), pipe, BackendCaps::default()).unwrap();
    let lost = backend.context().unwrap_err();
    assert_eq!(lost.kind(), std::io::ErrorKind::NotConnected);
    assert_eq!(crate::failure_kind(&lost), None);
    for later in [
        backend.capture().unwrap_err(),
        backend.cursor(&desktop()).unwrap_err(),
        backend
            .drain_video(&desktop(), Duration::ZERO)
            .map(|_| ())
            .unwrap_err(),
    ] {
        assert_eq!(later.kind(), std::io::ErrorKind::NotConnected);
    }
}

#[test]
fn a_helper_error_keeps_the_desktop_and_its_pointer() {
    let desktop = desktop();
    let pointer = CursorPosition {
        x: 3,
        y: 4,
        visible: true,
    };
    // A helper whose LockWorkStation fails: Input gets an error, Release and
    // Close report no desktop, Presented reports it without looking at the
    // pointer, and the rest report both.
    let reported = desktop.clone();
    let (mut backend, helper) = remote(move |request| {
        let mut response = Response::default();
        match request {
            Request::Input { .. } => response.error = Some("lock failed".into()),
            Request::Release {} | Request::Close {} => {}
            Request::Presented { .. } => response.context = Some(reported.clone()),
            _ => {
                response.context = Some(reported.clone());
                response.cursor = Some(pointer);
            }
        }
        response
    });
    assert_eq!(backend.context().unwrap(), desktop);
    assert_eq!(backend.cursor(&desktop).unwrap(), Some(pointer));
    // Neither a failed lock nor a release says the desktop changed, and a
    // lease renewal does not observe the pointer.
    assert!(backend.input_in_context(&desktop, &Input::Lock {}).is_err());
    assert_eq!(backend.cursor(&desktop).unwrap(), Some(pointer));
    backend.release();
    assert_eq!(backend.cursor(&desktop).unwrap(), Some(pointer));
    backend.presented(&desktop).unwrap();
    assert_eq!(backend.cursor(&desktop).unwrap(), Some(pointer));
    drop(backend);
    helper.join().unwrap();
}

/// A shape whose bitmap is not the size its header gives is refused, and
/// not asked for again until the worker numbers a newer one.
#[test]
fn a_misfit_helper_shape_is_refused() {
    let desktop = desktop();
    let reported = desktop.clone();
    let (mut backend, helper) = remote(move |request| Response {
        context: Some(reported.clone()),
        shape_serial: request.observes_cursor().then_some(1),
        // A pixel's header over the empty record `remote` writes.
        shape: matches!(request, Request::CursorShape {}).then_some(ShapeHeader {
            kind: crate::CursorKind::Arrow,
            width: 1,
            height: 1,
            hot_x: 0,
            hot_y: 0,
        }),
        ..Response::default()
    });
    backend.context().unwrap();
    let refused = backend.cursor_shape(&desktop).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(backend.cursor_shape(&desktop).unwrap(), None);
    drop(backend);
    helper.join().unwrap();
}

/// A unit longer than any record may be, more units than an encoder holds,
/// or more pending than a worker may report, break the protocol: the link
/// is dropped, and every later call fails as `NotConnected`.
#[test]
fn an_oversize_unit_or_one_too_many_is_refused() {
    for broken in 0..3 {
        let (mut backend, helper) = pushing(move |request| {
            let mut script = vec![];
            if matches!(request, Request::Presented { .. }) {
                match broken {
                    0 => {
                        let (record, _) = unit(1, 0, 0);
                        script.push((record, Some(vec![0; ipc::MAX_FRAME + 1])));
                    }
                    1 => script.extend((0..=QUEUED_MAX).map(|_| unit(1, 0, 0))),
                    _ => script.push(unit(1, PENDING_MAX + 1, 0)),
                }
            }
            script.extend(reply(Response {
                context: Some(desktop()),
                ..Response::default()
            }));
            script
        });
        let desktop = desktop();
        backend.context().unwrap();
        let refused = backend.presented(&desktop).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::NotConnected, "{broken}");
        let later = backend.context().unwrap_err();
        assert_eq!(later.kind(), std::io::ErrorKind::NotConnected);
        drop(backend);
        helper.join().unwrap();
    }
}

/// A pushed pointer outside the display the worker last reported is not
/// taken: the last one stays. One inside replaces it.
#[test]
fn an_out_of_display_pointer_is_refused() {
    let step = Arc::new(AtomicUsize::new(0));
    let (mut backend, helper) = pushing(move |request| {
        let mut script = vec![];
        if matches!(request, Request::Presented { .. }) {
            script.push(match step.fetch_add(1, Ordering::SeqCst) {
                0 => pointer(64, 10),
                1 => pointer(-1, 10),
                _ => pointer(5, 6),
            });
        }
        script.extend(reply(Response {
            context: Some(desktop()),
            cursor: Some(CursorPosition {
                x: 3,
                y: 4,
                visible: true,
            }),
            ..Response::default()
        }));
        script
    });
    let desktop = desktop();
    backend.context().unwrap();
    let at = |backend: &mut RemoteBackend| {
        let cursor = backend.cursor(&desktop).unwrap().unwrap();
        (cursor.x, cursor.y)
    };
    assert_eq!(at(&mut backend), (3, 4));
    for _ in 0..2 {
        backend.presented(&desktop).unwrap();
        assert_eq!(at(&mut backend), (3, 4));
    }
    backend.presented(&desktop).unwrap();
    assert_eq!(at(&mut backend), (5, 6));
    drop(backend);
    helper.join().unwrap();
}

/// A capture's answer dates its picture by its age: an age over a second
/// is no date, and the picture paces on the grid.
#[test]
fn an_age_over_a_second_is_ignored() {
    let (mut backend, helper) = pushing(|request| {
        let (presented_ago_us, presented_count) = match request {
            Request::Video { keyframe: true, .. } => (Some(2_000_000), Some(1)),
            Request::Video { .. } => (Some(1_500), Some(3)),
            _ => (None, None),
        };
        reply(Response {
            context: Some(desktop()),
            presented_ago_us,
            presented_count,
            ..Response::default()
        })
    });
    let desktop = desktop();
    backend
        .capture_video(&desktop, VideoCodec::H264, true, rate())
        .unwrap();
    assert!(backend.submitted_video());
    assert_eq!(backend.submitted_picture(), None);
    let before = Instant::now();
    backend
        .capture_video(&desktop, VideoCodec::H264, false, rate())
        .unwrap();
    let after = Instant::now();
    let picture = backend.submitted_picture().unwrap();
    assert_eq!(picture.presents, 3);
    let age = Duration::from_micros(1_500);
    assert!(picture.at >= before - age && picture.at <= after - age);
    drop(backend);
    helper.join().unwrap();
}
