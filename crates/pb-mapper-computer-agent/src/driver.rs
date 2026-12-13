//! The fallback chain, and what the agent's coordinates mean.
//!
//! A screenshot is a capture with an id; pixels in it are what the agent
//! clicks. The capture remembers which path took it, and a gesture in its
//! pixels goes the same path, mapped by that path's own geometry: the host's
//! screen space for the native path, the shared display's fractions for the
//! remote desktop. When the native path fails in a way the desktop may not
//! (unreachable, UAC or the lock screen, a missing permission), the next
//! screenshot comes through the remote desktop and says why; actions without
//! coordinates fall back at once. Elements from the accessibility tree are
//! acted on by accessibility, and by a click on their centre when the app
//! offers no such action.

mod service;
mod session;

use crate::actions::{ActionReceipt, Caller, Ledger, Submission};
use crate::desktop::{DesktopLink, Shown};
use crate::ocr::{self, TextBox};
use crate::remote::{CallError, Remote, let_go};
use bytes::Bytes;
use pb_mapper_client::sdk::{Client, ConnectOptions, Connection};
use pb_mapper_computer_proto::{
    Action, CaptureMeta, CaptureTarget, Captured, ComputerInvitation, DenyReason, Failure,
    FailureKind, ImageFormat, InputReply, InputRequest, MouseButton, Point, Rect, Request,
    ScreenshotRequest, UiActReply, UiActRequest, UiAction, UiTree, UiTreeRequest,
};
use pb_mapper_desktop_proto::Invitation;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// A little past the host's own wait for its GUI lane (120 s).
const GUI_WAIT: Duration = Duration::from_secs(135);
const WORK_WAIT: Duration = Duration::from_secs(60);
/// After the computer service stops answering, the remote desktop serves
/// alone this long before the service is tried again.
const NATIVE_PAUSE: Duration = Duration::from_secs(20);
const CAPTURES: usize = 6;
const OCR_WAIT: Duration = Duration::from_secs(30);
/// The trees a host keeps elements of; an older id is stale there and here.
const SNAPSHOTS: usize = 4;

pub use pb_mapper_computer_actions::Tier;

/// Which path an agent asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Via {
    #[default]
    Auto,
    Native,
    Desktop,
}

impl Via {
    pub fn parse(text: Option<&str>) -> Result<Self, Failure> {
        Ok(match text.map(str::trim) {
            None | Some("" | "auto") => Self::Auto,
            Some("native") => Self::Native,
            Some("desktop") => Self::Desktop,
            Some(other) => {
                return Err(Failure::invalid(format!(
                    "via {other:?}: use auto, native or desktop"
                )));
            }
        })
    }
}

/// What a click aims at.
#[derive(Debug, Clone)]
pub enum Target {
    /// A pixel of a capture.
    Pixel { x: f64, y: f64 },
    /// An element id from `ui_tree`.
    Element(String),
    /// Text on screen, found by text recognition in a capture.
    Text(String),
}

/// A pointer gesture in a capture's pixels.
#[derive(Debug, Clone, Copy)]
pub enum Gesture {
    Click {
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
    },
    Move {
        x: f64,
        y: f64,
    },
    Drag {
        from: (f64, f64),
        to: (f64, f64),
        button: MouseButton,
    },
    Scroll {
        at: Option<(f64, f64)>,
        dx: i32,
        dy: i32,
    },
}

