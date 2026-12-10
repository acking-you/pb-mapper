//! The VideoToolbox session as thread C drives it: keyframes.
use super::*;

/// The session encodes NV12 as Annex B: a keyframe exactly where one is
/// asked for, each carrying its SPS and PPS, and nothing but P-frames
/// between them (an unbounded GOP); the output wakes thread C. A unit the
/// encoder drops, or outputs later than `LATE_OUTPUT` and so discards (a
/// cold software encoder on a busy runner can take that long for its
/// first), leaves no output and a keyframe due: it is submitted again as
/// thread C would, as a keyframe. The first picture is new, and each repeat
/// of it after it came out is a duplicate.
#[test]
fn keyframes_come_only_when_asked_and_carry_their_parameter_sets() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let mut encoder = Encoder::new(
        VideoCodec::H264,
        Frame::exact(640, 360),
        30,
        2_000_000,
        &Waker(wake.clone()),
    )
    .expect("VideoToolbox makes an H.264 session on every Mac, in software if need be");
    let picture = picture(640, 360);
    let asked = [true, false, false, false, true, false];
    let unit = |frame| if frame > 0 { Unit::Repeat } else { Unit::Fresh };
    for (frame, asked) in asked.into_iter().enumerate() {
        let mut keyframe = asked;
        let mut submitted = Instant::now();
        encoder.encode(&picture, keyframe, unit(frame)).unwrap();
        let deadline = submitted + Duration::from_secs(3);
        let mut retries = 0;
        let unit = loop {
            // Read before the queue: an output leaves `pending` and joins the
            // queue under one lock, so nothing pending and nothing queued is
            // a unit that came to nothing.
            let idle = encoder.pending() == 0;
            if let Some(unit) = encoder.drain().unwrap() {
                break unit;
            }
            if idle {
                assert!(encoder.keyframe_due() || !keyframe, "frame {frame}");
                retries += 1;
                assert!(retries <= 3, "frame {frame} discarded {retries} times");
                // Past the harness's capture, so that the log says so.
                let _ = writeln!(
                    std::io::stderr(),
                    "{}: frame {frame} discarded {:?} after its submit; submitted again as a keyframe",
                    module_path!(),
                    submitted.elapsed()
                );
                keyframe = true;
                submitted = Instant::now();
                encoder.encode(&picture, keyframe, unit(frame)).unwrap();
                continue;
            }
            assert!(Instant::now() < deadline, "no output for frame {frame}");
            // A discard wakes nothing: look again shortly.
            waiter
                .wait(deadline.min(Instant::now() + Duration::from_millis(10)))
                .unwrap();
        };
        let mut ranges = Vec::new();
        let parsed = AccessUnit::parse(&unit.bytes, &mut ranges).unwrap();
        assert_eq!(parsed.keyframe(VideoCodec::H264), keyframe, "frame {frame}");
        assert_eq!(unit.format.keyframe, keyframe, "frame {frame}");
        assert_eq!(unit.format.duplicate, frame > 0, "frame {frame}");
        assert_eq!((unit.format.width, unit.format.height), (640, 360));
        if keyframe {
            let mut sets = ParameterSets::new(VideoCodec::H264);
            sets.observe(&parsed).unwrap();
            assert!(sets.complete() && sets.carried(&parsed), "frame {frame}");
            // The SPS rewriter reads this session's SPS whole, whatever it
            // says of reordering.
            assert!(
                !matches!(sets.sps_reorder(), None | Some(SpsReorder::Unread)),
                "frame {frame}: {:?}",
                sets.sps_reorder()
            );
        }
    }
    assert_eq!(encoder.pending(), 0);
}
