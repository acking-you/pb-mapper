//! The Android platform against a phone played by threads: a screen-share
//! service that answers the capture bridge as the app's does, and an
//! accessibility service whose input queue the test reads.

use super::{
    input::{AndroidInput, SCROLL_IDLE},
    video::{AndroidVideo, sizes},
    *,
};
use crate::{
    Backend, Button, DesktopContext, EncodedFrame, FailureKind, Input, Key, VideoCodec,
    VideoLimits, VideoRate, Waker,
    codec::pipeline::LIVENESS_INTERVAL,
    failure_kind, missing_permission,
    modes::Journal,
    native::PlatformBackend,
    platform::{VideoSource, Waiter, Wake},
};
use parking_lot::Mutex;
use pb_mapper_android_bridge::{
    capture::{
        CaptureError, CaptureErrorKind, CaptureInfo, Command, EncoderInfo, Open, Opened, Submit,
    },
    input::{InputInfo, Op, Pulled, Touch, TouchPhase},
    keycodes::global,
};
use std::{
    thread::JoinHandle,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
/// An encoder's parameter sets, a keyframe and a later picture, as Annex B.
const SETS: [u8; 16] = [
    0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80,
];
const IDR: [u8; 6] = [0, 0, 0, 1, 0x65, 0x88];
const LATER: [u8; 6] = [0, 0, 0, 1, 0x41, 0x9a];
const JPEG: [u8; 4] = [0xff, 0xd8, 0xff, 0xd9];

/// How the played encoder behaves, and what it was asked.
#[derive(Default)]
struct Script {
    /// Sizes it refuses.
    refuses: Vec<(u32, u32)>,
    /// Submits whose units it drops.
    drops: usize,
    /// A keyframe asked of a submit it dropped is made of the next one.
    keeps_request: bool,
    /// It keeps each unit back until the next submit.
    keeps_back: bool,
    opens: Vec<Open>,
    submits: Vec<Submit>,
    rates: Vec<u32>,
    pauses: Vec<bool>,
    stills: Vec<Still>,
}

/// A phone: its two services' bridges, and the thread that plays the
/// screen-share service.
struct Phone {
    capture: Arc<Capture>,
    input: Arc<InputQueue>,
    share: u64,
    accessibility: u64,
    script: Arc<Mutex<Script>>,
    service: Option<JoinHandle<()>>,
}

fn geometry(width: u32, height: u32) -> DisplayGeometry {
    DisplayGeometry {
        width,
        height,
        rotation: 0,
        density_dpi: 320,
        refresh_mhz: 60_000,
    }
}

fn encoder() -> EncoderInfo {
    EncoderInfo {
        hardware: true,
        max_long: 4096,
        max_short: 2304,
        alignment: 2,
    }
}

impl Phone {
    /// A 1080 x 2400 phone at a density of 2 on Android 14, sharing its
    /// screen with the accessibility service on.
    fn new(script: Script) -> Self {
        let capture = Arc::new(Capture::default());
        let input = Arc::new(InputQueue::default());
        let share = capture.attach(CaptureInfo {
            sdk: 34,
            display: geometry(1080, 2400),
            h264: Some(encoder()),
            h265: None,
        });
        let accessibility = input.attach(InputInfo {
            sdk: 34,
            double_tap_ms: 300,
            double_tap_slop: 200,
        });
        input.take_interrupted();
        let script = Arc::new(Mutex::new(script));
        let service = std::thread::spawn({
            let (capture, script) = (Arc::clone(&capture), Arc::clone(&script));
            move || share_service(&capture, share, &script)
        });
        Self {
            capture,
            input,
            share,
            accessibility,
            script,
            service: Some(service),
        }
    }

    fn grant(&self) -> Arc<Grant> {
        Arc::new(Grant {
            capture: Arc::clone(&self.capture),
            input: Arc::clone(&self.input),
            session: self.share,
        })
    }

    fn display(&self) -> Display {
        display_of(self.capture.display().unwrap())
    }

    /// The display composes a picture.
    fn frame(&self) {
        self.capture.frame(self.share);
    }

    /// The ops queued for the accessibility service so far.
    fn played(&self) -> Vec<Op> {
        let mut ops = Vec::new();
        while let Pulled::Op(op) = self.input.next(self.accessibility, Duration::ZERO) {
            ops.push(op);
        }
        ops
    }

    /// Wait until the played service has seen `submits` submits.
    fn submitted(&self, submits: usize) {
        let deadline = Instant::now() + WAIT;
        while self.script.lock().submits.len() < submits {
            assert!(Instant::now() < deadline, "the service saw too few submits");
            std::thread::yield_now();
        }
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        self.capture.detach(self.share);
        if let Some(service) = self.service.take() {
            let _ = service.join();
        }
    }
}

/// The screen-share service: an encoder that answers each submit with a
/// unit carrying its sample time, a keyframe when asked, after its
/// parameter sets.
fn share_service(capture: &Capture, session: u64, script: &Mutex<Script>) {
    let (mut epoch, mut configured, mut owed) = (0, false, false);
    let mut kept_back: Option<Submit> = None;
    loop {
        let command = capture.next(session, WAIT);
        let mut script = script.lock();
        match command {
            Command::Detached => return,
            Command::Idle | Command::Close => {}
            Command::Open(open) => {
                script.opens.push(open);
                if script.refuses.contains(&(open.width, open.height)) {
                    let refused = CaptureError::new(CaptureErrorKind::Size, "size not supported");
                    capture.opened(session, open.epoch, Err(refused));
                    continue;
                }
                (epoch, configured, kept_back, owed) = (open.epoch, false, None, false);
                let opened = Opened {
                    encoder: "c2.test.avc.encoder".into(),
                    hardware: true,
                };
                capture.opened(session, open.epoch, Ok(opened));
                // The display draws into the newly attached surface.
                capture.frame(session);
            }
            Command::Rate(bitrate) => script.rates.push(bitrate),
            Command::Pause(paused) => script.pauses.push(paused),
            Command::Submit(submit) => {
                script.submits.push(submit);
                if script.drops > 0 {
                    script.drops -= 1;
                    owed |= submit.keyframe && script.keeps_request;
                    continue;
                }
                let submit = Submit {
                    keyframe: submit.keyframe || std::mem::take(&mut owed),
                    ..submit
                };
                if !std::mem::replace(&mut configured, true) {
                    capture.unit(session, epoch, &SETS, 0, true);
                }
                let out = match script.keeps_back {
                    true => kept_back.replace(submit),
                    false => Some(submit),
                };
                if let Some(out) = out {
                    let bytes = if out.keyframe { &IDR } else { &LATER };
                    capture.unit(session, epoch, bytes, out.pts_us, false);
                }
            }
            Command::Still(request) => {
                script.stills.push(request.still);
                capture.still_done(session, request.id, Ok(JPEG.to_vec()));
            }
        }
    }
}

fn limits() -> VideoLimits {
    VideoLimits {
        max_width: 1920,
        max_height: 1080,
        max_fps: 60,
    }
}

fn rate() -> VideoRate {
    VideoRate {
        bitrate: 4_000_000,
        pace_fps: 60,
    }
}

/// A wake a test waits on, as thread C waits on its own.
fn wake() -> (Waker, Waiter) {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    (Waker(wake), waiter)
}

/// The next unit `backend` drains, waiting for the service to make it.
fn drained(backend: &mut impl Backend, context: &DesktopContext, waiter: &Waiter) -> EncodedFrame {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(frame) = backend.drain_video(context, Duration::ZERO).unwrap() {
            return frame;
        }
        assert!(waiter.wait(deadline).unwrap(), "no unit came");
    }
}

