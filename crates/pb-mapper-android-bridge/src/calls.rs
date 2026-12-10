//! Calls that are answered: computer use's questions to the accessibility
//! service (a screenshot, a gesture, a window's nodes). One call is a JSON
//! object, whatever its caller serialises, with an `id` the answer echoes;
//! an answer is JSON and, for some, binary data (a screenshot's bytes).
//!
//! One service session is attached at a time. A newer one replaces it: what
//! the older one had pulled fails, and what was still queued waits for the
//! newer. A call made while none is attached fails [`CallErrorKind::Off`].

use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

/// Calls queued for the service before a caller is told `Busy`. A host
/// makes one at a time; this bounds any other caller.
const MAX_QUEUED: usize = 16;
/// The largest reply the service may give, its JSON and binary together: a
/// screenshot is bounded well below this by its host, and a tree by its
/// node budget.
pub const MAX_REPLY: usize = 64 * 1024 * 1024;
/// What `next` hands a session that is no longer attached, as the JSON its
/// worker reads: it stops.
pub const DETACHED: &str = r#"{"id":0,"op":"detached"}"#;

/// What a service's `next` gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pulled {
    /// A call's JSON, with its `id`, which `reply` echoes.
    Call(String),
    /// No call came within the wait.
    Idle,
    /// The session is not the attached one: it detached, or a newer one
    /// replaced it. Its worker stops.
    Detached,
}

/// A call's answer as the service gave it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Answer {
    pub json: Vec<u8>,
    pub binary: Vec<u8>,
}

/// Why a call got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallErrorKind {
    /// No service is attached.
    Off,
    /// Too many calls wait for the service.
    Busy,
    /// The service did not answer in time. The call may still happen.
    Timeout,
    /// The service went away, or a newer one replaced it, before it
    /// answered.
    Restarted,
    /// The answer was larger than [`MAX_REPLY`].
    TooLarge,
    /// The call does not encode as a JSON object.
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallError {
    pub kind: CallErrorKind,
    message: String,
}

