//! `RemoteBackend` over an in-memory pipe to the helper's own worker loop
//! (`server::work`) on a synthetic display.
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

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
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

mod pushes;