/// The phone's screen as a session's video: a keyframe with its parameter
/// sets first, nothing while the screen stands still, the next picture as
/// it is composed, the bitrate live, a rotation as a new display at its own
/// size, and the end of the owner's consent as `ConsentRevoked`.
#[test]
fn a_phone_is_captured_through_its_screen_share() {
    let phone = Phone::new(Script::default());
    let mut backend =
        PlatformBackend::<Android>::open(phone.grant(), &phone.display(), Journal::default())
            .unwrap();
    let (waker, waiter) = wake();
    backend.bind(waker);
    let described = backend.describe(false).unwrap();
    assert_eq!(described.caps.os, Some(HostOs::Android));
    assert_eq!(described.caps.cursor, CursorMode::None);
    assert!(described.caps.hires_wheel && described.caps.lock);
    assert!(!described.caps.physical_keys && !described.caps.display_modes);

    backend.configure_video(limits(), 60).unwrap();
    let context = backend.context().unwrap();
    assert_eq!(
        (context.display.width, context.display.height),
        (1080, 2400)
    );
    let capture = |backend: &mut PlatformBackend<Android>,
                   context: &DesktopContext,
                   keyframe: bool,
                   rate: VideoRate| {
        let deadline = Instant::now() + WAIT;
        // The first picture comes once the display drew into the surface.
        loop {
            let unit = backend
                .capture_video(context, VideoCodec::H264, keyframe, rate)
                .unwrap();
            assert!(unit.is_none(), "the service answers after the submit");
            if backend.submitted_video() {
                return;
            }
            assert!(waiter.wait(deadline).unwrap(), "no picture came");
        }
    };
    capture(&mut backend, &context, true, rate());
    assert!(backend.submitted_picture().is_some());
    let first = drained(&mut backend, &context, &waiter);
    // The portrait display inside 1920 x 1080, its aspect kept.
    assert_eq!((first.format.width, first.format.height), (486, 1080));
    assert!(first.format.keyframe && !first.format.duplicate);
    assert_eq!(first.bytes, [&SETS[..], &IDR[..]].concat());
    assert_eq!(phone.script.lock().opens[0].fps, 60);

    // A still screen inside the liveness interval submits nothing.
    assert!(
        backend
            .capture_video(&context, VideoCodec::H264, false, rate())
            .unwrap()
            .is_none()
    );
    assert!(!backend.submitted_video());
    assert_eq!(backend.pending_video(), 0);

    // The next picture, at another bitrate.
    phone.frame();
    let lower = VideoRate {
        bitrate: 2_000_000,
        ..rate()
    };
    capture(&mut backend, &context, false, lower);
    let second = drained(&mut backend, &context, &waiter);
    assert!(!second.format.keyframe && !second.format.duplicate);
    assert!(second.format.pts_us > first.format.pts_us);
    assert_eq!(second.bytes, LATER);
    assert_eq!(phone.script.lock().rates, [2_000_000]);

    // The phone turns: the old context is gone, and the new one is
    // encoded at its own size.
    phone.capture.geometry(phone.share, geometry(2400, 1080));
    assert!(
        backend
            .capture_video(&context, VideoCodec::H264, false, rate())
            .is_err()
    );
    let turned = backend.context().unwrap();
    assert_eq!((turned.display.width, turned.display.height), (2400, 1080));
    capture(&mut backend, &turned, true, rate());
    let landscape = drained(&mut backend, &turned, &waiter);
    assert_eq!(
        (landscape.format.width, landscape.format.height),
        (1920, 864)
    );
    assert!(landscape.format.keyframe);

    // One JPEG of the whole display, for a session without a decoder.
    assert_eq!(backend.capture().unwrap(), JPEG);
    assert_eq!(phone.script.lock().stills[0].crop, [0, 0, 2400, 1080]);

    // The owner stops sharing.
    phone.capture.detach(phone.share);
    let ended = backend.context().unwrap_err();
    assert_eq!(failure_kind(&ended), Some(FailureKind::ConsentRevoked));
}

