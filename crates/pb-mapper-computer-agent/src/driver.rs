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

mod screen;
mod service;
mod session;

use crate::actions::{ActionReceipt, ActivityLog, Caller, Ledger, Submission};
use crate::desktop::{DesktopLink, Shown};
use crate::ocr::{self, TextBox};
use crate::remote::{CallError, Remote, let_go};
use bytes::Bytes;
use pb_mapper_client::sdk::{Client, ConnectOptions, Connection};
use pb_mapper_computer_elements::TreeHistory;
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
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

/// A little past the host's own wait for its GUI lane (120 s).
const GUI_WAIT: Duration = Duration::from_secs(135);
const WORK_WAIT: Duration = Duration::from_secs(60);
/// After the computer service stops answering, the remote desktop serves
/// alone this long before the service is tried again.
const NATIVE_PAUSE: Duration = Duration::from_secs(20);
const CAPTURES: usize = 6;
const OCR_WAIT: Duration = Duration::from_secs(30);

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
    /// The display ID for a picture of a complete display. Absent for
    /// a crop, a single window or a host that supplied no ID.
    pub full_display: Option<u32>,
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

/// The first caller receives the original result as well as its receipt.
/// A duplicate only observes the receipt, including a pending submission.
#[derive(Debug)]
pub struct Submitted {
    pub receipt: ActionReceipt,
    pub result: Option<Result<ActionReport, Failure>>,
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
    /// Element bounds for a click when accessibility cannot act.
    elements: TreeHistory<Elements>,
    last_picture: Option<(pb_mapper_computer_sessions::Source, Instant, u64)>,
    picture_problem: Option<crate::PictureState>,
    application: Option<(crate::ApplicationState, Instant, u64)>,
    needs_picture: bool,
    native_paused: Option<Instant>,
    /// The remote desktop session, once a call needed it, and when one
    /// last did.
    link: Option<Arc<DesktopLink>>,
    link_used: Option<Instant>,
}

pub type AgentProxy = pb_mapper_ssh::Proxy<AgentConnector>;

pub struct Driver {
    inner: Arc<Machine>,
    ssh_proxy: Option<Arc<AgentProxy>>,
    caller: Caller,
    implied: bool,
}

/// Reuse the driver's existing authenticated client. A peer never keeps
/// the driver alive or owns a second connection pool.
pub struct AgentConnector {
    machine: std::sync::Weak<Machine>,
    tier: Tier,
}

impl pb_mapper_exchange::Connector for AgentConnector {
    async fn connect(&self) -> pb_mapper_exchange::Result<pb_mapper_exchange::Pipe> {
        use pb_mapper_exchange::Refusal;
        let machine = self.machine.upgrade().ok_or(Refusal::Disabled)?;
        if machine.closed.load(Ordering::Acquire) || machine.revoked.load(Ordering::Acquire) {
            return Err(Refusal::NoControl.into());
        }
        if self.tier == Tier::Native {
            return machine
                .remote
                .as_ref()
                .ok_or(Refusal::Disabled)?
                .open_exchange()
                .await;
        }
        pb_mapper_desktop_viewer::Viewer::open_exchange(
            &machine.client,
            machine
                .desktop_invitation
                .as_ref()
                .ok_or(Refusal::Disabled)?,
            machine.connect,
        )
        .await
    }
}

pub type AgentExchange = pb_mapper_exchange::Endpoint<AgentConnector>;

