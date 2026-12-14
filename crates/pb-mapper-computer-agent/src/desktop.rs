//! The fallback: the same machine's remote desktop, viewed headless. The
//! viewer asks for JPEG pictures, which need no decoder; a thread keeps the
//! newest one and reports each presented, which is what keeps input
//! authorised. Input goes in the desktop's own vocabulary, in display
//! pixels mapped from picture fractions.

use bytes::Bytes;
use pb_mapper_client::sdk::{Client, ConnectOptions};
use pb_mapper_computer_proto::{Chord, Failure, FailureKind, KeyName, MouseButton};
use pb_mapper_desktop_proto::{
    Button, DesktopKind, Display, HostOs, Input, Invitation, Key, KeyframeReason, VideoCodec,
};
use pb_mapper_desktop_viewer::{ConnectError, DesktopView, InputError, Pull, Viewer, ViewerState};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::{sync::watch, time::timeout};

/// Inputs the viewer takes in one call.
const BATCH: usize = 16;
/// How old a picture may be and still stand for the screen when nothing
/// newer came: the host sends one at least this often while it streams.
const RECENT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(crate) struct Frame {
    pub bytes: Bytes,
    pub width: u32,
    pub height: u32,
    pub at: Instant,
    pub frame_id: u64,
    /// The session generation the picture belongs to.
    pub generation: u64,
}

/// The picture a gesture's pixels are in: its size, and the display and
/// desktop it showed. Pixels of another display, resolution or desktop (a
/// UAC prompt, a lock screen) would land somewhere else, so they are
/// refused.
#[derive(Debug, Clone)]
pub(crate) struct Shown {
    pub width: u32,
    pub height: u32,
    pub(crate) display: Option<Display>,
    desktop: DesktopKind,
    pub revision: Option<u64>,
    pub generation: u64,
}

fn changed() -> Failure {
    Failure::new(
        FailureKind::Stale,
        "the remote desktop shows another display or desktop than that screenshot did: take a new one",
    )
}

/// A live desktop session used as the agent's fallback.
pub struct DesktopLink {
    pub(crate) viewer: Arc<Viewer>,
    latest: watch::Receiver<Option<Frame>>,
    /// Serialize observation and input. The sole permitted change in
    /// generation is the one induced by our own first control request.
    /// It applies to all unexpired captures from that uninterrupted view.
    transition: tokio::sync::Mutex<Option<(u64, u64)>>,
}

fn connect_failure(error: ConnectError) -> Failure {
    let kind = match error {
        ConnectError::IdentityChanged | ConnectError::Denied => FailureKind::PermissionDenied,
        ConnectError::Busy => FailureKind::Busy,
        ConnectError::Room(failure) => match failure.reason {
            pb_mapper_desktop_proto::AdmissionReason::RoomFull => FailureKind::RoomFull,
            pb_mapper_desktop_proto::AdmissionReason::NoCommonCodec => FailureKind::NoCommonCodec,
            pb_mapper_desktop_proto::AdmissionReason::RoomRestarting => FailureKind::RoomRestarting,
            pb_mapper_desktop_proto::AdmissionReason::ControlDenied => FailureKind::ControlDenied,
        },
        ConnectError::VersionMismatch => FailureKind::Unsupported,
        ConnectError::Transport(_) | ConnectError::Cancelled => FailureKind::Unreachable,
        ConnectError::InvalidRequest | ConnectError::Protocol(_) => FailureKind::Failed,
    };
    Failure::new(kind, format!("the remote desktop: {error}"))
}

fn input_failure(error: InputError) -> Failure {
    let kind = match error {
        InputError::NotFresh | InputError::Congestion => FailureKind::Busy,
        InputError::NotControlling => FailureKind::PermissionDenied,
        InputError::Closed => FailureKind::Unreachable,
        InputError::Invalid(_) => FailureKind::InvalidRequest,
        InputError::NotOffered => FailureKind::Unsupported,
    };
    Failure::new(
        kind,
        format!("the remote desktop refused the input: {error}"),
    )
}