/// The source of a phone's video, on the test's clock.
fn video(phone: &Phone) -> (AndroidVideo, Waiter) {
    let (waker, waiter) = wake();
    let video = AndroidVideo::open(
        &phone.grant(),
        &phone.display(),
        VideoCodec::H264,
        limits(),
        rate(),
        &waker,
    )
    .unwrap();
    (video, waiter)
}

/// Submit at `at`, once the display's first picture has come.
fn submit(video: &mut AndroidVideo, waiter: &Waiter, keyframe: bool, at: Instant) {
    let deadline = Instant::now() + WAIT;
    while !video.submit_at(keyframe, at).unwrap() {
        assert!(waiter.wait(deadline).unwrap(), "no picture came");
    }
}

/// The next unit `video` drains at `at`, waiting for the service.
fn unit(video: &mut AndroidVideo, waiter: &Waiter, at: Instant) -> EncodedFrame {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(frame) = video.drain_at(at).unwrap() {
            return frame;
        }
        assert!(waiter.wait(deadline).unwrap(), "no unit came");
    }
}

/// An encoder that keeps its newest unit back until the next one comes
/// would hold a still screen's last picture until the liveness repeat. The
/// picture is submitted once more two frames later, which pushes it out as
/// the viewer's first sight of it; the repeat's own unit, pushed out by the
/// liveness repeat, is a duplicate. A unit kept back while nothing is
/// submitted is no stall.
#[test]
fn a_unit_the_encoder_keeps_back_is_pushed_out_by_one_repeat() {
    let phone = Phone::new(Script {
        keeps_back: true,
        ..Script::default()
    });
    let (mut video, waiter) = video(&phone);
    let start = Instant::now();
    let after = |ms| start + Duration::from_millis(ms);
    submit(&mut video, &waiter, true, start);
    phone.submitted(1);
    assert!(video.drain_at(start).unwrap().is_none());
    assert_eq!(video.pending(), 1);

    // Two periods at 60 fps: not before, and once.
    assert!(!video.submit_at(false, after(20)).unwrap());
    let nudge = video.idle_until(None).unwrap();
    assert!(nudge > after(30) && nudge < after(40));
    assert!(video.submit_at(false, after(40)).unwrap());
    let first = unit(&mut video, &waiter, after(40));
    assert!(first.format.keyframe && !first.format.duplicate);
    assert!(!video.submit_at(false, after(120)).unwrap());
    assert_eq!(video.idle_until(None), Some(after(40) + LIVENESS_INTERVAL));

    // The liveness repeat pushes the first repeat out: the same picture.
    assert!(video.submit_at(false, after(300)).unwrap());
    let repeat = unit(&mut video, &waiter, after(300));
    assert!(repeat.format.duplicate && !repeat.format.keyframe);
    assert_eq!(video.pending(), 1);
    assert!(video.drain_at(after(60_000)).unwrap().is_none());
}

