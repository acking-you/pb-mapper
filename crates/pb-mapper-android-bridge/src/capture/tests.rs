//! The capture bridge between a host and a service played by the test.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

const WAIT: Duration = Duration::from_secs(5);

fn phone() -> CaptureInfo {
    CaptureInfo {
        sdk: 34,
        display: DisplayGeometry {
            width: 1080,
            height: 2400,
            rotation: 0,
            density_dpi: 420,
            refresh_mhz: 120_000,
        },
        h264: Some(EncoderInfo {
            hardware: true,
            max_long: 4096,
            max_short: 2304,
            alignment: 2,
        }),
        h265: None,
    }
}

fn counter() -> (Wake, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let woken = Arc::clone(&count);
    let wake: Wake = Arc::new(move || {
        woken.fetch_add(1, Ordering::SeqCst);
    });
    (wake, count)
}

/// An ended hook that counts its calls and stays for as long as `kept`.
fn ended_hook(kept: bool) -> (Ended, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let called = Arc::clone(&count);
    let hook: Ended = Arc::new(move || {
        called.fetch_add(1, Ordering::SeqCst);
        kept
    });
    (hook, count)
}

/// A service that opens whatever it is asked and then stops.
fn opener(capture: &Arc<Capture>, session: u64) -> thread::JoinHandle<Open> {
    let capture = Arc::clone(capture);
    thread::spawn(move || {
        loop {
            match capture.next(session, WAIT) {
                Command::Open(open) => {
                    let opened = Opened {
                        encoder: "c2.test.avc.encoder".into(),
                        hardware: true,
                    };
                    capture.opened(session, open.epoch, Ok(opened));
                    return open;
                }
                Command::Idle => {}
                other => panic!("unexpected {other:?}"),
            }
        }
    })
}

/// The whole display as a picture of `width` x `height`.
fn still(width: u32, height: u32) -> Still {
    Still {
        crop: [0, 0, 1080, 2400],
        width,
        height,
        quality: 80,
    }
}

fn open(capture: &Arc<Capture>, wake: Wake) -> Result<(u64, Opened), CaptureError> {
    capture.open(Codec::H264, 1080, 2400, 4_000_000, 60, wake, WAIT)
}

#[test]
fn info_is_read_from_what_the_service_sends() {
    let info: CaptureInfo = serde_json::from_str(
        r#"{"sdk":34,"display":{"width":1080,"height":2400,"rotation":1,"density_dpi":420,"refresh_mhz":60000},
            "h264":{"hardware":true,"max_long":4096,"max_short":2304,"alignment":2},"later":1}"#,
    )
    .unwrap();
    assert_eq!(info.display.rotation, 1);
    assert_eq!(info.encoder(Codec::H264).map(|e| e.max_long), Some(4096));
    assert_eq!(info.encoder(Codec::H265), None);
}

#[test]
fn an_encoder_is_opened_fed_and_drained_through_its_epoch() {
    let capture = Arc::new(Capture::default());
    let (wake, woken) = counter();
    assert_eq!(
        open(&capture, Arc::clone(&wake)).unwrap_err().kind,
        CaptureErrorKind::Off
    );
    let session = capture.attach(phone());
    assert_eq!(capture.claim(), Ok(session));
    let service = opener(&capture, session);
    let (epoch, opened) = open(&capture, wake).unwrap();
    assert_eq!(service.join().unwrap().epoch, epoch);
    assert!(opened.hardware);

    // A picture wakes the host and is new once.
    assert!(!capture.has_fresh(epoch));
    capture.frame(session);
    capture.frame(session);
    assert_eq!(woken.load(Ordering::SeqCst), 2);
    assert_eq!(
        capture.take_fresh(epoch).map(|fresh| fresh.pictures),
        Some(2)
    );
    assert_eq!(capture.take_fresh(epoch), None);

    // A submit not yet taken is replaced, its keyframe kept; a rate
    // goes before it.
    let submit = |pts_us, keyframe| capture.submit(epoch, Submit { pts_us, keyframe });
    submit(1000, true).unwrap();
    submit(2000, false).unwrap();
    capture.set_rate(epoch, 2_000_000);
    assert_eq!(capture.next(session, WAIT), Command::Rate(2_000_000));
    assert_eq!(
        capture.next(session, WAIT),
        Command::Submit(Submit {
            pts_us: 2000,
            keyframe: true
        })
    );
    assert_eq!(capture.next(session, Duration::ZERO), Command::Idle);

    // Units come back in order; one of another epoch is dropped.
    assert!(capture.unit(session, epoch, &[0, 0, 0, 1, 0x67], 0, true));
    assert!(capture.unit(session, epoch, &[0, 0, 0, 1, 0x65], 2000, false));
    assert!(!capture.unit(session, epoch + 1, &[1], 3000, false));
    assert_eq!(capture.units(epoch), 2);
    let config = capture.take_unit(epoch).unwrap().unwrap();
    assert!(config.config && config.bytes == [0, 0, 0, 1, 0x67]);
    assert_eq!(capture.take_unit(epoch).unwrap().unwrap().pts_us, 2000);
    assert_eq!(capture.take_unit(epoch), Ok(None));

    // Closing tells the service once, and its late reports reach nobody.
    capture.close(epoch);
    capture.close(epoch);
    assert_eq!(capture.next(session, WAIT), Command::Close);
    assert_eq!(capture.next(session, Duration::ZERO), Command::Idle);
    assert!(!capture.unit(session, epoch, &[1], 4000, false));
    assert!(submit(5000, false).is_err());
}