impl DesktopLink {
    pub async fn connect(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
    ) -> Result<Self, Failure> {
        let viewer = Viewer::connect_stills(client, invitation, options)
            .await
            .map_err(|error| if matches!(error, ConnectError::Denied) && invitation.format() == pb_mapper_desktop_proto::invite::InvitationFormat::Agent {
                Failure::new(FailureKind::Revoked, "the agent invitation is no longer authorized; ask the owner to invite you again")
            } else if matches!(error, ConnectError::InvalidRequest) {
                Failure::new(FailureKind::LegacyVideo,
                    "this host declined on-demand stills. Upgrade it or open a single legacy video session from the app after checking for other viewers")
            } else { connect_failure(error) })?;
        Self::watch(viewer).await
    }

    pub(crate) async fn legacy(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
    ) -> Result<Self, Failure> {
        let viewer = Viewer::connect(
            client,
            invitation,
            options,
            pb_mapper_desktop_viewer::ViewerConfig::new(vec![VideoCodec::Jpeg]),
        )
        .await
        .map_err(connect_failure)?;
        Self::watch(viewer).await
    }

    async fn watch(viewer: Viewer) -> Result<Self, Failure> {
        let consumer = viewer
            .video_sink()
            .attach()
            .map_err(|e| Failure::failed(format!("cannot watch the remote desktop: {e}")))?;
        let (publish, latest) = watch::channel(None);
        std::thread::Builder::new()
            .name("pb-mapper-computer-frames".into())
            .spawn(move || {
                let mut capacity = 4 << 20;
                loop {
                    match consumer.next(Duration::from_millis(200), capacity) {
                        Pull::Unit(unit) => {
                            // The unit's size is the display's; the picture
                            // is fitted smaller, and its own header says how.
                            if unit.codec == VideoCodec::Jpeg
                                && let Some((width, height)) = jpeg_size(&unit.bytes)
                                && (1..=8192).contains(&width)
                                && (1..=8192).contains(&height)
                                && u64::from(width) * u64::from(height) <= 16_777_216
                            {
                                let frame = Frame {
                                    bytes: unit.bytes,
                                    width,
                                    height,
                                    at: Instant::now(),
                                    frame_id: unit.frame_id,
                                    generation: unit.generation,
                                };
                                // A woken reader may submit input immediately.
                                consumer.presented(unit.generation, unit.frame_id);
                                if publish.send(Some(frame)).is_err() {
                                    return;
                                }
                            }
                        }
                        Pull::NeedCapacity(needed) => capacity = needed,
                        Pull::Timeout | Pull::Paused => {}
                        Pull::Closed => return,
                    }
                }
            })
            .map_err(|e| Failure::failed(format!("cannot start the picture thread: {e}")))?;
        let mut link = Self {
            viewer: Arc::new(viewer),
            latest,
            transition: tokio::sync::Mutex::new(None),
        };
        if link
            .viewer
            .status()
            .capabilities
            .iter()
            .any(|c| c == pb_mapper_desktop_proto::protocol::CAPABILITY_STILLS)
        {
            return Ok(link);
        }
        // Legacy JPEG video starts without a request.
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5)
            && link.latest.borrow().is_none()
            && matches!(
                link.viewer.input_state().state,
                ViewerState::Connecting | ViewerState::Streaming
            )
        {
            if matches!(
                timeout(Duration::from_millis(20), link.latest.changed()).await,
                Ok(Err(_))
            ) {
                break;
            }
        }
        Ok(link)
    }

    pub fn alive(&self) -> bool {
        self.viewer.input_state().state != ViewerState::Stopped
    }

    /// What the session says of itself, for status.
    pub fn describe(&self) -> serde_json::Value {
        let status = self.viewer.status();
        serde_json::json!({
            "state": format!("{:?}", status.state).to_lowercase(),
            "message": status.message,
            "control_allowed": status.control_allowed,
            "access": status.access,
            "room": status.room,
            "controlling": status.controlling,
            "display": status.display.map(|d| format!("{} {}x{}", d.name, d.width, d.height)),
            "host_os": status.host_os.map(|os| format!("{os:?}").to_lowercase()),
        })
    }

    /// A picture taken after this call began, or the newest one when the
    /// screen sent nothing new within a moment, of the current generation
    /// either way; and what it shows.
    pub(crate) async fn picture(&self, fresh: bool) -> Result<(Frame, Shown), Failure> {
        let _observation = self.transition.lock().await;
        self.read_picture(fresh).await
    }

    async fn read_picture(&self, fresh: bool) -> Result<(Frame, Shown), Failure> {
        let asked = Instant::now();
        let request = self.viewer.request_still();
        if request.is_none() {
            self.viewer.request_keyframe(KeyframeReason::User);
        }
        let requested =
            |frame: &Frame| frame.at >= asked && request.is_none_or(|id| frame.frame_id >= id);
        let mut latest = self.latest.clone();
        loop {
            let waited = asked.elapsed();
            // Only legacy video can reuse a recent picture if no new frame
            // arrives. Never let it mask a stopped or unavailable screen.
            let reuse = !fresh && request.is_none() && waited > Duration::from_millis(700);
            let current = latest
                .borrow_and_update()
                .as_ref()
                .filter(|f| requested(f) || (reuse && f.at.elapsed() < RECENT))
                .cloned();
            if let Some(frame) = current {
                let status = self.viewer.status();
                if status.generation == frame.generation
                    && status.state != ViewerState::Stopped
                    && (requested(&frame) || status.state == ViewerState::Streaming)
                {
                    let shown = Shown {
                        width: frame.width,
                        height: frame.height,
                        display: status.display,
                        desktop: status.desktop,
                        revision: status.access.map(|a| a.revision),
                        generation: status.generation,
                    };
                    return Ok((frame, shown));
                }
            }
            let status = self.viewer.input_state();
            if status.state == ViewerState::Stopped || latest.has_changed().is_err() {
                if status.reason == Some(pb_mapper_desktop_viewer::ViewerReason::Revoked) {
                    return Err(Failure::new(
                        FailureKind::Revoked,
                        "the agent invitation was revoked",
                    ));
                }
                return Err(Failure::new(
                    FailureKind::Unreachable,
                    "the desktop session ended",
                ));
            }
            if waited > Duration::from_secs(6)
                || (waited > Duration::from_millis(700)
                    && status.state == ViewerState::CaptureUnavailable)
            {
                return Err(Failure::new(
                    if status.reason
                        == Some(pb_mapper_desktop_viewer::ViewerReason::StillUnsupported)
                    {
                        FailureKind::Unsupported
                    } else if status.reason
                        == Some(pb_mapper_desktop_viewer::ViewerReason::SecureDesktop)
                    {
                        FailureKind::SecureDesktop
                    } else {
                        FailureKind::Timeout
                    },
                    format!(
                        "the remote desktop sent no current picture: {}",
                        self.viewer.status().message
                    ),
                ));
            }
            // A new frame wakes us immediately. A state change such as
            // capture loss can arrive without a frame.
            let _ = timeout(Duration::from_millis(25), latest.changed()).await;
        }
    }

    /// Whether the screen still shows what `shown` did.
    fn showing(&self, shown: &Shown) -> Result<(), Failure> {
        if self
            .viewer
            .matches_target(shown.display.as_ref(), shown.desktop, shown.revision)
        {
            Ok(())
        } else {
            Err(changed())
        }
    }

    async fn control(&self) -> Result<(), Failure> {
        let status = self.viewer.input_state();
        if status
            .access
            .is_some_and(|a| a.collaboration.is_some() && !a.controls())
        {
            return Err(Failure::new(
                FailureKind::ControlDenied,
                "the agent is paused; wait for the owner and take a new screenshot",
            ));
        }
        if status.controlling {
            return Ok(());
        }
        if !status.control_allowed {
            return Err(Failure::new(
                FailureKind::Disabled,
                "the remote desktop is shared view-only: share it with control allowed",
            ));
        }
        let generation = status.generation;
        self.viewer
            .request_control(true)
            .map_err(|e| Failure::failed(format!("cannot ask for control: {e}")))?;
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_secs(5) {
            let status = self.viewer.input_state();
            if status.controlling {
                return Ok(());
            }
            if (status.generation != generation
                && status.reason == Some(pb_mapper_desktop_viewer::ViewerReason::ControlDenied))
                || !status.control_allowed
            {
                return Err(Failure::new(
                    FailureKind::ControlDenied,
                    "the host refused desktop control",
                ));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(Failure::new(
            FailureKind::PermissionDenied,
            "the remote desktop did not grant control",
        ))
    }

    /// A refresh for authorization must not silently adopt another
    /// capture, display, foreground interval or participant's turn.
    async fn send(
        &self,
        shown: Option<&Shown>,
        make: impl FnOnce(&DesktopView) -> Result<Vec<Input>, Failure>,
    ) -> Result<(), Failure> {
        let mut transition = self.transition.lock().await;
        let before = self.viewer.input_state();
        if !before.controlling {
            *transition = None;
        }
        if let Some(shown) = shown {
            self.showing(shown)?;
            if shown.generation != before.generation
                && *transition != Some((shown.generation, before.generation))
            {
                return Err(changed());
            }
        }
        let revision = before.access.map(|a| a.revision);
        self.control().await?;
        let granted = self.viewer.input_state();
        let generation = granted.generation;
        if generation != before.generation
            && (before.controlling || generation != before.generation.wrapping_add(1))
        {
            return Err(changed());
        }
        if !granted.fresh {
            self.read_picture(true).await?;
        }
        if let Some(shown) = shown {
            self.showing(shown)?;
        }
        let view = self.viewer.view();
        if view.generation != generation
            || self.viewer.input_state().access.map(|a| a.revision) != revision
        {
            return Err(changed());
        }
        if generation != before.generation {
            *transition = Some((before.generation, generation));
        }
        let inputs = make(&view)?;
        for (index, batch) in inputs.chunks(BATCH).enumerate() {
            let status = self.viewer.input_state();
            let result = if status.generation != generation
                || status.access.map(|a| a.revision) != revision
            {
                Err(changed())
            } else {
                self.viewer.input(generation, batch).map_err(input_failure)
            };
            if let Err(failure) = result {
                if index == 0 || failure.kind == FailureKind::Revoked {
                    return Err(failure);
                }
                let _ = self.viewer.release_input();
                return Err(Failure::new(
                    FailureKind::Partial,
                    "only part of the input was queued; inspect the desktop",
                ));
            }
        }
        Ok(())
    }

    fn point(view: &DesktopView, shown: &Shown, x: f64, y: f64) -> Result<Input, Failure> {
        if shown.display.as_ref().is_some_and(|display| {
            (display.width, display.height) != (view.display_width, view.display_height)
        }) {
            return Err(changed());
        }
        if !(0.0..f64::from(shown.width)).contains(&x)
            || !(0.0..f64::from(shown.height)).contains(&y)
        {
            return Err(Failure::invalid("the point is outside the picture"));
        }
        view.display_pixel(x, y, shown.width, shown.height)
            .ok_or_else(|| Failure::failed("the remote desktop has not described its display"))
    }

    fn button(button: MouseButton) -> Button {
        match button {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
        }
    }

    pub(crate) async fn click(
        &self,
        shown: &Shown,
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
    ) -> Result<(), Failure> {
        self.send(Some(shown), |view| {
            let mut inputs = vec![Self::point(view, shown, x, y)?];
            for _ in 0..count {
                for down in [true, false] {
                    inputs.push(Input::Button {
                        button: Self::button(button),
                        down,
                        drag_start: false,
                    });
                }
            }
            Ok(inputs)
        })
        .await
    }

    pub(crate) async fn moved(&self, shown: &Shown, x: f64, y: f64) -> Result<(), Failure> {
        self.send(Some(shown), |view| {
            Ok(vec![Self::point(view, shown, x, y)?])
        })
        .await
    }

    pub(crate) async fn drag(
        &self,
        shown: &Shown,
        from: (f64, f64),
        to: (f64, f64),
        button: MouseButton,
    ) -> Result<(), Failure> {
        self.send(Some(shown), |view| {
            let mut inputs = vec![
                Self::point(view, shown, from.0, from.1)?,
                Input::Button {
                    button: Self::button(button),
                    down: true,
                    drag_start: true,
                },
            ];
            for step in 1..=8 {
                let t = f64::from(step) / 8.0;
                inputs.push(Self::point(
                    view,
                    shown,
                    from.0 + (to.0 - from.0) * t,
                    from.1 + (to.1 - from.1) * t,
                )?);
            }
            inputs.push(Input::Button {
                button: Self::button(button),
                down: false,
                drag_start: false,
            });
            Ok(inputs)
        })
        .await
    }

    /// A scroll at a point of a picture, or where the pointer is.
    pub(crate) async fn scroll(
        &self,
        shown: Option<&Shown>,
        at: Option<(f64, f64)>,
        dx: i32,
        dy: i32,
    ) -> Result<(), Failure> {
        self.send(shown, |view| {
            let mut inputs = Vec::new();
            if let Some((shown, (x, y))) = shown.zip(at) {
                inputs.push(Self::point(view, shown, x, y)?);
            }
            inputs.push(Input::Wheel {
                horizontal: dx,
                vertical: dy,
            });
            Ok(inputs)
        })
        .await
    }

    pub(crate) async fn text(&self, shown: Option<&Shown>, text: &str) -> Result<(), Failure> {
        let chunks: Vec<Input> = Input::text_chunks(text).collect();
        self.send(shown, |_| Ok(chunks)).await
    }

    pub(crate) async fn chord(&self, shown: Option<&Shown>, chord: &str) -> Result<(), Failure> {
        let status = self.viewer.input_state();
        let mac = status.host_os == Some(HostOs::Macos);
        // Match the host's Android key bindings on both input paths.
        let chord = match (status.host_os, chord) {
            (Some(HostOs::Android), "back") => "escape",
            (Some(HostOs::Android), "home") => "meta+h",
            (Some(HostOs::Android), "recents") => "alt+tab",
            _ => chord,
        };
        let chord = Chord::parse(chord, mac).map_err(|e| Failure::invalid(e.to_string()))?;
        let inputs = if status.physical_keys {
            press_all(&physical_keys(chord), |usage, down| Input::PhysicalKey {
                usage,
                down,
            })
        } else {
            let keys = named_keys(chord).ok_or_else(|| {
                Failure::unsupported(
                    "the remote desktop takes this key only from a host offering physical keys",
                )
            })?;
            press_all(&keys, |key, down| Input::Key { key, down })
        };
        self.send(shown, |_| Ok(inputs)).await
    }

    pub async fn close(&self) {
        let _ = self.viewer.release_input();
        let _ = self.viewer.request_control(false);
        let _ = self.viewer.stop().await;
    }
}

/// A JPEG's size in pixels, from its first start-of-frame segment: what
/// decoding it takes, whatever its sender says of it.
pub fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    if bytes.get(..2)? != [0xff, 0xd8] {
        return None;
    }
    loop {
        let marker = *bytes.get(at + 1)?;
        if *bytes.get(at)? != 0xff {
            return None;
        }
        // Fill bytes and markers without a length.
        if marker == 0xff || (0xd0..=0xd8).contains(&marker) || marker == 0x01 {
            at += if marker == 0xff { 1 } else { 2 };
            continue;
        }
        let length = usize::from(u16::from_be_bytes([
            *bytes.get(at + 2)?,
            *bytes.get(at + 3)?,
        ]));
        // SOF0..SOF15, except DHT (C4), JPG (C8) and DAC (CC).
        if (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker) {
            let height = u16::from_be_bytes([*bytes.get(at + 5)?, *bytes.get(at + 6)?]);
            let width = u16::from_be_bytes([*bytes.get(at + 7)?, *bytes.get(at + 8)?]);
            return (width > 0 && height > 0).then_some((u32::from(width), u32::from(height)));
        }
        at += 2 + length;
    }
}