/// A unit that never comes back was dropped: the next one shows it, a
/// keyframe that went with it is asked for again, and a picture only the
/// dropped unit carried is new when a repeat carries it out. An encoder
/// that took a later unit and gives nothing for two seconds is stuck.
#[test]
fn dropped_units_are_seen_and_an_encoder_that_gives_nothing_is_stuck() {
    let phone = Phone::new(Script {
        drops: 1,
        ..Script::default()
    });
    let (mut video, waiter) = video(&phone);
    let start = Instant::now();
    let after = |ms| start + Duration::from_millis(ms);
    // The keyframe's unit is dropped; the liveness repeat's comes out. The
    // service takes the first before the second is given, or the two would
    // be one submit to it.
    submit(&mut video, &waiter, true, start);
    phone.submitted(1);
    assert!(video.submit_at(false, after(300)).unwrap());
    let carried = unit(&mut video, &waiter, after(300));
    assert!(
        !carried.format.duplicate,
        "the viewer never had the picture"
    );
    assert_eq!(video.pending(), 0);
    // The keyframe is asked for again with the next picture.
    phone.frame();
    assert!(video.submit_at(false, after(320)).unwrap());
    phone.submitted(3);
    assert!(phone.script.lock().submits[2].keyframe);
    assert!(unit(&mut video, &waiter, after(320)).format.keyframe);

    // Now it gives nothing more.
    phone.script.lock().drops = usize::MAX;
    phone.frame();
    assert!(video.submit_at(false, after(400)).unwrap());
    assert!(video.drain_at(after(5_000)).unwrap().is_none());
    assert!(video.submit_at(false, after(700)).unwrap());
    assert!(video.drain_at(after(2_600)).unwrap().is_none());
    // An H.264 encoder's failure carries no kind: thread C builds another.
    let stuck = video.drain_at(after(2_800)).err().unwrap();
    assert_eq!(failure_kind(&stuck), None);
}

/// A unit that comes out long after its submit, with nothing submitted
/// since that it could have waited for, is no newly captured picture: it is
/// discarded, and the next picture is a keyframe.
#[test]
fn a_unit_that_comes_out_late_is_discarded_for_a_keyframe() {
    let phone = Phone::new(Script::default());
    let (mut video, waiter) = video(&phone);
    let start = Instant::now();
    let after = |ms| start + Duration::from_millis(ms);
    submit(&mut video, &waiter, true, start);
    assert!(unit(&mut video, &waiter, after(10)).format.keyframe);
    phone.frame();
    assert!(video.submit_at(false, after(20)).unwrap());
    // Collected 300 ms after its submit.
    let deadline = Instant::now() + WAIT;
    while video.pending() > 0 {
        assert!(video.drain_at(after(320)).unwrap().is_none());
        if video.pending() > 0 {
            assert!(waiter.wait(deadline).unwrap(), "no unit came");
        }
    }
    phone.frame();
    assert!(video.submit_at(false, after(340)).unwrap());
    phone.submitted(3);
    assert!(phone.script.lock().submits[2].keyframe);
    assert!(unit(&mut video, &waiter, after(350)).format.keyframe);
}

