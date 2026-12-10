use super::*;
use crate::{
    Display, EncodedFrame, Input, InputEvent, VideoFormat, VideoRate,
    outgoing::HostUnit,
    shared::{Policy, Targets},
};
use parking_lot::Mutex;
use std::sync::atomic::AtomicU32;
use tokio_util::sync::CancellationToken;

const LIMITS: VideoLimits = VideoLimits {
    max_width: 1920,
    max_height: 1080,
    max_fps: 60,
};
const MOVE: Input = Input::Move { x: 3, y: 3 };

/// A clock the test sets.
struct Manual(Arc<Mutex<Instant>>);
impl Clock for Manual {
    fn now(&self) -> Instant {
        *self.0.lock()
    }
}

/// What the fake backend was asked to do.
#[derive(Default)]
struct Log {
    inputs: Vec<Input>,
    releases: u32,
    /// Desktop reads, by context checks and the injection boundary.
    contexts: u32,
}

#[derive(Clone)]
struct Fake {
    log: Arc<Mutex<Log>>,
    width: Arc<AtomicU32>,
}
impl Fake {
    fn new() -> Self {
        Self {
            log: Arc::default(),
            width: Arc::new(AtomicU32::new(10)),
        }
    }
}
impl Backend for Fake {
    fn display(&mut self) -> Result<Display> {
        self.log.lock().contexts += 1;
        Ok(Display {
            id: 1,
            name: "fake".into(),
            x: 0,
            y: 0,
            width: self.width.load(Ordering::SeqCst),
            height: 10,
        })
    }
    fn context(&mut self) -> Result<DesktopContext> {
        Ok(DesktopContext {
            display: self.display()?,
            generation: 1,
            desktop: crate::DesktopKind::Ordinary,
        })
    }
    /// Each unit comes out in the call that submits it.
    fn capture_video(
        &mut self,
        _: &DesktopContext,
        codec: VideoCodec,
        keyframe: bool,
        _: VideoRate,
    ) -> Result<Option<EncodedFrame>> {
        Ok(Some(EncodedFrame {
            format: VideoFormat {
                codec,
                width: 16,
                height: 10,
                keyframe,
                gop: u32::MAX,
                ..VideoFormat::default()
            },
            bytes: vec![1; 8],
        }))
    }
    fn input(&mut self, event: &Input) -> Result<()> {
        self.log.lock().inputs.push(event.clone());
        Ok(())
    }
    fn release(&mut self) {
        self.log.lock().releases += 1;
    }
}

fn session(allowed: bool) -> Arc<SessionShared> {
    Arc::new(SessionShared::new(
        Arc::new(Policy::new(allowed)),
        CancellationToken::new(),
        Targets::new(60, 4_000_000, 10),
    ))
}

fn config(admission: Option<Arc<dyn ControlAdmission>>) -> WorkerConfig {
    WorkerConfig {
        codec: VideoCodec::H264,
        limits: LIMITS,
        admission,
        cursor_shapes: false,
        display_switch: false,
    }
}

/// Thread C on a fake clock: each step runs one iteration at the chosen time,
/// and the test plays B-recv and B-send through `shared`.
struct Harness {
    shared: Arc<SessionShared>,
    engine: Engine<Fake, Manual>,
    now: Arc<Mutex<Instant>>,
    fake: Fake,
    sequence: u64,
    presented: (u64, u64),
}
impl Harness {
    fn new(allowed: bool, admission: Option<Arc<dyn ControlAdmission>>) -> Self {
        let now = Arc::new(Mutex::new(Instant::now()));
        let fake = Fake::new();
        let shared = session(allowed);
        let engine = Engine::start(
            &shared,
            fake.clone(),
            config(admission),
            Manual(now.clone()),
        )
        .unwrap();
        Self {
            shared,
            engine,
            now,
            fake,
            sequence: 0,
            presented: (0, 0),
        }
    }
    fn now(&self) -> Instant {
        *self.now.lock()
    }
    /// One iteration at the current time; returns its deadline.
    fn step(&mut self) -> Instant {
        match self.engine.iterate() {
            Step::Wait(deadline) => deadline,
            Step::Exit(exit) => panic!("thread C exited: {exit:?}"),
        }
    }
    /// Iterate at every deadline for `span`.
    fn run(&mut self, span: Duration) {
        let end = self.now() + span;
        let mut spins = 0;
        loop {
            let deadline = self.step();
            if deadline > end {
                *self.now.lock() = end;
                return;
            }
            let now = self.now();
            spins = if deadline > now { 0 } else { spins + 1 };
            assert!(spins < 1000, "thread C spins without waiting");
            *self.now.lock() = deadline.max(now);
        }
    }
    /// B-send writes everything queued.
    fn sent(&self) -> Vec<HostUnit> {
        std::iter::from_fn(|| self.shared.outgoing.pop()).collect()
    }
    /// The viewer presents the newest unit of the current generation.
    fn present(&mut self) {
        self.run(Duration::from_millis(50));
        let generation = self.state().record.generation;
        let unit = self
            .sent()
            .into_iter()
            .rev()
            .find(|unit| unit.generation == generation)
            .unwrap();
        let now = self.now();
        assert!(
            self.shared
                .auth
                .lock()
                .on_presented(generation, unit.frame_id, now)
        );
        self.presented = (generation, unit.frame_id);
    }
    fn send(&self, command: LaneCommand) {
        assert!(self.shared.lane.push(command));
    }
    fn input(&mut self, input: Input) {
        self.sequence += 1;
        self.send(LaneCommand::Input(InputEvent {
            generation: self.presented.0,
            frame_id: self.presented.1,
            sequence: self.sequence,
            input,
        }));
    }
    fn state(&self) -> EngineState {
        self.shared.state.borrow().clone()
    }
    fn inputs(&self) -> usize {
        self.fake.log.lock().inputs.len()
    }
}

mod control;
