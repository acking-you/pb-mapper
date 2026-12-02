//! The H.265 answers kept per GPU and driver.
use super::*;

/// Protocol 11 over a pipe to workers serving a synthetic display, one per
/// session as the helper starts them. A worker names its GPU only for a
/// viewer that decodes H.265. The first on a GPU is asked about H.265; a
/// later one on the same GPU and driver is not, and says what the first's
/// probe said. A new driver is asked again, and so is every worker that
/// names no GPU, or whose answer was no probe's of it.
#[test]
fn a_later_worker_on_the_same_gpu_and_driver_is_not_asked_about_h265() {
    let probe = Probe::default();
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-oop-h265-kept");
    let named = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(AtomicUsize::new(0));
    let session = |adapter: fn(&crate::Display) -> Option<NamedAdapter>| {
        let (named, asked) = (named.clone(), asked.clone());
        let (mut backend, helper) =
            synthetic::<false>(&probe, journal.to_path_buf(), adapter, move |request| {
                match request {
                    Request::Adapter {} => named.fetch_add(1, Ordering::SeqCst),
                    Request::H265 {} => asked.fetch_add(1, Ordering::SeqCst),
                    _ => 0,
                };
            });
        // The synthetic display encodes H.264 alone.
        assert!(!backend.describe(false).unwrap().caps.h265);
        assert!(!backend.describe(true).unwrap().caps.h265);
        drop(backend);
        helper.join().unwrap();
    };
    // An AMD GPU, on one driver and then on the next, as the worker's probe
    // of it answered; then on a third, found after a probe that had found no
    // GPU for the display.
    fn gpu(driver: u64) -> Option<AdapterKey> {
        AdapterKey::new(0x1002, 0x744c, 0x5315_1849, 0xc8, driver)
    }
    let first_driver: fn(&crate::Display) -> Option<NamedAdapter> = |_| {
        Some(NamedAdapter {
            key: gpu(1)?,
            h265: Some(false),
        })
    };
    let next_driver: fn(&crate::Display) -> Option<NamedAdapter> = |_| {
        Some(NamedAdapter {
            key: gpu(2)?,
            h265: Some(false),
        })
    };
    let unprobed: fn(&crate::Display) -> Option<NamedAdapter> = |_| {
        Some(NamedAdapter {
            key: gpu(3)?,
            h265: None,
        })
    };
    session(first_driver);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    session(first_driver);
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the same GPU and driver");
    session(next_driver);
    assert_eq!(asked.load(Ordering::SeqCst), 2, "a new driver");
    session(next_driver);
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    session(unprobed);
    session(unprobed);
    assert_eq!(asked.load(Ordering::SeqCst), 4, "a no without a probe");
    session(|_| None);
    session(|_| None);
    assert_eq!(asked.load(Ordering::SeqCst), 6, "no GPU named");
    assert_eq!(named.load(Ordering::SeqCst), 8, "once per H.265 viewer");
}

/// An answer of yes is kept as a no is, until that GPU's H.265 encoder
/// fails, as thread C then turns H.265 off: the next worker on it is asked
/// again.
#[test]
fn an_h265_encoder_failure_drops_the_answer_kept_for_its_gpu() {
    // An Intel GPU on driver 31.0.101.5333.
    let adapter = AdapterKey::new(
        0x8086,
        0x56a0,
        0x1020_8086,
        8,
        (31 << 48) | (101 << 16) | 5333,
    );
    let encoder_failed = FailureKind::EncoderFailed {
        codec: VideoCodec::H265,
    };
    let asked = Arc::new(AtomicUsize::new(0));
    let session = || {
        let asked = asked.clone();
        started(move |request| {
            let mut response = Response {
                context: Some(desktop()),
                ..Response::default()
            };
            match request {
                Request::Adapter {} => response.adapter = adapter,
                Request::H265 {} => {
                    asked.fetch_add(1, Ordering::SeqCst);
                    response.h265 = Some(true);
                    response.adapter = adapter;
                }
                Request::Video { .. } => {
                    response.error = Some("the HEVC encoder took no input".into());
                    response.failure = Some(encoder_failed);
                }
                _ => {}
            }
            response
        })
    };
    for kept in [false, true] {
        let (mut backend, helper) = session();
        assert!(backend.describe(true).unwrap().caps.h265);
        assert_eq!(asked.load(Ordering::SeqCst), 1, "kept: {kept}");
        drop(backend);
        helper.join().unwrap();
    }
    let (mut backend, helper) = session();
    assert!(backend.describe(true).unwrap().caps.h265);
    let Err(failed) = backend.capture_video(&desktop(), VideoCodec::H265, true, rate()) else {
        panic!("the worker's encoder failed");
    };
    assert_eq!(crate::failure_kind(&failed), Some(encoder_failed));
    drop(backend);
    helper.join().unwrap();
    let (mut backend, helper) = session();
    assert!(backend.describe(true).unwrap().caps.h265);
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    drop(backend);
    helper.join().unwrap();
}

/// The process keeps the answers of at most eight GPUs, dropping the
/// oldest; a GPU answered again replaces its answer.
#[test]
fn the_kept_h265_answers_are_bounded() {
    let adapter = |device| AdapterKey::new(0x10de, device, 0, 0, 1).unwrap();
    let mut answers = H265Answers::new();
    for device in 0..=8 {
        answers.put(adapter(device), device % 2 == 0);
    }
    assert_eq!(answers.0.len(), H265_ANSWERS_KEPT);
    assert_eq!(answers.get(&adapter(0)), None);
    for device in 1..=8 {
        assert_eq!(answers.get(&adapter(device)), Some(device % 2 == 0));
    }
    answers.put(adapter(1), true);
    assert_eq!(answers.0.len(), H265_ANSWERS_KEPT);
    assert_eq!(answers.get(&adapter(1)), Some(true));
    assert_eq!(answers.get(&adapter(2)), Some(true));
    answers.forget(&adapter(1));
    assert_eq!(answers.get(&adapter(1)), None);
}