/// An encoder that dropped a keyframe's unit and made the next unit the
/// keyframe has answered the request: it is not asked again.
#[test]
fn a_keyframe_that_comes_one_unit_late_is_not_asked_for_again() {
    let phone = Phone::new(Script {
        drops: 1,
        keeps_request: true,
        ..Script::default()
    });
    let (mut video, waiter) = video(&phone);
    let start = Instant::now();
    let after = |ms| start + Duration::from_millis(ms);
    submit(&mut video, &waiter, true, start);
    phone.submitted(1);
    assert!(video.submit_at(false, after(300)).unwrap());
    let carried = unit(&mut video, &waiter, after(300));
    assert!(carried.format.keyframe && !carried.format.duplicate);
    phone.frame();
    assert!(video.submit_at(false, after(320)).unwrap());
    phone.submitted(3);
    assert!(!phone.script.lock().submits[2].keyframe);
}

/// The encoded size is the display inside the viewer's limits and the
/// encoder's largest picture, its sides multiples of what the encoder
/// takes; an encoder that refuses it is asked for smaller ones in turn.
#[test]
fn the_encoded_size_fits_the_limits_and_the_encoder() {
    let all = |display, limits, encoder| sizes(display, limits, encoder).collect::<Vec<_>>();
    let native = VideoLimits {
        max_width: 3840,
        max_height: 2160,
        max_fps: 60,
    };
    assert_eq!(
        all((1080, 2400), native, encoder()),
        [(972, 2160), (864, 1920), (576, 1280)]
    );
    // Landscape, a coarser alignment, and an encoder smaller than the limits.
    let small = EncoderInfo {
        max_long: 1920,
        max_short: 1088,
        alignment: 16,
        ..encoder()
    };
    assert_eq!(all((2400, 1080), native, small), [(1920, 864), (1280, 576)]);
    // A phone that said nothing of its encoder's size is asked for the
    // limits' own.
    let unknown = EncoderInfo {
        max_long: 0,
        max_short: 0,
        alignment: 0,
        ..encoder()
    };
    assert_eq!(all((1080, 2400), limits(), unknown), [(486, 1080)]);

    let phone = Phone::new(Script {
        refuses: vec![(486, 1080)],
        ..Script::default()
    });
    let refused = AndroidVideo::open(
        &phone.grant(),
        &phone.display(),
        VideoCodec::H264,
        limits(),
        rate(),
        &wake().0,
    )
    .err()
    .unwrap();
    // The one size the limits leave was asked for, and no other.
    assert_eq!(failure_kind(&refused), None);
    assert_eq!(phone.script.lock().opens.len(), 1);
    // With room below it the next size is taken.
    phone.script.lock().refuses = vec![(972, 2160)];
    let (waker, _waiter) = wake();
    let opened = AndroidVideo::open(
        &phone.grant(),
        &phone.display(),
        VideoCodec::H264,
        native,
        rate(),
        &waker,
    );
    assert!(opened.is_ok());
    let asked: Vec<_> = phone.script.lock().opens[1..]
        .iter()
        .map(|open| (open.width, open.height))
        .collect();
    assert_eq!(asked, [(972, 2160), (864, 1920)]);
}

fn injector(phone: &Phone) -> AndroidInput {
    AndroidInput::new(Arc::clone(&phone.input), Arc::clone(&phone.capture))
}

fn touch(phase: TouchPhase, x: f32, y: f32, duration_ms: u32) -> Op {
    Op::Touch(Touch::new(phase, [x, y], duration_ms))
}

/// Moves that waited for the service together: one piece along `points`.
fn moves(points: &[[f32; 2]], duration_ms: u32) -> Op {
    let mut piece = Touch::new(TouchPhase::Move, points[0], duration_ms);
    for point in &points[1..] {
        assert!(piece.points.push(*point));
    }
    Op::Touch(piece)
}

