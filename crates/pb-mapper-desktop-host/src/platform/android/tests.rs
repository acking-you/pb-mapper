//! The Android platform against a phone played by threads: a screen-share
//! service that answers the capture bridge as the app's does, and an
//! accessibility service whose input queue the test reads.

use super::{video::AndroidVideo, *};
use crate::{
    Backend, Button, EncodedFrame, Input, Key, VideoCodec, VideoLimits, VideoRate, Waker,
    codec::pipeline::LIVENESS_INTERVAL,
    missing_permission,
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

fn touch(phase: TouchPhase, x: f32, y: f32, duration_ms: u32) -> Op {
    Op::Touch(Touch::new(phase, [x, y], duration_ms))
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

    // A key held when control ends is released, as on every platform,
    // after the lift every end of control queues: nothing, on a phone with
    // no finger down.
    backend
        .input_in_context(&context, &key(Key::A, true))
        .unwrap();
    assert!(matches!(phone.played()[..], [Op::Key { down: true, .. }]));
    backend.release();
    assert!(matches!(
        phone.played()[..],
        [
            Op::Touch(_),
            Op::Key {
                code: 29,
                down: false,
                ..
            }
        ]
    ));

    // What the service has not played when control ends is never played.
    // The finger has landed; its lift and the text typed after it still
    // wait, and are dropped: the finger is lifted where it is instead.
    let press = |down| Input::Button {
        button: Button::Left,
        down,
        drag_start: false,
    };
    backend
        .input_in_context(&context, &Input::Move { x: 10, y: 10 })
        .unwrap();
    backend.input_in_context(&context, &press(true)).unwrap();
    assert_eq!(phone.played(), [touch(TouchPhase::Down, 10.0, 10.0, 1)]);
    for event in [
        press(false),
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
    // The lifts queued as the session began are nothing to a phone with
    // no finger down.
    let mut played = Vec::new();
    until(|| {
        let lift = Op::Touch(Touch::cancel());
        played.extend(phone.played().into_iter().filter(|op| *op != lift));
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