fn press_all<K: Copy>(keys: &[K], make: impl Fn(K, bool) -> Input) -> Vec<Input> {
    let mut inputs: Vec<Input> = keys.iter().map(|&key| make(key, true)).collect();
    inputs.extend(keys.iter().rev().map(|&key| make(key, false)));
    inputs
}

/// The chord's modifiers then its key, as HID usages.
fn physical_keys(chord: Chord) -> Vec<u16> {
    let mut usages = Vec::new();
    if chord.modifiers.ctrl {
        usages.push(0xe0);
    }
    if chord.modifiers.shift {
        usages.push(0xe1);
    }
    if chord.modifiers.alt {
        usages.push(0xe2);
    }
    if chord.modifiers.meta {
        usages.push(0xe3);
    }
    usages.extend(chord.key.map(KeyName::hid_usage));
    usages
}

/// The chord in the desktop's named keys, where it has them all.
fn named_keys(chord: Chord) -> Option<Vec<Key>> {
    let mut keys = Vec::new();
    if chord.modifiers.ctrl {
        keys.push(Key::Control);
    }
    if chord.modifiers.shift {
        keys.push(Key::Shift);
    }
    if chord.modifiers.alt {
        keys.push(Key::Alt);
    }
    if chord.modifiers.meta {
        keys.push(Key::Meta);
    }
    if let Some(name) = chord.key {
        keys.push(named_key(name)?);
    }
    Some(keys)
}