/// The left button is the finger: a press lands it, moves while it is held
/// continue the stroke at the controller's pace, and the release lifts it.
/// A pointer that moves with no button down touches nothing; the right
/// button is Back and the middle one Home.
#[test]
fn the_left_button_is_a_finger_and_the_others_are_back_and_home() {
    let phone = Phone::new(Script::default());
    let mut input = injector(&phone);
    let start = Instant::now();
    let after = |ms| start + Duration::from_millis(ms);
    input.pointer_at(100, 200, start).unwrap();
    assert!(phone.played().is_empty());

    input.button_at(Button::Left, true, start).unwrap();
    input.pointer_at(110, 260, after(8)).unwrap();
    // A controller that paused does not make the next piece crawl.
    input.pointer_at(5000, -40, after(500)).unwrap();
    input.button_at(Button::Left, false, after(508)).unwrap();
    assert_eq!(
        phone.played(),
        [
            touch(TouchPhase::Down, 100.0, 200.0, 1),
            // The service took neither move yet, so they are one piece: 8 ms
            // and the 24 ms a piece plays at most. The second is clamped
            // onto the display.
            moves(&[[110.0, 260.0], [1079.0, 0.0]], 32),
            touch(TouchPhase::Up, 1079.0, 0.0, 8),
        ]
    );

    input.button_at(Button::Right, true, start).unwrap();
    input.button_at(Button::Right, false, start).unwrap();
    input.button_at(Button::Middle, true, start).unwrap();
    input.button_at(Button::Middle, false, start).unwrap();
    assert_eq!(
        phone.played(),
        [Op::Global(global::BACK), Op::Global(global::HOME)]
    );

    // Someone touched the screen: Android cancelled the stroke, and the
    // finger counts as lifted until the next press.
    input.button_at(Button::Left, true, start).unwrap();
    phone.played();
    phone.input.interrupted(phone.accessibility);
    input.pointer_at(300, 300, after(8)).unwrap();
    input.button_at(Button::Left, false, after(16)).unwrap();
    assert!(phone.played().is_empty());
}

/// A scroll is a finger that drags the page: it lands at the pointer,
/// travels against the scroll by Android's distance for a notch, goes on
/// while the scrolling does, and lifts once it has stopped, still. At the
/// far side of the screen it rests, lifts and lands again, and a pointer at
/// the screen's edge still scrolls.
#[test]
fn a_scroll_is_a_finger_that_lifts_once_the_scrolling_stops() {
    let phone = Phone::new(Script::default());
    let mut input = injector(&phone);
    // In the past, so that a lift deferred from it is due at once.
    let start = Instant::now() - Duration::from_secs(10);
    let after = |ms| start + Duration::from_millis(ms);
    input.pointer_at(540, 1200, start).unwrap();

    // One notch down: 64 dp at a density of 2, the finger going up.
    input.scroll_at(0, 120, false, start).unwrap();
    // More before the finger lifted: the same stroke goes on.
    input.scroll_at(0, 60, false, after(16)).unwrap();
    assert_eq!(
        phone.played(),
        [
            touch(TouchPhase::Down, 540.0, 1200.0, 1),
            moves(&[[540.0, 1072.0], [540.0, 1008.0]], 17),
            // The scrolling stopped: the lift, due since `SCROLL_IDLE`.
            touch(TouchPhase::Up, 540.0, 1008.0, 1),
        ]
    );
    assert!(after(16) + SCROLL_IDLE < Instant::now());

    // Its lift was handed over: the next scroll is a new finger. A
    // trackpad's travel is 100 dp a notch, and goes sideways too.
    input.scroll_at(-120, 0, true, after(400)).unwrap();
    assert_eq!(
        phone.played()[..2],
        [
            touch(TouchPhase::Down, 540.0, 1200.0, 1),
            touch(TouchPhase::Move, 740.0, 1200.0, 1),
        ]
    );

    // Further than the screen is long: the finger rests at the far side,
    // lifts and lands at the pointer again.
    input.scroll_at(0, 12_000, false, after(800)).unwrap();
    let pieces = phone.played();
    let lifts = pieces
        .iter()
        .filter(|op| matches!(op, Op::Touch(touch) if touch.phase == TouchPhase::Up && touch.duration_ms == 60))
        .count();
    assert!(lifts >= 3, "{pieces:?}");
    let travelled: f32 = pieces
        .windows(2)
        .filter_map(|pair| match pair {
            [Op::Touch(from), Op::Touch(to)] if to.phase == TouchPhase::Move => {
                Some(from.points.last()[1] - to.points.last()[1])
            }
            _ => None,
        })
        .sum();
    assert!((travelled - 12_800.0).abs() < 2.0, "{travelled}");
    for op in &pieces {
        let Op::Touch(touch) = op else { continue };
        let y = touch.points.last()[1];
        assert!((240.0..=2160.0).contains(&y), "{y} is outside the box");
    }

    // At the top edge the finger lands low enough to drag the page down.
    input.pointer_at(540, 0, after(2_000)).unwrap();
    input.scroll_at(0, 120, false, after(2_000)).unwrap();
    assert_eq!(
        phone.played()[..2],
        [
            touch(TouchPhase::Down, 540.0, 368.0, 1),
            touch(TouchPhase::Move, 540.0, 240.0, 1),
        ]
    );

    // A press takes the finger: the scroll's lifts first, after a rest.
    input.pointer_at(540, 1200, after(4_000)).unwrap();
    input
        .scroll_at(0, 120, false, Instant::now() + WAIT)
        .unwrap();
    phone.played();
    input.button_at(Button::Left, true, Instant::now()).unwrap();
    assert_eq!(
        phone.played(),
        [
            touch(TouchPhase::Up, 540.0, 1072.0, 60),
            touch(TouchPhase::Down, 540.0, 1200.0, 1),
        ]
    );
    // The finger is the button's now: a scroll waits for its release.
    input.scroll_at(0, 120, false, Instant::now()).unwrap();
    assert!(phone.played().is_empty());
}

