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

use crate::desktop::{DesktopLink, Shown};
use crate::ocr::{self, TextBox};
use crate::remote::{CallError, Remote};
use bytes::Bytes;
use pb_mapper_client::sdk::{Client, ConnectOptions};
use pb_mapper_computer_proto::{
    Action, CaptureMeta, ComputerInvitation, DenyReason, Empty, ExecReply, ExecRequest, Failure,
    FailureKind, FocusRequest, HostInfo, ImageFormat, InputReply, InputRequest, JobOutputReply,
    JobOutputRequest, JobRef, JobsReply, LaunchReply, LaunchRequest, ListDirReply, ListDirRequest,
    MouseButton, Point, ReadFileReply, ReadFileRequest, Rect, Request, ScreenshotReply,
    ScreenshotRequest, SpawnReply, SpawnRequest, UiActReply, UiActRequest, UiAction, UiTree,
    UiTreeRequest, WindowInfo, WindowsReply, WindowsRequest, WriteFileReply, WriteFileRequest,
};
use pb_mapper_desktop_proto::Invitation;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// The computer service on the host: accessibility and native input.
    Native,
    /// The remote desktop session.
    Desktop,
}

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
    source: Source,
    meta: CaptureMeta,
    bytes: Bytes,
}

/// The path a capture came by, and what its pixels stay bound to.
#[derive(Debug, Clone)]
enum Source {
    Native,
    /// The remote desktop, showing this display and desktop.
    Desktop {
        shown: Shown,
    },
}

impl Source {
    fn tier(&self) -> Tier {
        match self {
            Self::Native => Tier::Native,
            Self::Desktop { .. } => Tier::Desktop,
        }
    }
}

#[derive(Default)]
struct State {
    next: u32,
    captures: VecDeque<(u32, Capture)>,
    /// Element bounds of the trees the host still keeps (its last
    /// `SNAPSHOTS`), for a click when accessibility cannot act.
    elements: VecDeque<HashMap<String, Rect>>,
    native_paused: Option<Instant>,
}

