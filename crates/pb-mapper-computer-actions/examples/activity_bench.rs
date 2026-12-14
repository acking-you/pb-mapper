//! Run with `cargo run --release -p pb-mapper-computer-actions --example activity_bench`.
//! The workbench reads snapshots. Writers record tool calls and script progress.
//! No networking, JSON serialization or UI work is included.
use pb_mapper_computer_actions::{ActivityLog, Caller, Ledger, StepProgress, Submission, Tier};
use std::{
    hint::black_box,
    sync::{Arc, Barrier},
    time::Instant,
};

fn measure(name: &str, count: usize, run: impl FnOnce()) {
    let start = Instant::now();
    run();
    let nanos = start.elapsed().as_nanos() as f64 / count as f64;
    println!("case={name} operations={count} ns_per_operation={nanos:.1}");
}

fn main() {
    let log = Arc::new(ActivityLog::default());
    let caller = Caller::new();
    for _ in 0..64 {
        log.begin(caller, "screenshot").finish(None, None);
    }
    measure("tool", 400_000, || {
        for _ in 0..400_000 {
            log.begin(caller, "click").finish(None, None);
        }
    });
    measure("script", 120_000, || {
        for _ in 0..120_000 {
            let event = log.begin(caller, "run_steps");
            for step in 1..=8 {
                event.progress(step);
            }
            event.finish(None, None);
        }
    });
    measure("recent", 100_000, || {
        for _ in 0..100_000 {
            black_box(log.recent(caller));
        }
    });
    let ids = (0..128)
        .map(|i| format!("action-number-{i:024}"))
        .collect::<Vec<_>>();
    measure("receipt", 128 * 800, || {
        for _ in 0..800 {
            let ledger = Ledger::default();
            for id in &ids {
                let Ok(Submission::New(mut pending)) = ledger.begin(caller, Some(id)) else {
                    panic!("a fresh action should be admitted");
                };
                for completed in 1..=8 {
                    pending.progress(StepProgress {
                        total: 8,
                        completed,
                        failed_step: None,
                        cause: None,
                    });
                }
                pending.accepted(Tier::Native);
                black_box(pending.finish());
                let _ = black_box(ledger.get(caller, id));
            }
        }
    });
    // Each writer reads once per hundred submissions.
    let barrier = Barrier::new(4);
    measure("four_writers", 200_000, || {
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let caller = Caller::new();
                    barrier.wait();
                    for n in 0..50_000 {
                        let event = log.begin(caller, "run_steps");
                        event.progress(1);
                        event.progress(2);
                        event.finish(None, None);
                        if n % 100 == 0 {
                            black_box(log.recent(caller));
                        }
                    }
                });
            }
        });
    });
}
