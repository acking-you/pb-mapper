//! What the worker pushes unasked: units.
use super::*;

/// Protocol 12 over a pipe to a worker serving a pushing encoder: the unit
/// a capture submitted reaches thread C with no drain request, waking it,
/// and the units pending count what the worker's encoder holds and what
/// thread C has not taken, together.
#[test]
fn units_arrive_without_a_drain_request() {
    let probe = Probe::default();
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-oop-push");
    let asked = Arc::new(AtomicUsize::new(0));
    let requests = asked.clone();
    let (mut backend, helper) = synthetic::<true>(
        &probe,
        journal.to_path_buf(),
        |_| None,
        move |_| {
            requests.fetch_add(1, Ordering::SeqCst);
        },
    );
    let waiter = bound(&mut backend);
    let context = backend.context().unwrap();
    backend
        .configure_video(crate::VideoLimits::for_viewer(60.0), 60)
        .unwrap();
    let rate = crate::VideoRate {
        bitrate: crate::qos::ENCODER_BITRATE_MIN,
        pace_fps: 60,
    };
    let before = asked.load(Ordering::SeqCst);
    // The encoder finishes the unit a millisecond after the submit, on a
    // thread of its own.
    let early = backend
        .capture_video(&context, VideoCodec::H264, true, rate)
        .unwrap();
    let unit = match early {
        Some(unit) => unit,
        None => {
            assert_eq!(backend.pending_video(), 1, "the worker's encoder holds it");
            woken(&waiter, || !backend.link.shared.lock().queue.is_empty());
            assert_eq!(backend.pending_video(), 1, "pushed, and not taken yet");
            backend
                .drain_video(&context, Duration::ZERO)
                .unwrap()
                .unwrap()
        }
    };
    assert!(unit.format.keyframe);
    assert_eq!(backend.pending_video(), 0);
    assert_eq!(
        asked.load(Ordering::SeqCst) - before,
        1,
        "the capture alone"
    );
    drop(backend);
    helper.join().unwrap();
}