fn named_key(name: KeyName) -> Option<Key> {
    const LETTERS: [Key; 26] = [
        Key::A,
        Key::B,
        Key::C,
        Key::D,
        Key::E,
        Key::F,
        Key::G,
        Key::H,
        Key::I,
        Key::J,
        Key::K,
        Key::L,
        Key::M,
        Key::N,
        Key::O,
        Key::P,
        Key::Q,
        Key::R,
        Key::S,
        Key::T,
        Key::U,
        Key::V,
        Key::W,
        Key::X,
        Key::Y,
        Key::Z,
    ];
    const DIGITS: [Key; 10] = [
        Key::Digit0,
        Key::Digit1,
        Key::Digit2,
        Key::Digit3,
        Key::Digit4,
        Key::Digit5,
        Key::Digit6,
        Key::Digit7,
        Key::Digit8,
        Key::Digit9,
    ];
    const FUNCTIONS: [Key; 12] = [
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
    ];
    Some(match name {
        KeyName::Char(c @ 'a'..='z') => *LETTERS.get((c as u8 - b'a') as usize)?,
        KeyName::Char(c @ '0'..='9') => *DIGITS.get((c as u8 - b'0') as usize)?,
        KeyName::Char(_) | KeyName::CapsLock | KeyName::PrintScreen => return None,
        KeyName::F(n) => *FUNCTIONS.get(usize::from(n).checked_sub(1)?)?,
        KeyName::Enter => Key::Enter,
        KeyName::Tab => Key::Tab,
        KeyName::Space => Key::Space,
        KeyName::Escape => Key::Escape,
        KeyName::Backspace => Key::Backspace,
        KeyName::Delete => Key::Delete,
        KeyName::Insert => Key::Insert,
        KeyName::Home => Key::Home,
        KeyName::End => Key::End,
        KeyName::PageUp => Key::PageUp,
        KeyName::PageDown => Key::PageDown,
        KeyName::Up => Key::Up,
        KeyName::Down => Key::Down,
        KeyName::Left => Key::Left,
        KeyName::Right => Key::Right,
    })
}