/// Keys, text, the lock and what the phone says of double taps go through
/// the same backend every platform's do; without the accessibility service
/// the phone is watched, not controlled.
#[test]
fn keys_text_and_the_lock_go_to_the_accessibility_service() {
    let phone = Phone::new(Script::default());
    let mut backend =
        PlatformBackend::<Android>::open(phone.grant(), &phone.display(), Journal::default())
            .unwrap();
    let context = backend.context().unwrap();
    let key = |key, down| Input::Key { key, down };
    for event in [
        key(Key::Control, true),
        key(Key::C, true),
        key(Key::C, false),
        key(Key::Control, false),
        key(Key::Escape, true),
        key(Key::Escape, false),
        Input::Text {
            text: "héllo\n".into(),
        },
        Input::Lock {},
    ] {
        backend.input_in_context(&context, &event).unwrap();
    }
    assert_eq!(
        phone.played(),
        [
            Op::Key {
                code: 31,
                meta: 0x3000,
                down: true
            },
            Op::Key {
                code: 31,
                meta: 0x3000,
                down: false
            },
            Op::Global(global::BACK),
            Op::Text("héllo".into()),
            // The line break is one Enter, tapped.
            Op::Key {
                code: 66,
                meta: 0,
                down: true
            },
            Op::Key {
                code: 66,
                meta: 0,
                down: false
            },
            Op::Global(global::LOCK_SCREEN),
        ]
    );
    let guard = backend.double_click_guard().unwrap();
    assert_eq!((guard.time_ms, guard.half_box), (300, (200, 200)));

    // A key held when control ends is released, as on every platform.
    backend
        .input_in_context(&context, &key(Key::A, true))
        .unwrap();
    assert!(matches!(phone.played()[..], [Op::Key { down: true, .. }]));
    backend.release();
    assert!(matches!(
        phone.played()[..],
        [Op::Key {
            code: 29,
            down: false,
            ..
        }]
    ));

    // What the service has not played when control ends is never played:
    // a press and text still waiting are dropped, and the finger, which may
    // have landed, is lifted where it is.
    for event in [
        Input::Move { x: 10, y: 10 },
        Input::Button {
            button: Button::Left,
            down: true,
            drag_start: false,
        },
        Input::Text {
            text: "late".into(),
        },
    ] {
        backend.input_in_context(&context, &event).unwrap();
    }
    backend.release();
    assert_eq!(phone.played(), [Op::Touch(Touch::cancel())]);

    phone.input.detach(phone.accessibility);
    let refused = backend
        .input_in_context(&context, &Input::Move { x: 1, y: 1 })
        .and_then(|()| backend.input_in_context(&context, &key(Key::A, true)))
        .unwrap_err();
    assert_eq!(missing_permission(&refused), Some(Permission::Input));
    assert!(!backend.describe(false).unwrap().caps.lock);
}

