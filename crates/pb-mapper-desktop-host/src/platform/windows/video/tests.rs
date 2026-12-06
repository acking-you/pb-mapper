use super::{drain::unsubmitted, submit::sample_time, *};
#[test]
fn an_encoder_that_never_asks_for_input_is_blamed_not_capture() {
    let h265_failed = |asked, starved| {
        crate::failure_kind(&unsubmitted(VideoCodec::H265, asked, starved))
            == Some(FailureKind::EncoderFailed {
                codec: VideoCodec::H265,
            })
    };
    // Asked, a sample free, and capture had no image: capture is stuck,
    // and is retried with H.265 still on.
    assert!(!h265_failed(true, false));
    // Never asked, or no free sample: the encoder's, so H.265 is turned
    // off and the viewer reconnects to H.264.
    assert!(h265_failed(false, false));
    assert!(h265_failed(true, true));
}

/// A present's counter reading becomes an `Instant` by its age: now is
/// now, an older reading earlier, one ahead now, one over a second old
/// none; and the sample times built on them only rise.
#[test]
fn presents_are_dated_by_their_age_on_the_performance_counter() {
    let mut frequency: i64 = 0;
    // SAFETY: out parameters the calls fill.
    unsafe { QueryPerformanceFrequency(&mut frequency) }.unwrap();
    // Bracketed by two clock reads, so a preemption anywhere between
    // them widens the bracket instead of failing the test; the slack
    // covers only rounding.
    let before = Instant::now();
    let mut now: i64 = 0;
    // SAFETY: as above.
    unsafe { QueryPerformanceCounter(&mut now) }.unwrap();
    let read = present_instant(now).unwrap();
    let earlier = present_instant(now - frequency / 10).unwrap();
    let ahead = present_instant(now + frequency).unwrap();
    let after = Instant::now();
    let slack = Duration::from_millis(1);
    let within = |at: Instant| at + slack >= before && at <= after + slack;
    assert!(within(read), "{read:?} not in {before:?}..{after:?}");
    assert!(within(earlier + Duration::from_millis(100)));
    assert!(within(ahead));
    assert_eq!(present_instant(now - frequency * 2), None);

    let at = Instant::now();
    assert_eq!(counter_instant(1_000, 1_000, 10_000_000, at), Some(at));
    assert_eq!(
        counter_instant(1_000, 11_000, 10_000_000, at),
        Some(at - Duration::from_millis(1))
    );
    assert_eq!(counter_instant(2_000, 1_000, 10_000_000, at), Some(at));
    assert_eq!(counter_instant(0, 10_000_001, 10_000_000, at), None);

    let created = at - Duration::from_secs(1);
    assert_eq!(sample_time(at, created, None), 1_000_000);
    assert_eq!(sample_time(at, created, Some(999_000)), 1_000_000);
    assert_eq!(sample_time(at, created, Some(1_000_000)), 1_000_001);
    assert_eq!(
        sample_time(created - Duration::from_secs(1), created, Some(5)),
        6
    );
}

/// A display DXGI scans out turned reaches the video processor as the
/// same clockwise turn, which stands its picture upright at the
/// display's size; an unspecified rotation is none, and an unknown one
/// fails rather than being guessed.
#[test]
fn a_rotated_display_is_turned_upright_by_the_same_clockwise_angle() {
    use converter::processor_rotation;
    let turn = |rotation| display_rotation(rotation).map(processor_rotation).ok();
    assert_eq!(turn(DXGI_MODE_ROTATION_IDENTITY), Some(None));
    assert_eq!(turn(DXGI_MODE_ROTATION_UNSPECIFIED), Some(None));
    assert_eq!(
        turn(DXGI_MODE_ROTATION_ROTATE90),
        Some(Some(D3D11_VIDEO_PROCESSOR_ROTATION_90))
    );
    assert_eq!(
        turn(DXGI_MODE_ROTATION_ROTATE180),
        Some(Some(D3D11_VIDEO_PROCESSOR_ROTATION_180))
    );
    assert_eq!(
        turn(DXGI_MODE_ROTATION_ROTATE270),
        Some(Some(D3D11_VIDEO_PROCESSOR_ROTATION_270))
    );
    assert_eq!(turn(DXGI_MODE_ROTATION(5)), None);
    // A portrait display, whose mode is given upright as its desktop
    // is, is captured landscape, as scanned out, and encoded portrait.
    for rotation in [DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE270] {
        let rotation = display_rotation(rotation).unwrap();
        let captured = rotation.scanned_out((1080, 1920), (1080, 1920));
        assert_eq!(captured, (1920, 1080));
        assert_eq!(rotation.upright(captured), (1080, 1920));
    }
}