impl CallError {
    fn new(kind: CallErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for CallError {}

fn off() -> CallError {
    CallError::new(CallErrorKind::Off, "the accessibility service is off")
}

fn restarted() -> CallError {
    CallError::new(
        CallErrorKind::Restarted,
        "the accessibility service stopped before it answered",
    )
}

type Waiter = SyncSender<Result<Answer, CallError>>;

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

/// The queue of calls between a host and the accessibility service.
#[derive(Default)]
pub struct Calls {
    state: Mutex<State>,
    changed: Condvar,
}

impl Calls {
    /// Whether a service is attached now.
    pub fn attached(&self) -> bool {
        self.state.lock().session.is_some()
    }

    /// A service connected: its session, which replaces any other. Calls
    /// the other pulled fail; calls still queued wait for this one.
    pub fn attach(&self) -> u64 {
        let mut state = self.state.lock();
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
        let mut state = self.state.lock();
        if state.session != Some(session) {
            return;
        }
        state.session = None;
        for (_, waiter) in state.pulled.drain() {
            let _ = waiter.try_send(Err(restarted()));
        }
        for queued in state.queue.drain(..) {
            let _ = queued.answer.try_send(Err(off()));
        }
        drop(state);
        self.changed.notify_all();
    }

    /// The next call for `session`, waiting up to `wait` for one.
    pub fn next(&self, session: u64, wait: Duration) -> Pulled {
        let deadline = Instant::now() + wait;
        let mut state = self.state.lock();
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
            if self.changed.wait_until(&mut state, deadline).timed_out() {
                return match state.session == Some(session) {
                    true => Pulled::Idle,
                    false => Pulled::Detached,
                };
            }
        }
    }

    /// `session`'s answer to call `id`; whether a caller still waited for
    /// it. A reply larger than [`MAX_REPLY`] fails the call instead.
    pub fn reply(&self, session: u64, id: u64, answer: Answer) -> bool {
        let mut state = self.state.lock();
        if state.session != Some(session) {
            return false;
        }
        let Some(waiter) = state.pulled.remove(&id) else {
            return false;
        };
        let outcome = if answer.json.len().saturating_add(answer.binary.len()) > MAX_REPLY {
            Err(CallError::new(
                CallErrorKind::TooLarge,
                "the accessibility service's reply is too large",
            ))
        } else {
            Ok(answer)
        };
        // Under the lock, and never blocking (the channel holds one): a
        // caller that ran out of time meanwhile finds either its waiter
        // still here, or the answer.
        waiter.try_send(outcome).is_ok()
    }

    /// Ask the attached service to do `call`, which must serialise as a JSON
    /// object, waiting up to `wait` for its answer. A call that runs out of
    /// time may still happen.
    pub fn call<C: Serialize>(&self, call: &C, wait: Duration) -> Result<Answer, CallError> {
        let (answer, answered) = sync_channel(1);
        let id = {
            let mut state = self.state.lock();
            if state.session.is_none() {
                return Err(off());
            }
            if state.queue.len() >= MAX_QUEUED {
                return Err(CallError::new(
                    CallErrorKind::Busy,
                    "the accessibility service has too many calls queued; try again",
                ));
            }
            let id = state.calls.wrapping_add(1).max(1);
            let envelope = envelope(id, call)?;
            state.calls = id;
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
                let mut state = self.state.lock();
                state.queue.retain(|queued| queued.id != id);
                state.pulled.remove(&id);
                // Answered just as the wait ran out: the call happened, and
                // its caller must not be told otherwise and try it again.
                if let Ok(outcome) = answered.try_recv() {
                    return outcome;
                }
                Err(CallError::new(
                    CallErrorKind::Timeout,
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

/// `call` as the service reads it: its fields and its `id`.
fn envelope<C: Serialize>(id: u64, call: &C) -> Result<String, CallError> {
    let invalid =
        |why: &dyn fmt::Display| CallError::new(CallErrorKind::Invalid, format!("the call {why}"));
    let mut value =
        serde_json::to_value(call).map_err(|e| invalid(&format_args!("does not encode: {e}")))?;
    let serde_json::Value::Object(fields) = &mut value else {
        return Err(invalid(&"is not a JSON object"));
    };
    fields.insert("id".into(), id.into());
    Ok(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::thread;

    fn answer(json: &str) -> Answer {
        Answer {
            json: json.as_bytes().to_vec(),
            binary: Vec::new(),
        }
    }

    /// A service that answers every call with its `op`.
    fn echo(calls: Arc<Calls>, session: u64) -> thread::JoinHandle<usize> {
        thread::spawn(move || {
            let mut served = 0;
            loop {
                match calls.next(session, Duration::from_secs(5)) {
                    Pulled::Call(envelope) => {
                        let call: Value = serde_json::from_str(&envelope).unwrap();
                        let id = call["id"].as_u64().unwrap();
                        let reply = format!(r#"{{"ok":{{"route":{}}}}}"#, call["op"]);
                        assert!(calls.reply(session, id, answer(&reply)));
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
        let calls = Arc::new(Calls::default());
        let off = calls.call(&json!({"op": "info"}), Duration::from_secs(1));
        assert_eq!(off.unwrap_err().kind, CallErrorKind::Off);
        // A call is an object: nothing else can carry its id.
        let session = calls.attach();
        let scalar = calls.call(&7, Duration::from_secs(1));
        assert_eq!(scalar.unwrap_err().kind, CallErrorKind::Invalid);
        let worker = echo(Arc::clone(&calls), session);
        for _ in 0..3 {
            let answer = calls
                .call(&json!({"op": "windows"}), Duration::from_secs(5))
                .unwrap();
            assert_eq!(answer.json, br#"{"ok":{"route":"windows"}}"#);
        }
        calls.detach(session);
        assert_eq!(worker.join().unwrap(), 3);
        assert!(!calls.attached());
    }

    #[test]
    fn a_newer_session_replaces_the_old_one_and_fails_what_it_held() {
        let calls = Arc::new(Calls::default());
        let old = calls.attach();
        let caller = thread::spawn({
            let calls = Arc::clone(&calls);
            move || calls.call(&json!({"op": "info"}), Duration::from_secs(5))
        });
        // The old session pulls the call and never answers it.
        let Pulled::Call(envelope) = calls.next(old, Duration::from_secs(5)) else {
            panic!("the call was not queued");
        };
        let pulled: Value = serde_json::from_str(&envelope).unwrap();
        assert_eq!((&pulled["op"], &pulled["id"]), (&json!("info"), &json!(1)));
        let new = calls.attach();
        assert_eq!(
            caller.join().unwrap().unwrap_err().kind,
            CallErrorKind::Restarted
        );
        assert_eq!(calls.next(old, Duration::ZERO), Pulled::Detached);
        assert!(!calls.reply(old, 1, answer("{}")));
        // The old session's detach does not detach the new one.
        calls.detach(old);
        assert!(calls.attached());
        assert_eq!(calls.next(new, Duration::ZERO), Pulled::Idle);
    }

    #[test]
    fn a_call_that_runs_out_of_time_is_withdrawn() {
        let calls = Arc::new(Calls::default());
        let session = calls.attach();
        let failure = calls
            .call(&json!({"op": "info"}), Duration::from_millis(20))
            .unwrap_err();
        assert_eq!(failure.kind, CallErrorKind::Timeout);
        // Nothing is left for the service to pull, and a late answer to a
        // pulled call that timed out reaches nobody.
        assert_eq!(calls.next(session, Duration::ZERO), Pulled::Idle);
        // The service pulls a call that then runs out of time. Given more
        // time until the pull came first, however slow the machine.
        let mut wait = Duration::from_millis(50);
        loop {
            let caller = thread::spawn({
                let calls = Arc::clone(&calls);
                move || calls.call(&json!({"op": "info"}), wait)
            });
            let pulled = calls.next(session, wait * 4);
            assert_eq!(
                caller.join().unwrap().unwrap_err().kind,
                CallErrorKind::Timeout
            );
            if matches!(pulled, Pulled::Call(_)) {
                break;
            }
            wait *= 2;
        }
        let id = calls.state.lock().calls;
        assert!(!calls.reply(session, id, answer("{}")));
    }

    #[test]
    fn detaching_fails_queued_calls_and_oversized_replies_fail_theirs() {
        let calls = Arc::new(Calls::default());
        let session = calls.attach();
        let caller = thread::spawn({
            let calls = Arc::clone(&calls);
            move || calls.call(&json!({"op": "info"}), Duration::from_secs(5))
        });
        // Wait until it is queued, then go away without pulling it.
        while calls.state.lock().queue.is_empty() {
            thread::yield_now();
        }
        calls.detach(session);
        assert_eq!(caller.join().unwrap().unwrap_err().kind, CallErrorKind::Off);

        let session = calls.attach();
        let caller = thread::spawn({
            let calls = Arc::clone(&calls);
            move || calls.call(&json!({"op": "info"}), Duration::from_secs(5))
        });
        let Pulled::Call(envelope) = calls.next(session, Duration::from_secs(5)) else {
            panic!("the call was not queued");
        };
        let id = serde_json::from_str::<Value>(&envelope).unwrap()["id"]
            .as_u64()
            .unwrap();
        let huge = Answer {
            json: b"{}".to_vec(),
            binary: vec![0; MAX_REPLY],
        };
        assert!(calls.reply(session, id, huge));
        assert_eq!(
            caller.join().unwrap().unwrap_err().kind,
            CallErrorKind::TooLarge
        );
    }
}