#[test]
fn a_failed_open_and_a_failed_encoder_reach_the_host() {
    let capture = Arc::new(Capture::default());
    let session = capture.attach(phone());
    let refuse = thread::spawn({
        let capture = Arc::clone(&capture);
        move || {
            let Command::Open(open) = capture.next(session, WAIT) else {
                panic!("no open");
            };
            let failure = CaptureError::new(CaptureErrorKind::Size, "too large");
            capture.opened(session, open.epoch, Err(failure));
        }
    });
    let (wake, woken) = counter();
    let refused = open(&capture, Arc::clone(&wake)).unwrap_err();
    assert_eq!(refused.kind, CaptureErrorKind::Size);
    refuse.join().unwrap();

    // An open nobody answers is withdrawn, and the service told to
    // close whatever it may have built.
    let unanswered = capture.open(
        Codec::H264,
        64,
        64,
        1_000_000,
        30,
        Arc::clone(&wake),
        Duration::from_millis(20),
    );
    assert_eq!(unanswered.unwrap_err().kind, CaptureErrorKind::Timeout);
    assert_eq!(capture.next(session, WAIT), Command::Close);

    let service = opener(&capture, session);
    let (epoch, _) = open(&capture, wake).unwrap();
    service.join().unwrap();
    let failure = CaptureError::new(CaptureErrorKind::Encoder, "codec error");
    capture.failed(session, epoch, failure.clone());
    assert_eq!(woken.load(Ordering::SeqCst), 1);
    assert_eq!(capture.take_unit(epoch), Err(failure));
    // Nothing more is taken from a failed encoder.
    assert!(!capture.unit(session, epoch, &[1], 0, false));
}

#[test]
fn a_host_that_stops_collecting_fails_its_encoder() {
    let capture = Arc::new(Capture::default());
    let session = capture.attach(phone());
    let service = opener(&capture, session);
    let (wake, _) = counter();
    let (epoch, _) = open(&capture, wake).unwrap();
    service.join().unwrap();
    for pts in 0..=MAX_UNITS as u64 {
        assert!(capture.unit(session, epoch, &[1], pts, false));
    }
    assert_eq!(
        capture.take_unit(epoch).unwrap_err().kind,
        CaptureErrorKind::Overrun
    );
    let oversized = vec![0; MAX_UNIT + 1];
    let service = opener(&capture, session);
    let (wake, _) = counter();
    let (epoch, _) = open(&capture, wake).unwrap();
    service.join().unwrap();
    capture.unit(session, epoch, &oversized, 0, false);
    assert_eq!(
        capture.take_unit(epoch).unwrap_err().kind,
        CaptureErrorKind::Encoder
    );
}

#[test]
fn the_end_of_the_consent_fails_everything_and_tells_the_host() {
    let capture = Arc::new(Capture::default());
    let (hook, ended) = ended_hook(true);
    capture.on_ended(hook);
    // A session no host claimed ends quietly.
    let unclaimed = capture.attach(phone());
    capture.detach(unclaimed);
    assert_eq!(ended.load(Ordering::SeqCst), 0);

    let session = capture.attach(phone());
    capture.claim().unwrap();
    let service = opener(&capture, session);
    let (wake, woken) = counter();
    let (epoch, _) = open(&capture, wake).unwrap();
    service.join().unwrap();
    let waiting = thread::spawn({
        let capture = Arc::clone(&capture);
        move || capture.still(still(64, 64), WAIT)
    });
    // The still is asked for, then the owner stops sharing.
    let Command::Still(asked) = capture.next(session, WAIT) else {
        panic!("no still");
    };
    assert_eq!(asked.still, still(64, 64));
    capture.detach(session);
    assert_eq!(
        waiting.join().unwrap().unwrap_err().kind,
        CaptureErrorKind::Ended
    );
    assert_eq!(ended.load(Ordering::SeqCst), 1);
    assert_eq!(woken.load(Ordering::SeqCst), 1);
    assert!(!capture.attached());
    assert_eq!(
        capture.take_unit(epoch).unwrap_err().kind,
        CaptureErrorKind::Ended
    );
    assert_eq!(capture.next(session, Duration::ZERO), Command::Detached);
    // The old session's late detach does not end a newer one.
    let newer = capture.attach(phone());
    capture.detach(session);
    assert_eq!(capture.session(), Some(newer));
}