struct Machine {
    activity: OnceLock<Arc<ActivityLog>>,
    scripts: tokio::sync::RwLock<()>,
    stop_steps: tokio::sync::watch::Sender<u64>,
    exchange: OnceLock<Arc<pb_mapper_exchange::Peer<AgentConnector>>>,
    reading: std::sync::atomic::AtomicUsize,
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

impl Drop for Machine {
    fn drop(&mut self) {
        // A retained endpoint must not outlive the last driver, even if
        // it has a warm pipe and would not call the connector again.
        if let Some(peer) = self.exchange.get() {
            peer.close();
        }
    }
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
        if let Some(desktop) = &desktop {
            use pb_mapper_desktop_proto::invite::InvitationFormat;
            if desktop.format() == InvitationFormat::Owner {
                return Err(Failure::invalid(
                    "an owner invitation cannot be given to an agent",
                ));
            }
            if desktop.format() == InvitationFormat::Agent
                && let Some(native) = &computer
                && (native.fingerprint != desktop.fingerprint
                    || native.token != desktop.token_text()
                    || pb_mapper_computer_proto::service_beside(&desktop.service).as_ref()
                        != Some(&native.service))
            {
                return Err(Failure::invalid(
                    "desktop and computer must share the same agent invitation",
                ));
            }
        }
        if computer.is_none() && desktop.is_none() {
            return Err(Failure::invalid(
                "give a computer invitation (pbc1.…) or a desktop invitation (pbd1.…)",
            ));
        }
        Ok(Self {
            caller: Caller::new(),
            implied: false,
            ssh_proxy: None,
            inner: Arc::new(Machine {
                activity: Default::default(),
                scripts: Default::default(),
                stop_steps: tokio::sync::watch::channel(0).0,
                exchange: Default::default(),
                reading: Default::default(),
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

    /// Only an app with an attached OpenSSH command server supplies this.
    pub fn with_ssh_proxy(mut self, proxy: Arc<AgentProxy>) -> Self {
        self.ssh_proxy = Some(proxy);
        self
    }

    pub fn ssh_proxy(&self) -> Option<&AgentProxy> {
        self.ssh_proxy.as_deref()
    }

    /// Share the existing transports and authority with one caller.
    /// Captures, element references and action IDs are private to it.
    /// Closing any handle closes this machine for every caller.
    pub fn for_caller(&self, caller: Caller) -> Self {
        Self {
            inner: self.inner.clone(),
            ssh_proxy: self.ssh_proxy.clone(),
            caller,
            implied: self.implied,
        }
    }

    /// Reserve an action before submission. An existing entry is a
    /// read-only result, even while its first submission is still pending.
    pub fn begin_action(&self, action_id: Option<&str>) -> Result<Submission<'_>, Failure> {
        self.inner.ledger.begin(self.caller, action_id)
    }

    /// Submit input once under an opaque caller-chosen ID. Use a fresh
    /// ID for each intended action. Query a lost result with
    /// [`Self::action_result`] before deciding how to continue.
    pub async fn submit(
        &self,
        id: &str,
        input: impl Future<Output = Result<ActionReport, Failure>>,
    ) -> Result<Submitted, Failure> {
        let mut pending = match self.begin_action(Some(id))? {
            Submission::Existing(receipt) => {
                return Ok(Submitted {
                    receipt,
                    result: None,
                });
            }
            Submission::New(pending) => pending,
        };
        let result = input.await;
        let receipt = match &result {
            Ok(report) => {
                pending.accepted(report.tier);
                pending.finish()
            }
            Err(failure) => pending.failed(failure.kind),
        };
        Ok(Submitted {
            receipt,
            result: Some(result),
        })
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

    /// Only a screen invitation was supplied. Desktop computers may
    /// share that identity with a native host. Phones never do.
    pub fn screen_invitation_only(&self) -> bool {
        self.has_desktop() && (self.implied || self.inner.remote.is_none())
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
        self.inner.sessions.native_operators(None);
        self.interrupt_steps();
        if let Some(peer) = self.inner.exchange.get() {
            peer.close();
        }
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
                link.viewer.input_state().reason
                    == Some(pb_mapper_desktop_viewer::ViewerReason::Revoked)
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
                            self.inner.sessions.native_operators(None);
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
            self.inner.sessions.native_operators(None);
        }
        if matches!(result, Err(CallError::Denied(DenyReason::Revoked)))
            || matches!(&result, Err(CallError::Remote(failure)) if failure.kind == FailureKind::Revoked)
        {
            self.revoke();
            return result;
        }
        let mut state = self.state();
        if let Err(CallError::Remote(error)) = &result
            && matches!(
                error.kind,
                FailureKind::SecureDesktop | FailureKind::Stale | FailureKind::ControlDenied
            )
        {
            if error.kind == FailureKind::SecureDesktop {
                state.picture_problem = Some(crate::PictureState::SecureDesktop);
            }
            // A focus or permission round trip must not resurrect a
            // previously rejected target, even if its bounds match again.
            state.needs_picture = true;
            state
                .captures
                .retain(|(_, shot)| !matches!(shot.source, Source::Native { .. }));
            state.elements.clear();
        }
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

    /// A remembered Android screen and the phone's agent host always
    /// use separate identities. Never probe that second identity again
    /// while the current desktop has positively identified the phone.
    fn phone_screen_only(&self) -> bool {
        self.implied
            && self.state().link.as_ref().is_some_and(|link| {
                let input = link.viewer.input_state();
                input.state != pb_mapper_desktop_viewer::ViewerState::Stopped
                    && input.host_os == Some(pb_mapper_desktop_proto::protocol::HostOs::Android)
            })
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
        if via == Via::Auto && expected.is_none() && self.phone_screen_only() {
            return Ok(Err(
                "Android screen control. Add the phone's AI agents invitation for native tools."
                    .into(),
            ));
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
                    let mut report = self.type_plain(text).await.map_err(|failure| {
                        if failure.kind == FailureKind::Revoked {
                            failure
                        } else {
                            Failure::new(
                                FailureKind::Partial,
                                "the field was clicked; check how much text was entered",
                            )
                        }
                    })?;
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
        let (id, meta, bytes) =
            self.with_capture(capture, |id, shot| (id, shot.meta, shot.bytes.clone()))?;
        let reading = tokio::task::spawn_blocking(move || {
            ocr::recognize(&bytes, meta.width, meta.height, query.as_deref())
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
