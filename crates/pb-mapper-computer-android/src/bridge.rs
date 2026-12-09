//! The in-process bridge between the GUI thread and the app's accessibility
//! service. It is pull-only, as the desktop video feeder's JNI is: the
//! service's worker thread asks for the next call and answers it, so Rust
//! holds no `JavaVM`, no global reference and no Android context, and never
//! calls into Java. One service session is attached at a time; a call made
//! while none is fails `permission_denied` with the steps that turn it on.

use crate::device::DeviceCall;
use pb_mapper_computer_proto::{Failure, FailureKind};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Calls queued for the service before a caller is told `busy`. The GUI
/// lane makes one at a time; this bounds any other caller.
const MAX_QUEUED: usize = 16;
/// The largest reply the service may give, its JSON and binary together: a
/// screenshot is bounded well below this by the host, and a tree by its node
/// budget.
pub const MAX_REPLY: usize = 64 * 1024 * 1024;
/// What `next` hands a session that is no longer attached: its worker stops.
pub const DETACHED: &str = r#"{"id":0,"op":"detached"}"#;

/// What a service's `next` gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pulled {
    /// A call's JSON: [`DeviceCall`] with its `id`, which `reply` echoes.
    Call(String),
    /// No call came within the wait.
    Idle,
    /// The session is not the attached one: it detached, or a newer one
    /// replaced it. Its worker stops.
    Detached,
}

/// A call's answer as the service gave it: an `Outcome`'s JSON, and the
/// binary data some replies carry (a screenshot's bytes).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Answer {
    pub json: Vec<u8>,
    pub binary: Vec<u8>,
}

type Waiter = SyncSender<Result<Answer, Failure>>;

struct Queued {
    id: u64,
    envelope: String,
    answer: Waiter,
}

#[derive(Default)]
struct State {
    /// The attached session, if any.
    session: Option<u64>,
    /// The last session number handed out.
    sessions: u64,
    /// The last call id handed out.
    calls: u64,
    /// Calls no worker has pulled yet; a later session may serve them.
    queue: VecDeque<Queued>,
    /// Calls the attached session pulled and has not answered.
    pulled: HashMap<u64, Waiter>,
}

/// The bridge one process shares between its computer-use host and its
/// accessibility service ([`shared`]); tests make their own.
#[derive(Default)]
pub struct Bridge {
    state: Mutex<State>,
    changed: Condvar,
}

static SHARED: LazyLock<Arc<Bridge>> = LazyLock::new(Arc::default);

/// The process's bridge: what the app's service attaches to and the host's
/// backend calls through.
pub fn shared() -> Arc<Bridge> {
    Arc::clone(&SHARED)
}

/// Why a GUI call fails while no service is attached, with what turns it on.
pub fn service_off() -> Failure {
    Failure::new(
        FailureKind::PermissionDenied,
        "the pb-mapper accessibility service is off: turn it on in Settings > Accessibility > pb-mapper (on Android 13 and later, first allow restricted settings in the app's App info)",
    )
}

fn restarted() -> Failure {
    Failure::failed("the accessibility service stopped before it answered")
}

impl Bridge {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays consistent across a panic: each change is one
        // field write or one map operation.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a service is attached now.
    pub fn attached(&self) -> bool {
        self.lock().session.is_some()
    }

    /// A service connected: its session, which replaces any other. Calls
    /// the other pulled fail; calls still queued wait for this one.
    pub fn attach(&self) -> u64 {
        let mut state = self.lock();
        state.sessions = state.sessions.wrapping_add(1).max(1);
        let session = state.sessions;
        state.session = Some(session);
        for (_, waiter) in state.pulled.drain() {
            let _ = waiter.try_send(Err(restarted()));
        }
        drop(state);
        self.changed.notify_all();
        session
    }

    /// The service of `session` went away: every call it had or would have
    /// had fails. Nothing when another session replaced it already.
    pub fn detach(&self, session: u64) {
        let mut state = self.lock();
        if state.session != Some(session) {
            return;
        }
        state.session = None;
        for (_, waiter) in state.pulled.drain() {
            let _ = waiter.try_send(Err(restarted()));
        }
        for queued in state.queue.drain(..) {
            let _ = queued.answer.try_send(Err(service_off()));
        }
        drop(state);
        self.changed.notify_all();
    }

