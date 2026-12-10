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

fn open(capture: &Arc<Capture>, wake: Wake) -> Result<(u64, Opened), CaptureError> {
    capture.open(Codec::H264, 1080, 2400, 4_000_000, 60, wake, WAIT)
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