#[test]
fn a_host_that_lets_go_stops_the_service_without_the_hook() {
    let capture = Arc::new(Capture::default());
    let (hook, ended) = ended_hook(true);
    capture.on_ended(hook);
    // One whose owner is gone is called once more, and then dropped.
    let (gone, gone_called) = ended_hook(false);
    capture.on_ended(gone);
    // A consent no host claimed yet is not a host's to let go of.
    let session = capture.attach(phone());
    assert_eq!(capture.claimed(), None);
    capture.release();
    assert_eq!(capture.session(), Some(session));
    assert_eq!(capture.claim(), Ok(session));
    assert_eq!(capture.claimed(), Some(session));
    // A host that starts again claims the same consent anew.
    assert_eq!(capture.claim(), Ok(session));
    capture.release();
    assert_eq!(capture.next(session, Duration::ZERO), Command::Detached);
    assert_eq!(ended.load(Ordering::SeqCst), 0);
    assert_eq!(capture.claim().unwrap_err().kind, CaptureErrorKind::Off);

    // Another consent in a claimed one's place ends the first under its
    // host, which is told.
    let first = capture.attach(phone());
    capture.claim().unwrap();
    let second = capture.attach(phone());
    assert_eq!(ended.load(Ordering::SeqCst), 1);
    assert_eq!(gone_called.load(Ordering::SeqCst), 1);
    assert_eq!(capture.next(first, Duration::ZERO), Command::Detached);
    assert_eq!((capture.session(), capture.claimed()), (Some(second), None));
    // The second is ended from the host's side, as for a host nobody can
    // reach any more: only the hook still wanted hears.
    capture.claim().unwrap();
    capture.end();
    assert_eq!(ended.load(Ordering::SeqCst), 2);
    assert_eq!(gone_called.load(Ordering::SeqCst), 1);
    assert_eq!(capture.next(second, Duration::ZERO), Command::Detached);
    capture.end();
    assert_eq!(ended.load(Ordering::SeqCst), 2);
}

#[test]
fn a_still_is_answered_by_its_own_id_and_a_rotation_is_seen() {
    let capture = Arc::new(Capture::default());
    let session = capture.attach(phone());
    let answer = thread::spawn({
        let capture = Arc::clone(&capture);
        move || {
            let Command::Still(still) = capture.next(session, WAIT) else {
                panic!("no still");
            };
            // A stale answer first: nobody waits for it.
            capture.still_done(session, still.id + 7, Ok(vec![0]));
            capture.still_done(session, still.id, Ok(vec![0xff, 0xd8]));
        }
    });
    assert_eq!(capture.still(still(1080, 2400), WAIT), Ok(vec![0xff, 0xd8]));
    answer.join().unwrap();

    // Two callers at once, the host's thread and an agent's screenshot:
    // each gets its own picture, whichever the service answers first.
    let ask = |width| {
        let capture = Arc::clone(&capture);
        thread::spawn(move || capture.still(still(width, width), WAIT))
    };
    let (small, large) = (ask(64), ask(128));
    let mut taken = Vec::new();
    while taken.len() < 2 {
        if let Command::Still(request) = capture.next(session, WAIT) {
            taken.push(request);
        }
    }
    for request in taken.iter().rev() {
        let width = u8::try_from(request.still.width).unwrap();
        capture.still_done(session, request.id, Ok(vec![width]));
    }
    assert_eq!(small.join().unwrap(), Ok(vec![64]));
    assert_eq!(large.join().unwrap(), Ok(vec![128]));

    // One nobody answers is withdrawn: the service is not asked for it
    // later, and its late answer reaches nobody.
    let unanswered = capture.still(still(32, 32), Duration::ZERO);
    assert_eq!(unanswered.unwrap_err().kind, CaptureErrorKind::Timeout);
    assert_eq!(capture.next(session, Duration::ZERO), Command::Idle);

    let turned = DisplayGeometry {
        width: 2400,
        height: 1080,
        rotation: 1,
        ..phone().display
    };
    capture.geometry(session, turned);
    assert_eq!(capture.display(), Some(turned));
    assert_eq!(capture.info().map(|info| info.display.rotation), Some(0));
}