/// A screenshot the agent can point into.
#[derive(Debug, Clone)]
pub struct Shot {
    pub capture: u32,
    /// Time of observation on the controller, in Unix milliseconds.
    pub observed_at: u64,
    pub frame_age_ms: u64,
    /// This picture was observed after this request began.
    pub fresh: bool,
    pub display_generation: Option<u64>,
    pub access_revision: Option<u64>,
    pub tier: Tier,
    pub format: ImageFormat,
    pub bytes: Bytes,
    pub width: u32,
    pub height: u32,
    /// Why the native path did not serve it.
    pub fallback: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActionReport {
    pub tier: Tier,
    pub route: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ActionReport {
    fn new(tier: Tier, route: impl Into<String>, fallback: Option<String>) -> Self {
        Self {
            tier,
            route: route.into(),
            fallback,
            detail: None,
        }
    }
}

#[derive(Clone)]
struct Capture {
    caller: Caller,
    observed: Instant,
    source: Source,
    meta: CaptureMeta,
    bytes: Bytes,
}

/// The path a capture came by, and what its pixels stay bound to.
#[derive(Debug, Clone)]
enum Source {
    Native {
        target: Option<CaptureTarget>,
        session: Weak<Connection>,
        generation: Option<u64>,
    },
    /// The remote desktop, showing this display and desktop.
    Desktop {
        shown: Shown,
        link: Weak<DesktopLink>,
    },
}

fn input_for(action: Action, target: Option<CaptureTarget>) -> Request {
    let input = InputRequest {
        actions: vec![action],
    };
    match target {
        Some(target) => Request::InputAt { target, input },
        None => Request::Input(input),
    }
}

impl Source {
    fn tier(&self) -> Tier {
        match self {
            Self::Native { .. } => Tier::Native,
            Self::Desktop { .. } => Tier::Desktop,
        }
    }
}

/// The last capture id given, by any driver of this process: one made later
/// (another relay, the computer added again) hands out none an earlier one
/// gave, so an id from before is stale there, never another picture.
static CAPTURE: AtomicU32 = AtomicU32::new(0);

const CAPTURE_LIFETIME: Duration = Duration::from_secs(30);

struct Elements {
    caller: Caller,
    at: Instant,
    session: Weak<Connection>,
    bounds: HashMap<String, Option<Rect>>,
}

fn stale() -> Failure {
    Failure::new(
        FailureKind::Stale,
        "this capture or element is no longer current for this caller; observe again",
    )
}

#[derive(Default)]
struct State {
    captures: VecDeque<(u32, Capture)>,
    /// Element bounds of the trees the host still keeps (its last
    /// `SNAPSHOTS`), for a click when accessibility cannot act.
    elements: VecDeque<Elements>,
    needs_picture: bool,
    native_paused: Option<Instant>,
    /// The remote desktop session, once a call needed it, and when one
    /// last did.
    link: Option<Arc<DesktopLink>>,
    link_used: Option<Instant>,
}

pub struct Driver {
    inner: Arc<Machine>,
    caller: Caller,
    implied: bool,
}

struct Machine {
    ledger: Ledger,
    sessions: pb_mapper_computer_sessions::Sessions,
    client: Client,
    connect: ConnectOptions,
    remote: Option<Remote>,
    desktop_invitation: Option<Invitation>,
    /// One call connects the remote desktop at a time.
    connecting: tokio::sync::Mutex<()>,
    /// Let go of for good ([`Driver::close`]): it connects nothing more.
    closed: AtomicBool,
    revoked: AtomicBool,
    state: Mutex<State>,
}

fn joined(native: &str, desktop: Failure) -> Failure {
    Failure::new(
        desktop.kind,
        format!(
            "computer service: {native}; remote desktop: {}",
            desktop.message
        ),
    )
}

impl Driver {
    /// A driver of the computer `computer` names, with the remote desktop
    /// `desktop` names, or the one the computer's invitation carries, as
    /// its fallback. Either may be missing, not both.
    pub fn new(
        client: Client,
        connect: ConnectOptions,
        computer: Option<ComputerInvitation>,
        desktop: Option<Invitation>,
    ) -> Result<Self, Failure> {
        Self::with_sessions(client, connect, computer, desktop, Default::default())
    }

    /// Attach to the observational history of this fleet slot.
    pub fn with_sessions(
        client: Client,
        connect: ConnectOptions,
        computer: Option<ComputerInvitation>,
        desktop: Option<Invitation>,
        sessions: pb_mapper_computer_sessions::Sessions,
    ) -> Result<Self, Failure> {
        let desktop = match desktop {
            Some(desktop) => Some(desktop),
            None => computer
                .as_ref()
                .and_then(|computer| computer.desktop.as_deref())
                .map(|text| {
                    Invitation::decode(text).map_err(|e| {
                        Failure::invalid(format!("the desktop invitation inside is damaged: {e}"))
                    })
                })
                .transpose()?,
        };
        if computer.is_none() && desktop.is_none() {
            return Err(Failure::invalid(
                "give a computer invitation (pbc1.…) or a desktop invitation (pbd1.…)",
            ));
        }
        Ok(Self {
            caller: Caller::new(),
            implied: false,
            inner: Arc::new(Machine {
                ledger: Ledger::default(),
                remote: computer.map(|invitation| {
                    Remote::with_sessions(client.clone(), invitation, connect, sessions.clone())
                }),
                sessions,
                client,
                connect,
                desktop_invitation: desktop,
                connecting: tokio::sync::Mutex::new(()),
                closed: AtomicBool::new(false),
                revoked: AtomicBool::new(false),
                state: Mutex::new(State::default()),
            }),
        })
    }

    /// The computer service is only implied by the desktop's invitation
    /// (the same name, certificate and token), not named by the machine's
    /// owner. So a refusal from it (another identity, token or protocol
    /// version under that name) says only that it is not this desktop's
    /// service, and the remote desktop serves instead, as when nothing
    /// answers there at all.
    pub fn implied(mut self) -> Self {
        self.implied = true;
        self
    }

    /// Share the existing transports and authority with one caller.
    /// Captures, element references and action IDs are private to it.
    /// Closing any handle closes this machine for every caller.
    pub fn for_caller(&self, caller: Caller) -> Self {
        Self {
            inner: self.inner.clone(),
            caller,
            implied: self.implied,
        }
    }

    /// Reserve an action before submission. An existing entry is a
    /// read-only result, even while its first submission is still pending.
    pub fn begin_action(&self, action_id: Option<&str>) -> Result<Submission<'_>, Failure> {
        self.inner.ledger.begin(self.caller, action_id)
    }

    /// Inspect an action without contacting the remote machine.
    pub fn action_result(&self, action_id: &str) -> Result<ActionReceipt, Failure> {
        self.inner.ledger.get(self.caller, action_id)
    }

    pub fn remote(&self) -> Option<&Remote> {
        self.inner.remote.as_ref()
    }

    pub fn has_desktop(&self) -> bool {
        self.inner.desktop_invitation.is_some()
    }

    fn closed(&self) -> bool {
        self.inner.closed.load(Ordering::Relaxed)
    }

    fn revoke(&self) {
        if self.inner.revoked.swap(true, Ordering::AcqRel) {
            return;
        }
        self.inner.sessions.native_control(None);
        self.inner.sessions.native_activity(None);
        if let Some(remote) = &self.inner.remote {
            remote.close();
        }
        let mut state = self.state();
        state.captures.clear();
        state.elements.clear();
        state.link = None;
    }

    fn check_grant(&self) -> Result<(), Failure> {
        if !self.inner.revoked.load(Ordering::Acquire)
            && self.state().link.as_ref().is_some_and(|link| {
                link.viewer.status().reason == Some(pb_mapper_desktop_viewer::ViewerReason::Revoked)
            })
        {
            self.revoke();
        }
        if self.inner.revoked.load(Ordering::Acquire) {
            return Err(Failure::new(
                FailureKind::Revoked,
                "agent access was revoked; ask the owner to invite you again",
            ));
        }
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    async fn native<T: DeserializeOwned>(
        &self,
        request: Request,
        data: &[u8],
        wait: Duration,
    ) -> Result<(T, Bytes), CallError> {
        self.native_on(request, data, wait, None)
            .await
            .map(|(value, data, _)| (value, data))
    }

    async fn native_on<T: DeserializeOwned>(
        &self,
        request: Request,
        data: &[u8],
        wait: Duration,
        expected: Option<&Weak<Connection>>,
    ) -> Result<(T, Bytes, Weak<Connection>), CallError> {
        let Some(remote) = &self.inner.remote else {
            return Err(CallError::Remote(Failure::unsupported(
                "no computer service is configured, only the remote desktop: this needs the computer service",
            )));
        };
        if self.closed() {
            return Err(CallError::Remote(let_go()));
        }
        self.check_grant().map_err(CallError::Remote)?;
        let result = if matches!(
            request,
            Request::Input(_) | Request::InputAt { .. } | Request::UiAct(_) | Request::Focus(_)
        ) {
            remote
                .call_bound::<pb_mapper_computer_proto::Observed<T>>(&request, data, wait, expected)
                .await
                .map(|(observed, bytes, session)| {
                    if !self.closed() && !self.inner.revoked.load(Ordering::Acquire) {
                        self.inner.sessions.native_control(observed.access);
                        self.inner.sessions.native_activity(observed.agent_activity);
                        if self.closed() || self.inner.revoked.load(Ordering::Acquire) {
                            self.inner.sessions.native_control(None);
                            self.inner.sessions.native_activity(None);
                        }
                    }
                    (observed.reply, bytes, session)
                })
        } else {
            remote.call_bound(&request, data, wait, expected).await
        };
        if matches!(&result, Err(CallError::Remote(e)) if matches!(e.kind, FailureKind::SecureDesktop | FailureKind::Stale | FailureKind::ControlDenied))
            || matches!(&result, Err(CallError::Transport { .. }))
        {
            self.inner.sessions.native_control(None);
            self.inner.sessions.native_activity(None);
        }
        if matches!(result, Err(CallError::Denied(DenyReason::Revoked)))
            || matches!(&result, Err(CallError::Remote(failure)) if failure.kind == FailureKind::Revoked)
        {
            self.revoke();
            return result;
        }
        let mut state = self.state();
        match &result {
            Err(CallError::Transport { .. }) => {
                state.native_paused = Some(Instant::now() + NATIVE_PAUSE)
            }
            Err(error) if self.implied && Self::refused(error) => {
                state.native_paused = Some(Instant::now() + NATIVE_PAUSE)
            }
            Ok(_) => state.native_paused = None,
            Err(_) => {}
        }
        result
    }

    /// Whether the service itself turned the connection down: it is
    /// another machine's, takes another token, or speaks another version.
    fn refused(error: &CallError) -> bool {
        matches!(
            error,
            CallError::IdentityChanged | CallError::Denied(_) | CallError::Protocol(_)
        )
    }

    /// What an agent is told of a native failure. A service that is only
    /// implied by a desktop's invitation, and answers under another
    /// certificate or token, is not that desktop's: the invitation is not
    /// at fault, and a new one of the same kind would change nothing. A
    /// phone's agents always answer to an invitation of their own.
    fn failure(&self, error: CallError) -> Failure {
        let other = matches!(
            error,
            CallError::IdentityChanged | CallError::Denied(DenyReason::Token)
        );
        if self.implied && other {
            return Failure::new(
                FailureKind::PermissionDenied,
                "the remote-desktop invitation does not open this computer's service for agents (a phone's never does): add the invitation from its AI agents panel to use it directly",
            );
        }
        error.into_failure()
    }

    /// Whether the desktop may do what the native path failed with. A
    /// request that may have reached the host before its connection broke
    /// is done again only when doing it twice changes nothing (`repeatable`):
    /// keys or text sent twice would be typed twice; an answer that cannot
    /// be read came after the request, so it counts as one. A service that
    /// turns the connection down is final when its owner named it, and only
    /// not this desktop's when it is `implied`.
    fn falls_back(error: &CallError, repeatable: bool, implied: bool) -> bool {
        match error {
            CallError::Transport { sent, .. } => !sent || repeatable,
            CallError::Denied(DenyReason::Revoked) => false,
            CallError::Denied(DenyReason::Busy) => true,
            CallError::Remote(failure) => matches!(
                failure.kind,
                FailureKind::SecureDesktop
                    | FailureKind::PermissionDenied
                    | FailureKind::Unsupported
                    | FailureKind::Busy
            ),
            CallError::IdentityChanged | CallError::Denied(_) | CallError::Protocol(_) => implied,
            CallError::Unreadable => implied && repeatable,
        }
    }

    /// The native path's answer, or why to use the desktop instead.
    async fn try_native<T: DeserializeOwned>(
        &self,
        via: Via,
        request: Request,
        repeatable: bool,
        wait: Duration,
        expected: Option<&Weak<Connection>>,
    ) -> Result<Result<(T, Bytes, Weak<Connection>), String>, Failure> {
        let desktop = self.has_desktop();
        if via == Via::Desktop {
            return Ok(Err("the remote desktop was asked for".into()));
        }
        if self.inner.remote.is_none() {
            return match via {
                Via::Native => Err(Failure::unsupported("no computer service is configured")),
                _ => Ok(Err("no computer service is configured".into())),
            };
        }
        let paused = self
            .state()
            .native_paused
            .is_some_and(|until| until > Instant::now());
        if via == Via::Auto && paused && desktop {
            return Ok(Err(
                "the computer service stopped answering moments ago".into()
            ));
        }
        match self.native_on(request, &[], wait, expected).await {
            Ok(answer) => Ok(Ok(answer)),
            Err(error)
                if via == Via::Auto
                    && desktop
                    && Self::falls_back(&error, repeatable, self.implied) =>
            {
                Ok(Err(self.failure(error).to_string()))
            }
            Err(error) => Err(self.failure(error)),
        }
    }

    fn keep(
        &self,
        source: Source,
        meta: CaptureMeta,
        format: ImageFormat,
        bytes: Bytes,
        fallback: Option<String>,
        observed: Instant,
        fresh: bool,
    ) -> Shot {
        let tier = source.tier();
        let frame_age_ms = observed.elapsed().as_millis() as u64;
        let observed_at = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64)
            .saturating_sub(frame_age_ms);
        let (display_generation, access_revision) = match &source {
            Source::Native {
                target, generation, ..
            } => (*generation, target.and_then(|t| t.access_revision)),
            Source::Desktop { shown, .. } => (Some(shown.generation), shown.revision),
        };
        let capture = CAPTURE.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let mut state = self.state();
        state.captures.push_back((
            capture,
            Capture {
                caller: self.caller,
                observed,
                source,
                meta,
                bytes: bytes.clone(),
            },
        ));
        while state.captures.len() > CAPTURES {
            state.captures.pop_front();
        }
        Shot {
            capture,
            fresh,
            frame_age_ms,
            observed_at,
            display_generation,
            access_revision,
            tier,
            format,
            bytes,
            width: meta.width,
            height: meta.height,
            fallback,
        }
    }

    fn capture(&self, id: Option<u32>) -> Result<(u32, Capture), Failure> {
        self.check_grant()?;
        let state = self.state();
        let own = state
            .captures
            .iter()
            .rev()
            .find(|(kept, shot)| shot.caller == self.caller && id.is_none_or(|id| *kept == id));
        match own {
            Some((_, shot)) if shot.observed.elapsed() >= CAPTURE_LIFETIME => Err(stale()),
            Some(pair) => Ok(pair.clone()),
            None if id.is_some() || state.needs_picture => Err(stale()),
            None => Err(Failure::invalid(
                "take a screenshot first: x and y are pixels of a screenshot",
            )),
        }
    }

    // ---- screen ----

    /// A new native host retains up to six targets for at most 30 s.
    /// Also refresh before typing if a click changed the foreground.
    pub async fn screenshot(&self, request: ScreenshotRequest, via: Via) -> Result<Shot, Failure> {
        self.take_picture(request, via, false).await
    }

    /// Require a new frame for a post-action observation. A cached
    /// picture of a static legacy stream cannot satisfy this request.
    pub async fn fresh_screenshot(
        &self,
        request: ScreenshotRequest,
        via: Via,
    ) -> Result<Shot, Failure> {
        self.take_picture(request, via, true).await
    }

    async fn take_picture(
        &self,
        request: ScreenshotRequest,
        via: Via,
        fresh: bool,
    ) -> Result<Shot, Failure> {
        let asked = Instant::now();
        let reason = match self
            .try_native::<Captured>(via, Request::Screenshot(request), true, GUI_WAIT, None)
            .await?
        {
            Ok((reply, bytes, session)) => {
                self.check_grant()?;
                if self.closed() {
                    return Err(let_go());
                }
                self.inner.sessions.native_control(reply.access);
                return Ok(self.keep(
                    Source::Native {
                        target: reply.target,
                        session,
                        generation: reply.display_generation,
                    },
                    reply.screenshot.meta,
                    reply.screenshot.format,
                    bytes,
                    None,
                    Instant::now(),
                    true,
                ));
            }
            Err(reason) => reason,
        };
        // Asked for by name, the desktop is no fallback.
        let fallback = (via != Via::Desktop).then(|| reason.clone());
        let link = self
            .desktop()
            .await
            .map_err(|failure| joined(&reason, failure))?;
        let (frame, shown) = link
            .picture(fresh)
            .await
            .map_err(|failure| joined(&reason, failure))?;
        let meta = CaptureMeta {
            width: frame.width,
            height: frame.height,
            origin: Point::new(0.0, 0.0),
            scale: 1.0,
            display: None,
        };
        Ok(self.keep(
            Source::Desktop {
                shown,
                link: Arc::downgrade(&link),
            },
            meta,
            ImageFormat::Jpeg,
            frame.bytes,
            fallback,
            frame.at,
            frame.at >= asked,
        ))
    }

    /// A gesture in the pixels of capture `capture`, the latest when unset,
    /// on the path that took it.
    pub async fn gesture(
        &self,
        gesture: Gesture,
        capture: Option<u32>,
    ) -> Result<ActionReport, Failure> {
        // A scroll where the pointer is has no pixels to keep: it takes
        // whichever path works, whatever path took the last capture.
        if let Gesture::Scroll { at: None, dx, dy } = gesture {
            return self
                .unanchored(
                    Action::Scroll { at: None, dx, dy },
                    |link, shown| async move { link.scroll(shown.as_ref(), None, dx, dy).await },
                )
                .await;
        }
        let (id, record) = self.capture(capture)?;
        let meta = record.meta;
        let inside = |(x, y): (f64, f64)| {
            if meta.holds(x, y) {
                Ok(())
            } else {
                Err(Failure::invalid(format!(
                    "({x}, {y}) is outside capture {id}, which is {}x{} pixels",
                    meta.width, meta.height
                )))
            }
        };
        match gesture {
            Gesture::Click { x, y, .. } | Gesture::Move { x, y } => inside((x, y))?,
            Gesture::Drag { from, to, .. } => {
                inside(from)?;
                inside(to)?;
            }
            Gesture::Scroll { at, .. } => {
                if let Some(at) = at {
                    inside(at)?;
                }
            }
        }
        match record.source {
            Source::Native {
                target, session, ..
            } => {
                let screen = |(x, y): (f64, f64)| meta.to_screen(x, y);
                let action = match gesture {
                    Gesture::Click {
                        x,
                        y,
                        button,
                        count,
                    } => Action::Click {
                        at: Some(screen((x, y))),
                        button,
                        count,
                    },
                    Gesture::Move { x, y } => Action::Move { at: screen((x, y)) },
                    Gesture::Drag { from, to, button } => Action::Drag {
                        from: screen(from),
                        to: screen(to),
                        button,
                    },
                    Gesture::Scroll { at, dx, dy } => Action::Scroll {
                        at: at.map(screen),
                        dx,
                        dy,
                    },
                };
                let request = input_for(action, target);
                match self
                    .native_on::<InputReply>(request, &[], GUI_WAIT, Some(&session))
                    .await
                {
                    Ok(_) => Ok(ActionReport::new(Tier::Native, "input", None)),
                    Err(error)
                        if self.has_desktop() && Self::falls_back(&error, false, self.implied) =>
                    {
                        let failure = self.failure(error);
                        Err(Failure::new(
                            failure.kind,
                            format!(
                                "{}; capture {id} came from the computer service, so take a new screenshot: it will come through the remote desktop",
                                failure.message
                            ),
                        ))
                    }
                    Err(error) => Err(self.failure(error)),
                }
            }
            Source::Desktop { shown, link } => {
                let link = self.live_desktop(&link)?;
                match gesture {
                    Gesture::Click {
                        x,
                        y,
                        button,
                        count,
                    } => link.click(&shown, x, y, button, count).await?,
                    Gesture::Move { x, y } => link.moved(&shown, x, y).await?,
                    Gesture::Drag { from, to, button } => {
                        link.drag(&shown, from, to, button).await?
                    }
                    Gesture::Scroll { at, dx, dy } => link.scroll(Some(&shown), at, dx, dy).await?,
                }
                Ok(ActionReport::new(
                    Tier::Desktop,
                    "remote desktop input",
                    None,
                ))
            }
        }
    }

    /// Resolve a frame without opening or switching sessions.
    fn live_desktop(&self, expected: &Weak<DesktopLink>) -> Result<Arc<DesktopLink>, Failure> {
        let mut state = self.state();
        let link = state
            .link
            .as_ref()
            .filter(|link| Weak::ptr_eq(expected, &Arc::downgrade(link)) && link.alive())
            .cloned()
            .ok_or_else(stale)?;
        state.link_used = Some(Instant::now());
        Ok(link)
    }

    /// An action without coordinates: native, else the remote desktop.
    async fn unanchored<F, Fut>(&self, action: Action, desktop: F) -> Result<ActionReport, Failure>
    where
        F: FnOnce(Arc<DesktopLink>, Option<Shown>) -> Fut,
        Fut: Future<Output = Result<(), Failure>>,
    {
        self.check_grant()?;
        let previous = {
            let state = self.state();
            let recent = state
                .captures
                .iter()
                .rev()
                .find(|(_, c)| c.caller == self.caller);
            if (state.needs_picture || !state.captures.is_empty()) && recent.is_none()
                || recent.is_some_and(|(_, c)| c.observed.elapsed() >= CAPTURE_LIFETIME)
            {
                return Err(stale());
            }
            recent.map(|(_, c)| c.source.clone())
        };
        if let Some(Source::Desktop { shown, link }) = previous {
            desktop(self.live_desktop(&link)?, Some(shown)).await?;
            return Ok(ActionReport::new(
                Tier::Desktop,
                "remote desktop input",
                Some("using the desktop shown by the last capture".into()),
            ));
        }
        let (target, session) = match &previous {
            Some(Source::Native {
                target, session, ..
            }) => (*target, Some(session)),
            _ => (None, None),
        };
        let request = input_for(action, target);
        match self
            .try_native::<InputReply>(Via::Auto, request, false, GUI_WAIT, session)
            .await?
        {
            Ok(_) => Ok(ActionReport::new(Tier::Native, "input", None)),
            Err(reason) => {
                if session.is_some() {
                    return Err(stale());
                }
                let link = self
                    .desktop()
                    .await
                    .map_err(|failure| joined(&reason, failure))?;
                desktop(link, None)
                    .await
                    .map_err(|failure| joined(&reason, failure))?;
                Ok(ActionReport::new(
                    Tier::Desktop,
                    "remote desktop input",
                    Some(reason),
                ))
            }
        }
    }

    pub async fn click(
        &self,
        target: Target,
        button: MouseButton,
        count: u8,
        capture: Option<u32>,
    ) -> Result<ActionReport, Failure> {
        match target {
            Target::Pixel { x, y } => {
                self.gesture(
                    Gesture::Click {
                        x,
                        y,
                        button,
                        count,
                    },
                    capture,
                )
                .await
            }
            Target::Element(element) => {
                // Accessibility presses once, and has no middle button: such
                // a click goes to the element's centre, and only there.
                let physical = if count > 1 {
                    Some("accessibility has no double press")
                } else if button == MouseButton::Middle {
                    Some("accessibility has no middle button")
                } else {
                    None
                };
                if let Some(why) = physical {
                    let (session, bounds) = self.element(&element)?;
                    let mut report = self
                        .click_screen(&session, bounds.ok_or_else(stale)?.center(), button, count)
                        .await?;
                    report.detail = Some(why.into());
                    return Ok(report);
                }
                let action = if button == MouseButton::Right {
                    UiAction::ShowMenu
                } else {
                    UiAction::Press
                };
                self.ui_act(UiActRequest {
                    element,
                    action,
                    value: None,
                })
                .await
            }
            Target::Text(text) => {
                let (id, boxes) = self.find_text(Some(text.clone()), capture).await?;
                let found = ocr::pick(&boxes, &text).map_err(|failure| {
                    Failure::new(failure.kind, format!("capture {id}: {}", failure.message))
                })?;
                let (x, y) = found.center();
                let mut report = self
                    .gesture(
                        Gesture::Click {
                            x,
                            y,
                            button,
                            count,
                        },
                        Some(id),
                    )
                    .await?;
                report.detail = Some(format!(
                    "clicked {:?} at ({x:.0}, {y:.0}) of capture {id}, found by text recognition",
                    found.text
                ));
                Ok(report)
            }
        }
    }

    fn element(&self, id: &str) -> Result<(Weak<Connection>, Option<Rect>), Failure> {
        self.check_grant()?;
        self.state()
            .elements
            .iter()
            .rev()
            .filter(|tree| tree.caller == self.caller && tree.at.elapsed() < CAPTURE_LIFETIME)
            .find_map(|tree| {
                tree.bounds
                    .get(id)
                    .map(|bounds| (tree.session.clone(), *bounds))
            })
            .ok_or_else(stale)
    }

    /// A click at a screen-space point, natively.
    async fn click_screen(
        &self,
        session: &Weak<Connection>,
        at: Point,
        button: MouseButton,
        count: u8,
    ) -> Result<ActionReport, Failure> {
        let request = Request::Input(InputRequest {
            actions: vec![Action::Click {
                at: Some(at),
                button,
                count,
            }],
        });
        self.native_on::<InputReply>(request, &[], GUI_WAIT, Some(session))
            .await
            .map_err(CallError::into_failure)?;
        Ok(ActionReport::new(
            Tier::Native,
            "input at the element's centre",
            None,
        ))
    }

    pub async fn keys(&self, chord: String) -> Result<ActionReport, Failure> {
        let for_desktop = chord.clone();
        self.unanchored(Action::Keys { chord }, |link, shown| async move {
            link.chord(shown.as_ref(), &for_desktop).await
        })
        .await
    }

    pub async fn type_text(
        &self,
        text: String,
        element: Option<String>,
    ) -> Result<ActionReport, Failure> {
        if let Some(element) = element {
            let (session, bounds) = self.element(&element)?;
            let set = UiActRequest {
                element: element.clone(),
                action: UiAction::SetValue,
                value: Some(text.clone()),
            };
            match self
                .native_on::<UiActReply>(Request::UiAct(set), &[], GUI_WAIT, Some(&session))
                .await
            {
                Ok((reply, _, _)) => {
                    let mut report =
                        ActionReport::new(Tier::Native, "accessibility (set value)", None);
                    report.detail = reply
                        .value
                        .map(|value| format!("the field now reads {value:?}"));
                    return Ok(report);
                }
                // The element is there but takes no value: click it and type.
                // Anything else is the agent's to see: a stale id, a lost
                // connection, or a set that failed or timed out and may yet
                // have happened, which typing would repeat.
                Err(CallError::Remote(failure)) if failure.kind == FailureKind::Unsupported => {
                    let reason = failure.to_string();
                    self.click_screen(
                        &session,
                        bounds.ok_or_else(stale)?.center(),
                        MouseButton::Left,
                        1,
                    )
                    .await?;
                    let mut report = self.type_plain(text).await?;
                    report.fallback =
                        Some(format!("{reason}; clicked the field and typed instead"));
                    return Ok(report);
                }
                Err(error) => return Err(self.failure(error)),
            }
        }
        self.type_plain(text).await
    }

    async fn type_plain(&self, text: String) -> Result<ActionReport, Failure> {
        let for_desktop = text.clone();
        self.unanchored(Action::Type { text }, |link, shown| async move {
            link.text(shown.as_ref(), &for_desktop).await
        })
        .await
    }

    // ---- accessibility and text ----

    pub async fn ui_tree(&self, request: UiTreeRequest) -> Result<UiTree, Failure> {
        let (tree, _, session) = self
            .native_on::<UiTree>(Request::UiTree(request), &[], GUI_WAIT, None)
            .await
            .map_err(|error| {
                let failure = self.failure(error);
                Failure::new(
                    failure.kind,
                    format!(
                        "{}; without the accessibility tree, find things with screenshot and find_text",
                        failure.message
                    ),
                )
            })?;
        let bounds = tree
            .nodes
            .iter()
            .map(|node| (node.id.clone(), node.bounds))
            .collect();
        let mut state = self.state();
        state.elements.push_back(Elements {
            caller: self.caller,
            at: Instant::now(),
            session,
            bounds,
        });
        while state.elements.len() > SNAPSHOTS {
            state.elements.pop_front();
        }
        Ok(tree)
    }

    pub async fn ui_act(&self, request: UiActRequest) -> Result<ActionReport, Failure> {
        let action = request.action;
        let (session, bounds) = self.element(&request.element)?;
        match self
            .native_on::<UiActReply>(Request::UiAct(request), &[], GUI_WAIT, Some(&session))
            .await
        {
            Ok((reply, _, _)) => {
                let mut report = ActionReport::new(
                    Tier::Native,
                    format!("accessibility ({})", reply.route),
                    None,
                );
                report.detail = reply
                    .value
                    .map(|value| format!("the value now reads {value:?}"));
                Ok(report)
            }
            // Only an action the element does not have becomes a click: one
            // that failed or timed out may have happened.
            Err(CallError::Remote(failure))
                if failure.kind == FailureKind::Unsupported
                    && matches!(
                        action,
                        UiAction::Press
                            | UiAction::ShowMenu
                            | UiAction::Toggle
                            | UiAction::Select
                            | UiAction::Focus
                    ) =>
            {
                let bounds = bounds.ok_or_else(|| failure.clone())?;
                let button = if action == UiAction::ShowMenu {
                    MouseButton::Right
                } else {
                    MouseButton::Left
                };
                let mut report = self
                    .click_screen(&session, bounds.center(), button, 1)
                    .await?;
                report.fallback = Some(failure.to_string());
                Ok(report)
            }
            Err(error) => Err(self.failure(error)),
        }
    }

    /// Text recognised in capture `capture`, the latest when unset; with
    /// `query`, where it is.
    pub async fn find_text(
        &self,
        query: Option<String>,
        capture: Option<u32>,
    ) -> Result<(u32, Vec<TextBox>), Failure> {
        let (id, record) = self.capture(capture)?;
        let (width, height) = (record.meta.width, record.meta.height);
        let reading = tokio::task::spawn_blocking(move || {
            ocr::recognize(&record.bytes, width, height, query.as_deref())
        });
        // Vision finishes on the main dispatch queue, which an embedder must
        // serve; without it the read never ends.
        let boxes = tokio::time::timeout(OCR_WAIT, reading)
            .await
            .map_err(|_| {
                Failure::new(
                    FailureKind::Timeout,
                    "text recognition did not finish: is the main dispatch queue served?",
                )
            })?
            .map_err(|_| Failure::failed("text recognition stopped"))??;
        Ok((id, boxes))
    }
}