/// The process's own bridge, which only this test touches: a phone hosts
/// from Android 11, says whether its screen is shared and its accessibility
/// service on, lists the display it shares, and a host starts only once
/// the owner agreed to share.
#[test]
fn a_host_starts_only_on_a_screen_the_owner_shares() {
    use std::task::{Context, Poll, Waker as TaskWaker};
    let acquire = || {
        let acquiring = std::pin::pin!(Android::acquire(&DisplaySelection::Primary));
        match acquiring.poll(&mut Context::from_waker(TaskWaker::noop())) {
            Poll::Ready(acquired) => acquired,
            Poll::Pending => panic!("a host cannot wait on Android's dialog"),
        }
    };
    let support = Android::support();
    assert!(support.host && support.reason.is_none());
    assert_eq!(support.os, Some(HostOs::Android));
    let permissions = support.permissions.unwrap();
    assert!(!permissions.screen_capture && !permissions.input);
    assert!(Android::displays().unwrap().is_empty());
    let unshared = acquire().err().unwrap();
    assert_eq!(
        missing_permission(&unshared),
        Some(Permission::ScreenCapture)
    );
    assert!(!AndroidVideo::encodes(
        &display_of(geometry(1, 1)),
        VideoCodec::H264
    ));

    let bridge = pb_mapper_android_bridge::shared();
    let session = bridge.capture.attach(CaptureInfo {
        sdk: 34,
        display: geometry(1080, 2400),
        h264: Some(encoder()),
        h265: Some(EncoderInfo {
            hardware: false,
            ..encoder()
        }),
    });
    let accessibility = bridge.input.attach(InputInfo::default());
    assert!(Android::request(Permission::ScreenCapture) && Android::request(Permission::Input));
    assert_eq!(Android::displays().unwrap()[0].name, "android:0");
    let (grant, display) = acquire().unwrap();
    assert_eq!((display.width, display.height), (1080, 2400));
    // The host claimed the session: it stays until the host lets go.
    assert_eq!(bridge.capture.next(session, Duration::ZERO), Command::Idle);
    // H.265 only from a hardware encoder.
    assert!(AndroidVideo::encodes(&display, VideoCodec::H264));
    assert!(!AndroidVideo::encodes(&display, VideoCodec::H265));
    assert!(Android::open(&grant, &display).is_ok());
    // A host that starts again takes the same consent anew.
    assert_eq!(acquire().unwrap().0.session, grant.session);

    bridge.capture.release();
    bridge.input.detach(accessibility);
    assert_eq!(
        bridge.capture.next(session, Duration::ZERO),
        Command::Detached
    );
    assert!(Android::open(&grant, &display).is_err());
}

/// The whole host on the phone's backend, over a real relay and TLS: a
/// viewer is sent the phone's video as H.264, is told it controls an
/// Android host with no pointer of its own, and its tap, in the display's
/// pixels, is played by the accessibility service as a finger. When the
/// owner stops sharing, the viewer's session ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_watches_and_works_the_phone_over_a_relay() {
    use crate::{
        Host, HostOptions, ViewerState,
        test_util::{Presenting, until},
    };
    use pb_mapper_client::sdk::Client;

    let phone = Phone::new(Script::default());
    let relay = pb_mapper_testkit::Relay::start("desktop-android").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let mut options = HostOptions::new("desktop:phone");
    options.allow_direct = false;
    options.allow_control = true;
    let (grant, display) = (phone.grant(), phone.display());
    let host = Host::builder(options)
        .backend(move || {
            PlatformBackend::<Android>::open(Arc::clone(&grant), &display, Journal::default())
        })
        .start(&client)
        .await
        .unwrap();
    let viewing = Presenting::connect(&client, &host).await;
    let status = viewing.control().await;
    assert_eq!(status.host_os, Some(HostOs::Android));
    assert_eq!(
        status.display.as_ref().map(|d| (d.width, d.height)),
        Some((1080, 2400))
    );
    assert_eq!(
        status.video.map(|video| video.codec),
        Some(VideoCodec::H264)
    );
    assert!(status.capabilities.iter().any(|c| c == "wheel_hires"));

    let tap = |down| Input::Button {
        button: Button::Left,
        down,
        drag_start: false,
    };
    viewing
        .viewer
        .input(
            status.generation,
            &[Input::Move { x: 540, y: 1200 }, tap(true), tap(false)],
        )
        .unwrap();
    let mut played = Vec::new();
    until(|| {
        played.extend(phone.played());
        played.len() >= 2
    })
    .await;
    assert_eq!(played[0], touch(TouchPhase::Down, 540.0, 1200.0, 1));
    assert!(matches!(&played[1], Op::Touch(up) if up.phase == TouchPhase::Up));

    // The owner stops sharing on the phone.
    phone.capture.detach(phone.share);
    viewing
        .until(|status| status.state != ViewerState::Streaming)
        .await;
    viewing.stop().await;
    host.stop().await.unwrap();
}