pub struct Driver {
    client: Client,
    connect: ConnectOptions,
    remote: Option<Remote>,
    desktop_invitation: Option<Invitation>,
    desktop: tokio::sync::Mutex<Option<Arc<DesktopLink>>>,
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
            remote: computer.map(|invitation| Remote::new(client.clone(), invitation, connect)),
            client,
            connect,
            desktop_invitation: desktop,
            desktop: tokio::sync::Mutex::new(None),
            state: Mutex::new(State::default()),
        })
    }

    pub fn remote(&self) -> Option<&Remote> {
        self.remote.as_ref()
    }

    pub fn has_desktop(&self) -> bool {
        self.desktop_invitation.is_some()
    }

    /// Whether it holds a live connection now: to the computer service, or
    /// a remote desktop session that has not stopped. Making a driver
    /// connects nothing, and one being connected is not connected yet.
    pub fn connected(&self) -> bool {
        self.remote.as_ref().is_some_and(Remote::connected)
            || self
                .desktop
                .try_lock()
                .is_ok_and(|link| link.as_ref().is_some_and(|link| link.alive()))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn native<T: DeserializeOwned>(
        &self,
        request: Request,
        data: &[u8],
        wait: Duration,
    ) -> Result<(T, Bytes), CallError> {
        let Some(remote) = &self.remote else {
            return Err(CallError::Remote(Failure::unsupported(
                "no computer service is configured, only the remote desktop: this needs the computer service",
            )));
        };
        let result = remote.call(&request, data, wait).await;
        let mut state = self.state();
        match &result {
            Err(CallError::Transport { .. }) => {
                state.native_paused = Some(Instant::now() + NATIVE_PAUSE)
            }
            Ok(_) => state.native_paused = None,
            Err(_) => {}
        }
        result
    }

    /// Whether the desktop may do what the native path failed with. A
    /// request that may have reached the host before its connection broke
    /// is done again only when doing it twice changes nothing (`repeatable`):
    /// keys or text sent twice would be typed twice.
    fn falls_back(error: &CallError, repeatable: bool) -> bool {
        match error {
            CallError::Transport { sent, .. } => !sent || repeatable,
            CallError::Denied(DenyReason::Busy) => true,
            CallError::Remote(failure) => matches!(
                failure.kind,
                FailureKind::SecureDesktop
                    | FailureKind::PermissionDenied
                    | FailureKind::Unsupported
                    | FailureKind::Busy
            ),
            CallError::IdentityChanged | CallError::Denied(_) | CallError::Protocol(_) => false,
        }
    }

    /// The native path's answer, or why to use the desktop instead.
    async fn try_native<T: DeserializeOwned>(
        &self,
        via: Via,
        request: Request,
        repeatable: bool,
        wait: Duration,
    ) -> Result<Result<(T, Bytes), String>, Failure> {
        let desktop = self.has_desktop();
        if via == Via::Desktop {
            return Ok(Err("the remote desktop was asked for".into()));
        }
        if self.remote.is_none() {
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
        match self.native(request, &[], wait).await {
            Ok(answer) => Ok(Ok(answer)),
            Err(error) if via == Via::Auto && desktop && Self::falls_back(&error, repeatable) => {
                Ok(Err(error.into_failure().to_string()))
            }
            Err(error) => Err(error.into_failure()),
        }
    }

    async fn desktop(&self) -> Result<Arc<DesktopLink>, Failure> {
        let invitation = self.desktop_invitation.as_ref().ok_or_else(|| {
            Failure::unsupported("no remote desktop is configured for the fallback")
        })?;
        let mut slot = self.desktop.lock().await;
        if let Some(link) = slot.as_ref()
            && link.alive()
        {
            return Ok(Arc::clone(link));
        }
        let link = Arc::new(DesktopLink::connect(&self.client, invitation, self.connect).await?);
        *slot = Some(Arc::clone(&link));
        Ok(link)
    }

    fn keep(
        &self,
        source: Source,
        meta: CaptureMeta,
        format: ImageFormat,
        bytes: Bytes,
        fallback: Option<String>,
    ) -> Shot {
        let tier = source.tier();
        let mut state = self.state();
        state.next += 1;
        let capture = state.next;
        state.captures.push_back((
            capture,
            Capture {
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
            tier,
            format,
            bytes,
            width: meta.width,
            height: meta.height,
            fallback,
        }
    }

    fn capture(&self, id: Option<u32>) -> Result<(u32, Capture), Failure> {
        let state = self.state();
        match id {
            Some(id) => state
                .captures
                .iter()
                .find(|(kept, _)| *kept == id)
                .cloned()
                .ok_or_else(|| {
                    Failure::new(
                        FailureKind::Stale,
                        format!("capture {id} is gone; take a new screenshot"),
                    )
                }),
            None => state.captures.back().cloned().ok_or_else(|| {
                Failure::invalid("take a screenshot first: x and y are pixels of a screenshot")
            }),
        }
    }

    // ---- screen ----

    pub async fn screenshot(&self, request: ScreenshotRequest, via: Via) -> Result<Shot, Failure> {
        let reason = match self
            .try_native::<ScreenshotReply>(via, Request::Screenshot(request), true, GUI_WAIT)
            .await?
        {
            Ok((reply, bytes)) => {
                return Ok(self.keep(Source::Native, reply.meta, reply.format, bytes, None));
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
            .picture()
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
            Source::Desktop { shown },
            meta,
            ImageFormat::Jpeg,
            frame.bytes,
            fallback,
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
                .unanchored(Action::Scroll { at: None, dx, dy }, |link| async move {
                    link.scroll(None, dx, dy).await
                })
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
            Source::Native => {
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
                let request = Request::Input(InputRequest {
                    actions: vec![action],
                });
                match self.native::<InputReply>(request, &[], GUI_WAIT).await {
                    Ok(_) => Ok(ActionReport::new(Tier::Native, "input", None)),
                    Err(error) if self.has_desktop() && Self::falls_back(&error, false) => {
                        let failure = error.into_failure();
                        Err(Failure::new(
                            failure.kind,
                            format!(
                                "{}; capture {id} came from the computer service, so take a new screenshot: it will come through the remote desktop",
                                failure.message
                            ),
                        ))
                    }
                    Err(error) => Err(error.into_failure()),
                }
            }
            Source::Desktop { shown } => {
                let link = self.desktop().await?;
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
                    Gesture::Scroll { at, dx, dy } => {
                        link.scroll(at.map(|at| (&shown, at)), dx, dy).await?
                    }
                }
                Ok(ActionReport::new(
                    Tier::Desktop,
                    "remote desktop input",
                    None,
                ))
            }
        }
    }

    /// An action without coordinates: native, else the remote desktop.
    async fn unanchored<F, Fut>(&self, action: Action, desktop: F) -> Result<ActionReport, Failure>
    where
        F: FnOnce(Arc<DesktopLink>) -> Fut,
        Fut: Future<Output = Result<(), Failure>>,
    {
        let request = Request::Input(InputRequest {
            actions: vec![action],
        });
        match self
            .try_native::<InputReply>(Via::Auto, request, false, GUI_WAIT)
            .await?
        {
            Ok(_) => Ok(ActionReport::new(Tier::Native, "input", None)),
            Err(reason) => {
                let link = self
                    .desktop()
                    .await
                    .map_err(|failure| joined(&reason, failure))?;
                desktop(link)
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
                    let bounds = self.element_bounds(&element)?;
                    let mut report = self.click_screen(bounds.center(), button, count).await?;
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

    fn element_bounds(&self, element: &str) -> Result<Rect, Failure> {
        let state = self.state();
        let known = state
            .elements
            .iter()
            .find_map(|tree| tree.get(element).copied());
        known.ok_or_else(|| {
            Failure::new(
                FailureKind::Stale,
                format!("{element} has no known bounds; read the tree again"),
            )
        })
    }

    /// A click at a screen-space point, natively.
    async fn click_screen(
        &self,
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
        self.native::<InputReply>(request, &[], GUI_WAIT)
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
        self.unanchored(Action::Keys { chord }, |link| async move {
            link.chord(&for_desktop).await
        })
        .await
    }

    pub async fn type_text(
        &self,
        text: String,
        element: Option<String>,
    ) -> Result<ActionReport, Failure> {
        if let Some(element) = element {
            let set = UiActRequest {
                element: element.clone(),
                action: UiAction::SetValue,
                value: Some(text.clone()),
            };
            match self
                .native::<UiActReply>(Request::UiAct(set), &[], GUI_WAIT)
                .await
            {
                Ok((reply, _)) => {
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
                    let bounds = self.element_bounds(&element)?;
                    self.click_screen(bounds.center(), MouseButton::Left, 1)
                        .await?;
                    let mut report = self.type_plain(text).await?;
                    report.fallback =
                        Some(format!("{reason}; clicked the field and typed instead"));
                    return Ok(report);
                }
                Err(error) => return Err(error.into_failure()),
            }
        }
        self.type_plain(text).await
    }

    async fn type_plain(&self, text: String) -> Result<ActionReport, Failure> {
        let for_desktop = text.clone();
        self.unanchored(Action::Type { text }, |link| async move {
            link.text(&for_desktop).await
        })
        .await
    }

    // ---- accessibility and text ----

    pub async fn ui_tree(&self, request: UiTreeRequest) -> Result<UiTree, Failure> {
        let (tree, _) = self
            .native::<UiTree>(Request::UiTree(request), &[], GUI_WAIT)
            .await
            .map_err(|error| {
                let failure = error.into_failure();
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
            .filter_map(|node| Some((node.id.clone(), node.bounds?)))
            .collect();
        let mut state = self.state();
        state.elements.push_back(bounds);
        while state.elements.len() > SNAPSHOTS {
            state.elements.pop_front();
        }
        Ok(tree)
    }

    pub async fn ui_act(&self, request: UiActRequest) -> Result<ActionReport, Failure> {
        let action = request.action;
        let element = request.element.clone();
        match self
            .native::<UiActReply>(Request::UiAct(request), &[], GUI_WAIT)
            .await
        {
            Ok((reply, _)) => {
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
                let bounds = self.element_bounds(&element).map_err(|_| failure.clone())?;
                let button = if action == UiAction::ShowMenu {
                    MouseButton::Right
                } else {
                    MouseButton::Left
                };
                let mut report = self.click_screen(bounds.center(), button, 1).await?;
                report.fallback = Some(failure.to_string());
                Ok(report)
            }
            Err(error) => Err(error.into_failure()),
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

    // ---- the native path only ----

    async fn only_native<T: DeserializeOwned>(
        &self,
        request: Request,
        data: &[u8],
        wait: Duration,
    ) -> Result<(T, Bytes), Failure> {
        self.native(request, data, wait)
            .await
            .map_err(CallError::into_failure)
    }

    pub async fn info(&self) -> Result<HostInfo, Failure> {
        Ok(self.only_native(Request::Info, &[], GUI_WAIT).await?.0)
    }

    pub async fn windows(&self, request: WindowsRequest) -> Result<Vec<WindowInfo>, Failure> {
        Ok(self
            .only_native::<WindowsReply>(Request::Windows(request), &[], GUI_WAIT)
            .await?
            .0
            .windows)
    }

    pub async fn focus(&self, request: FocusRequest) -> Result<(), Failure> {
        self.only_native::<Empty>(Request::Focus(request), &[], GUI_WAIT)
            .await
            .map(drop)
    }

    pub async fn launch(&self, request: LaunchRequest) -> Result<LaunchReply, Failure> {
        Ok(self
            .only_native(Request::Launch(request), &[], GUI_WAIT)
            .await?
            .0)
    }

    pub async fn exec(&self, request: ExecRequest) -> Result<ExecReply, Failure> {
        let timeout = request
            .timeout_ms
            .unwrap_or(pb_mapper_computer_proto::DEFAULT_EXEC_TIMEOUT_MS)
            .min(pb_mapper_computer_proto::MAX_EXEC_TIMEOUT_MS);
        let wait = Duration::from_millis(timeout) + Duration::from_secs(30);
        Ok(self.only_native(Request::Exec(request), &[], wait).await?.0)
    }

    pub async fn spawn(&self, request: SpawnRequest) -> Result<SpawnReply, Failure> {
        Ok(self
            .only_native(Request::Spawn(request), &[], WORK_WAIT)
            .await?
            .0)
    }

    pub async fn jobs(&self) -> Result<JobsReply, Failure> {
        Ok(self.only_native(Request::Jobs, &[], WORK_WAIT).await?.0)
    }

    pub async fn job_output(&self, request: JobOutputRequest) -> Result<JobOutputReply, Failure> {
        Ok(self
            .only_native(Request::JobOutput(request), &[], WORK_WAIT)
            .await?
            .0)
    }

    pub async fn job_kill(&self, job: u32) -> Result<(), Failure> {
        self.only_native::<Empty>(Request::JobKill(JobRef { job }), &[], WORK_WAIT)
            .await
            .map(drop)
    }

    pub async fn read_file(
        &self,
        request: ReadFileRequest,
    ) -> Result<(ReadFileReply, Bytes), Failure> {
        self.only_native(Request::ReadFile(request), &[], WORK_WAIT)
            .await
    }

    pub async fn write_file(
        &self,
        request: WriteFileRequest,
        data: &[u8],
    ) -> Result<WriteFileReply, Failure> {
        Ok(self
            .only_native(Request::WriteFile(request), data, WORK_WAIT)
            .await?
            .0)
    }

    pub async fn list_dir(&self, request: ListDirRequest) -> Result<ListDirReply, Failure> {
        Ok(self
            .only_native(Request::ListDir(request), &[], WORK_WAIT)
            .await?
            .0)
    }

    /// Both paths as they stand, connecting the desktop if it is configured.
    pub async fn status(&self) -> serde_json::Value {
        let native = match &self.remote {
            None => serde_json::json!({ "configured": false }),
            Some(remote) => match self.info().await {
                Ok(info) => {
                    serde_json::json!({ "service": remote.invitation().service, "info": info })
                }
                Err(failure) => {
                    serde_json::json!({ "service": remote.invitation().service, "error": failure.to_string() })
                }
            },
        };
        let desktop = match &self.desktop_invitation {
            None => serde_json::json!({ "configured": false }),
            Some(invitation) => match self.desktop().await {
                Ok(link) => {
                    serde_json::json!({ "service": invitation.service, "session": link.describe() })
                }
                Err(failure) => {
                    serde_json::json!({ "service": invitation.service, "error": failure.to_string() })
                }
            },
        };
        serde_json::json!({ "computer_service": native, "remote_desktop": desktop })
    }

    pub async fn close(&self) {
        if let Some(link) = self.desktop.lock().await.take() {
            link.close().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_never_left_or_changes_nothing_is_done_again() {
        let broken = |sent| CallError::Transport {
            error: std::io::ErrorKind::BrokenPipe.into(),
            sent,
        };
        // Never sent: the desktop may do it.
        assert!(Driver::falls_back(&broken(false), false));
        // Sent, then the connection broke: keys might already be typed.
        assert!(!Driver::falls_back(&broken(true), false));
        // A screenshot taken twice changes nothing.
        assert!(Driver::falls_back(&broken(true), true));
        let host = |kind| CallError::Remote(Failure::new(kind, "x"));
        assert!(Driver::falls_back(&host(FailureKind::SecureDesktop), false));
        assert!(!Driver::falls_back(
            &host(FailureKind::InvalidRequest),
            true
        ));
        assert!(!Driver::falls_back(&CallError::IdentityChanged, true));
    }
}
