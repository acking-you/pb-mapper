//! `RemoteBackend` over in-memory pipes: to scripted workers, which write
//! the records a test needs in the order it needs them, and to the helper's
//! own worker loop (`server::work`) on a synthetic display.
use super::*;
use crate::{
    native::PlatformBackend,
    oop::server::{self, NamedAdapter, ServeState},
    platform::{
        Platform,
        synthetic::{Probe, Synthetic},
    },
    scheduler::{Waiter, Wake},
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::io::DuplexStream;

/// What a scripted worker writes for one request: records, each with its
/// byte record when it has one.
type Script = Vec<(Record, Option<Vec<u8>>)>;

/// The answer `response`, with an empty byte record.
fn reply(response: Response) -> Script {
    vec![(Record::Reply(Box::new(response)), Some(vec![]))]
}

/// A unit of the desktop of `generation`, with the units its encoder still
/// holds, its bytes `marker`.
fn unit(generation: u64, pending: u32, marker: u8) -> (Record, Option<Vec<u8>>) {
    let unit = Record::Unit {
        generation,
        video: crate::VideoFormat {
            codec: VideoCodec::H264,
            width: 64,
            height: 64,
            ..crate::VideoFormat::default()
        },
        pending,
        collected_unix_us: None,
    };
    (unit, Some(vec![marker]))
}

/// A pointer push.
fn pointer(x: i32, y: i32) -> (Record, Option<Vec<u8>>) {
    let push = Record::Pointer {
        cursor: Some(CursorPosition {
            x,
            y,
            visible: true,
        }),
        shape_serial: None,
    };
    (push, None)
}

/// The host's end of an in-memory pipe whose worker writes what `script`
/// makes of each request, in order, until `Close`, or until the host stops
/// reading. A byte record is written as it is, however long.
fn scripted(
    script: impl Fn(&Request) -> Script + Send + 'static,
) -> (DuplexStream, std::thread::JoinHandle<()>) {
    let (pipe, mut worker) = tokio::io::duplex(1 << 16);
    let helper = std::thread::spawn(move || {
        runtime().block_on(async move {
            while let Ok(request) = ipc::read_json::<_, Request>(&mut worker).await {
                for (record, bytes) in script(&request) {
                    let mut written = ipc::write_json(&mut worker, &record).await;
                    if let (Ok(()), Some(bytes)) = (&written, bytes) {
                        written = ipc::write_bytes(&mut worker, &bytes, usize::MAX).await;
                    }
                    if written.is_err() {
                        return;
                    }
                }
                if matches!(request, Request::Close {}) {
                    return;
                }
            }
        });
    });
    (pipe, helper)
}

/// A `RemoteBackend` over an in-memory pipe whose worker answers each
/// request with `answer` and an empty image, until `Close`.
fn remote(
    answer: impl Fn(&Request) -> Response + Send + 'static,
) -> (RemoteBackend, std::thread::JoinHandle<()>) {
    pushing(move |request| reply(answer(request)))
}

/// A `RemoteBackend` over an in-memory pipe whose worker writes what
/// `script` makes of each request.
fn pushing(
    script: impl Fn(&Request) -> Script + Send + 'static,
) -> (RemoteBackend, std::thread::JoinHandle<()>) {
    let (pipe, helper) = scripted(script);
    let backend = RemoteBackend::new(runtime(), pipe, BackendCaps::default()).unwrap();
    (backend, helper)
}

/// [`remote`], started: its first request is `Start`.
fn started(
    answer: impl Fn(&Request) -> Response + Send + 'static,
) -> (RemoteBackend, std::thread::JoinHandle<()>) {
    let (pipe, helper) = scripted(move |request| reply(answer(request)));
    let backend = RemoteBackend::start(runtime(), pipe, 1, None, BackendCaps::default()).unwrap();
    (backend, helper)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn desktop() -> DesktopContext {
    DesktopContext {
        display: crate::Display {
            id: 1,
            name: "helper".into(),
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        },
        generation: 1,
        desktop: crate::DesktopKind::Ordinary,
    }
}

fn rate() -> crate::VideoRate {
    crate::VideoRate {
        bitrate: 4_000_000,
        pace_fps: 60,
    }
}

/// Thread C's wake, bound to `backend`, which turns the worker's pushes on;
/// the waiter it wakes.
fn bound(backend: &mut RemoteBackend) -> Waiter {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    backend.bind(Waker(wake));
    waiter
}

/// Wait on `waiter` until `done`, each wait ended by a wake within a
/// second: what this waits for is a push that wakes thread C, which would
/// otherwise see it only at its next deadline.
fn woken(waiter: &Waiter, mut done: impl FnMut() -> bool) {
    while !done() {
        assert!(
            waiter
                .wait(Instant::now() + Duration::from_secs(1))
                .unwrap(),
            "no wake"
        );
    }
}

/// A `RemoteBackend` started over an in-memory pipe to a worker that runs
/// the helper's loop (`server::work`) on a synthetic display on `probe`,
/// whose encoder pushes (`PUSH`) or is polled, on the GPU `adapter` names,
/// as the helper's worker runs it; `seen` is shown each request first.
pub(crate) fn synthetic<const PUSH: bool>(
    probe: &Probe,
    journal: std::path::PathBuf,
    adapter: fn(&crate::Display) -> Option<NamedAdapter>,
    mut seen: impl FnMut(&Request) + Send + 'static,
) -> (RemoteBackend, std::thread::JoinHandle<()>) {
    let (pipe, mut worker) = tokio::io::duplex(1 << 16);
    let worker_probe = probe.clone();
    let helper = std::thread::spawn(move || {
        runtime().block_on(async move {
            // The service reads the host's `Start`; the worker answers.
            let Request::Start { display_device, .. } = ipc::read_json(&mut worker).await.unwrap()
            else {
                panic!("expected Start");
            };
            let (requests, calls) = std::sync::mpsc::sync_channel(4);
            let (out, mut outgoing) = tokio::sync::mpsc::channel(16);
            let wake = Wake::new();
            let stop = Arc::new(AtomicBool::new(false));
            let (woken, stopped) = (wake.clone(), stop.clone());
            let capture = std::thread::spawn(move || {
                let parts = Synthetic::<PUSH>::open(&worker_probe, &Probe::display()).unwrap();
                let mut backend = PlatformBackend::from_parts(
                    Arc::new(worker_probe),
                    parts,
                    crate::modes::Journal::in_dir(Some(journal)),
                );
                let waiter = Waiter::new(&woken).unwrap();
                backend.bind(Waker(woken));
                let mut state = ServeState::new(adapter);
                server::work(&mut backend, &mut state, &calls, &out, &waiter, &|| {
                    stopped.load(Ordering::Acquire)
                });
            });
            server::exchange(
                &mut worker,
                1,
                display_device,
                |request| {
                    seen(&request);
                    requests.try_send(request).map_err(error)?;
                    wake.notify();
                    Ok(())
                },
                &mut outgoing,
            )
            .await
            .unwrap();
            stop.store(true, Ordering::Release);
            wake.notify();
            drop(outgoing);
            capture.join().unwrap();
        });
    });
    let backend = RemoteBackend::start(
        runtime(),
        pipe,
        1,
        Some(Probe::display().name),
        BackendCaps::default(),
    )
    .unwrap();
    (backend, helper)
}

mod h265;
mod protocol;
mod pushes;
mod refusals;