    /// The next call for `session`, waiting up to `wait` for one.
    pub fn next(&self, session: u64, wait: Duration) -> Pulled {
        let deadline = Instant::now() + wait;
        let mut state = self.lock();
        loop {
            if state.session != Some(session) {
                return Pulled::Detached;
            }
            if let Some(Queued {
                id,
                envelope,
                answer,
            }) = state.queue.pop_front()
            {
                state.pulled.insert(id, answer);
                return Pulled::Call(envelope);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Pulled::Idle;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// `session`'s answer to call `id`; whether a caller still waited for
    /// it. A reply larger than [`MAX_REPLY`] fails the call instead.
    pub fn reply(&self, session: u64, id: u64, answer: Answer) -> bool {
        let mut state = self.lock();
        if state.session != Some(session) {
            return false;
        }
        let Some(waiter) = state.pulled.remove(&id) else {
            return false;
        };
        drop(state);
        let outcome = if answer.json.len().saturating_add(answer.binary.len()) > MAX_REPLY {
            Err(Failure::failed(
                "the accessibility service's reply is too large",
            ))
        } else {
            Ok(answer)
        };
        waiter.try_send(outcome).is_ok()
    }

    /// Ask the attached service to do `call`, waiting up to `wait` for its
    /// answer. A call that runs out of time may still happen.
    pub fn call(&self, call: &DeviceCall, wait: Duration) -> Result<Answer, Failure> {
        let (answer, answered) = sync_channel(1);
        let id = {
            let mut state = self.lock();
            if state.session.is_none() {
                return Err(service_off());
            }
            if state.queue.len() >= MAX_QUEUED {
                return Err(Failure::new(
                    FailureKind::Busy,
                    "the accessibility service has too many calls queued; try again",
                ));
            }
            state.calls = state.calls.wrapping_add(1);
            let id = state.calls;
            let envelope = envelope(id, call)?;
            state.queue.push_back(Queued {
                id,
                envelope,
                answer,
            });
            id
        };
        self.changed.notify_all();
        match answered.recv_timeout(wait) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Timeout) => {
                let mut state = self.lock();
                state.queue.retain(|queued| queued.id != id);
                state.pulled.remove(&id);
                Err(Failure::new(
                    FailureKind::Timeout,
                    format!(
                        "the accessibility service did not answer within {} s",
                        wait.as_secs()
                    ),
                ))
            }
            // Every path that drops a waiter answers it first.
            Err(RecvTimeoutError::Disconnected) => Err(restarted()),
        }
    }
}

/// `call` as the service reads it: its fields, its `op` and its `id`.
fn envelope(id: u64, call: &DeviceCall) -> Result<String, Failure> {
    let mut value = serde_json::to_value(call)
        .map_err(|e| Failure::failed(format!("the call does not encode: {e}")))?;
    let serde_json::Value::Object(fields) = &mut value else {
        return Err(Failure::failed("a call encodes as an object"));
    };
    fields.insert("id".into(), id.into());
    Ok(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn answer(json: &str) -> Answer {
        Answer {
            json: json.as_bytes().to_vec(),
            binary: Vec::new(),
        }
    }

    /// A service that answers every call with its `op`.
    fn echo(bridge: Arc<Bridge>, session: u64) -> thread::JoinHandle<usize> {
        thread::spawn(move || {
            let mut served = 0;
            loop {
                match bridge.next(session, Duration::from_secs(5)) {
                    Pulled::Call(envelope) => {
                        let call: serde_json::Value = serde_json::from_str(&envelope).unwrap();
                        let id = call["id"].as_u64().unwrap();
                        let reply = format!(r#"{{"ok":{{"route":{}}}}}"#, call["op"]);
                        assert!(bridge.reply(session, id, answer(&reply)));
                        served += 1;
                    }
                    Pulled::Idle => {}
                    Pulled::Detached => return served,
                }
            }
        })
    }

    #[test]
    fn calls_reach_the_attached_service_and_its_answers_come_back() {
        let bridge = Arc::new(Bridge::default());
        assert_eq!(
            bridge
                .call(&DeviceCall::Info, Duration::from_secs(1))
                .unwrap_err()
                .kind,
            FailureKind::PermissionDenied
        );
        let session = bridge.attach();
        let worker = echo(Arc::clone(&bridge), session);
        for _ in 0..3 {
            let answer = bridge
                .call(&DeviceCall::Windows, Duration::from_secs(5))
                .unwrap();
            assert_eq!(answer.json, br#"{"ok":{"route":"windows"}}"#);
        }
        bridge.detach(session);
        assert_eq!(worker.join().unwrap(), 3);
        assert!(!bridge.attached());
    }

    #[test]
    fn a_newer_session_replaces_the_old_one_and_fails_what_it_held() {
        let bridge = Arc::new(Bridge::default());
        let old = bridge.attach();
        let caller = thread::spawn({
            let bridge = Arc::clone(&bridge);
            move || bridge.call(&DeviceCall::Info, Duration::from_secs(5))
        });
        // The old session pulls the call and never answers it.
        let Pulled::Call(envelope) = bridge.next(old, Duration::from_secs(5)) else {
            panic!("the call was not queued");
        };
        assert!(envelope.contains(r#""op":"info""#) && envelope.contains(r#""id":1"#));
        let new = bridge.attach();
        assert_eq!(
            caller.join().unwrap().unwrap_err().kind,
            FailureKind::Failed
        );
        assert_eq!(bridge.next(old, Duration::ZERO), Pulled::Detached);
        assert!(!bridge.reply(old, 1, answer("{}")));
        // The old session's detach does not detach the new one.
        bridge.detach(old);
        assert!(bridge.attached());
        assert_eq!(bridge.next(new, Duration::ZERO), Pulled::Idle);
    }

    #[test]
    fn a_call_that_runs_out_of_time_is_withdrawn() {
        let bridge = Arc::new(Bridge::default());
        let session = bridge.attach();
        let failure = bridge
            .call(&DeviceCall::Info, Duration::from_millis(20))
            .unwrap_err();
        assert_eq!(failure.kind, FailureKind::Timeout);
        // Nothing is left for the service to pull, and a late answer to a
        // pulled call that timed out reaches nobody.
        assert_eq!(bridge.next(session, Duration::ZERO), Pulled::Idle);
        let caller = thread::spawn({
            let bridge = Arc::clone(&bridge);
            move || bridge.call(&DeviceCall::Info, Duration::from_millis(200))
        });
        let Pulled::Call(_) = bridge.next(session, Duration::from_secs(5)) else {
            panic!("the call was not queued");
        };
        assert_eq!(
            caller.join().unwrap().unwrap_err().kind,
            FailureKind::Timeout
        );
        assert!(!bridge.reply(session, 2, answer("{}")));
    }

    #[test]
    fn detaching_fails_queued_calls_and_oversized_replies_fail_theirs() {
        let bridge = Arc::new(Bridge::default());
        let session = bridge.attach();
        let caller = thread::spawn({
            let bridge = Arc::clone(&bridge);
            move || bridge.call(&DeviceCall::Info, Duration::from_secs(5))
        });
        // Wait until it is queued, then go away without pulling it.
        while bridge.lock().queue.is_empty() {
            thread::yield_now();
        }
        bridge.detach(session);
        assert_eq!(
            caller.join().unwrap().unwrap_err().kind,
            FailureKind::PermissionDenied
        );

        let session = bridge.attach();
        let caller = thread::spawn({
            let bridge = Arc::clone(&bridge);
            move || bridge.call(&DeviceCall::Info, Duration::from_secs(5))
        });
        let Pulled::Call(envelope) = bridge.next(session, Duration::from_secs(5)) else {
            panic!("the call was not queued");
        };
        let id = serde_json::from_str::<serde_json::Value>(&envelope).unwrap()["id"]
            .as_u64()
            .unwrap();
        let huge = Answer {
            json: b"{}".to_vec(),
            binary: vec![0; MAX_REPLY],
        };
        assert!(bridge.reply(session, id, huge));
        assert_eq!(
            caller.join().unwrap().unwrap_err().kind,
            FailureKind::Failed
        );
    }
}
