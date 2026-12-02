//! Desktop protocol v2 (ALPN `pb-mapper/desktop/2`): one JSON record per
//! message; only `HostMessage::Video` and `HostMessage::CursorShape` are
//! followed by one payload record (`wire.rs`). Every message and struct
//! rejects unknown fields, and every enum variant is a struct variant or wraps
//! one strict struct (`State`, `Stats`, `CursorShape`), because serde ignores
//! extra fields on an internally tagged unit variant. A v2.x peer sends a new
//! message, field or value only after the other side listed the matching
//! capability.
use crate::{
    CursorKind, CursorShape, Display, InputEvent, KeyframeReason, QualityPreset, VideoCodec,
    VideoLimits,
    modes::{MAX_SIDE, ModeList},
};
use serde::{Deserialize, Serialize};

/// How long either end waits on one read or write of the transport before
/// it takes the transport for dead.
pub const IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
/// The largest payload record one message carries.
pub const MAX_PAYLOAD: usize = 4 * 1024 * 1024;

/// The viewer writes at least a `Ping` this often; silence this long is a
/// dead transport to the host.
pub const HOST_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
/// How often a host sends `Stats`.
pub const STATS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
/// How long `Accepted` waits for a new backend to describe itself: which
/// display it captures, what it can do and, for a viewer that decodes H.265,
/// whether it encodes H.265; the viewer waits 5 s for `Accepted`. A slower
/// answer leaves that session on H.264, its first IDR budgeted for the
/// viewer's bounds, with the capabilities its launcher falls back to.
pub const BACKEND_ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
/// The input events the host's lane holds: at least the viewer's input
/// queue, since a full viewer burst can arrive during one backend call.
pub const LANE_CAPACITY: usize = 512;
/// How long a presented frame keeps input admitted after it was produced.
pub const PRESENTED_FRESH: std::time::Duration = std::time::Duration::from_secs(2);
/// Produced frames remembered for validation; 2 s at 120 fps.
pub const RECENT_FRAMES: usize = 256;
const _: () = assert!(
    RECENT_FRAMES as u64 >= PRESENTED_FRESH.as_secs() * crate::video::MAX_FPS as u64,
    "the ledger remembers every frame that can still be fresh"
);

/// The operating system a host runs on, which it lists as a capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HostOs {
    Windows,
    Macos,
    Linux,
    Android,
}
impl HostOs {
    /// The capability value a host on this OS lists; a viewer that does not
    /// know it ignores it.
    pub fn capability(self) -> &'static str {
        match self {
            Self::Windows => "os_windows",
            Self::Macos => "os_macos",
            Self::Linux => "os_linux",
            Self::Android => "os_android",
        }
    }
    /// The OS a host's capability value names.
    pub fn from_capability(value: &str) -> Option<Self> {
        [Self::Windows, Self::Macos, Self::Linux, Self::Android]
            .into_iter()
            .find(|os| os.capability() == value)
    }
}

/// The host captures and injects on a Windows backend that can lock it. The
/// v2.0 host advertises nothing else: it cannot tell, before thread C builds
/// the backend, whether the privileged helper (`secure_desktop`) captures.
pub const CAPABILITY_LOCK: &str = "lock";
/// The viewer reads `Stats::encoder_dwell_ms`; a host writes it to no other.
pub const CAPABILITY_ENCODER_DWELL: &str = "encoder_dwell";
/// The viewer reads `Cursor::input_sequence`; a host writes it to no other.
pub const CAPABILITY_CURSOR_SEQUENCE: &str = "cursor_sequence";
/// From a viewer: it can decode `VideoCodec::H265`. A host that can encode it
/// then answers `Accepted { codec: h265 }`; no other host ever sees the
/// value, which is never in `codecs`.
pub const CAPABILITY_H265: &str = "h265";
/// From a viewer: `limits.max_fps` is a frame rate its user chose, which
/// replaces every quality preset's own ceiling for the session.
pub const CAPABILITY_FPS_OVERRIDE: &str = "fps_override";
/// Both ways: this end speaks display modes. A host lists it when its
/// backend can change its display's mode; a viewer that listed it reads
/// `StateRecord::modes`, `DisplayModeFailed` and `DisplayChanging`, and
/// sends `DisplayMode` and `RestoreDisplayMode` only to a host that did.
pub const CAPABILITY_DISPLAY_MODE: &str = "display_mode";
/// From a host: it injects `Input::PhysicalKey`. A viewer sends that input
/// to no other host.
pub const CAPABILITY_PHYSICAL_KEYS: &str = "physical_keys";
/// Both ways: this end speaks pointer shapes. A host lists it when its
/// backend reports them; only when both listed it does the host write
/// `CursorShape` and `Cursor::shape`.
pub const CAPABILITY_CURSOR_SHAPE: &str = "cursor_shape";
/// Both ways: this end speaks peer cursors. Only when both listed it does
/// the host write `PeerCursor`.
pub const CAPABILITY_PEER_CURSORS: &str = "peer_cursors";
/// Both ways: this end speaks arrival times. Only when both listed it does
/// the viewer write `Received::at_us` and `ProbeEcho::at_us`, and the host
/// write `StatsRecord::forward_queue_ms` and `reverse_queue_ms`.
pub const CAPABILITY_ARRIVAL_TIME: &str = "arrival_time";
/// Both ways: this end speaks keyframe sequences. Only when both listed it
/// does the viewer write `Keyframe::after_seq`.
pub const CAPABILITY_KEYFRAME_SEQ: &str = "keyframe_seq";
/// From a host: it injects `Input::Scroll`, 1/120 of a notch at a time. A
/// viewer sends that input to no other host.
pub const CAPABILITY_WHEEL_HIRES: &str = "wheel_hires";
/// Both ways: this end speaks standby sessions. Only when both listed it
/// does the host write `Accepted::ticket`, and only to a host whose
/// `Accepted` listed it does the viewer write `Authenticate::standby_for`.
pub const CAPABILITY_STANDBY: &str = "standby";
/// Both ways: this end speaks remote lock-screen wake and password unlock.
/// Only when both listed it may the viewer write `ViewerMessage::Unlock`, and
/// only then does the host write `NoticeCode::UnlockFailed`.
pub const CAPABILITY_UNLOCK: &str = "unlock";
/// Both ways: this end speaks display switching. A host lists it when its
/// backend can share another of its displays within the session; only when
/// both listed it does the host write `StateRecord::displays` and
/// `NoticeCode::DisplaySwitchFailed`, and may the viewer write
/// `ViewerMessage::SelectDisplay`.
pub const CAPABILITY_DISPLAY_SWITCH: &str = "display_switch";
pub const MAX_CAPABILITIES: usize = 16;
pub const UNLOCK_PASSWORD_MAX: usize = 256;
/// Displays a `StateRecord::displays` lists at most.
pub const MAX_DISPLAYS: usize = 16;
/// The longest `Display::name` a display list carries, in bytes: a macOS
/// display's UUID and a Windows device name are far shorter.
pub const DISPLAY_NAME_MAX: usize = 256;

/// Viewers a host serves at once.
pub const MAX_VIEWERS: usize = 4;
/// Other viewers' pointers a viewer can see at once.
pub const MAX_PEER_CURSORS: usize = MAX_VIEWERS - 1;

/// The shape slots of a session. A `CursorShape` defines or overwrites one;
/// the host chooses which, and a viewer keeps exactly this many, so neither
/// table grows and nothing is ever evicted by message.
pub const CURSOR_SLOTS: usize = 64;

/// A shape slot: a number below `CURSOR_SLOTS`, any other a protocol error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct ShapeSlot(u8);
impl ShapeSlot {
    pub fn new(index: usize) -> Option<Self> {
        u8::try_from(index)
            .ok()
            .filter(|index| usize::from(*index) < CURSOR_SLOTS)
            .map(Self)
    }
    pub fn index(self) -> usize {
        self.0.into()
    }
}
impl TryFrom<u8> for ShapeSlot {
    type Error = &'static str;
    fn try_from(index: u8) -> Result<Self, Self::Error> {
        Self::new(index.into()).ok_or("cursor shape slot out of bounds")
    }
}
impl From<ShapeSlot> for u8 {
    fn from(slot: ShapeSlot) -> Self {
        slot.0
    }
}

/// A viewer slot in a multi-viewer host room (`0..MAX_VIEWERS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct PeerSlot(u8);
impl PeerSlot {
    pub const FIRST: Self = Self(0);

    pub fn new(index: usize) -> Option<Self> {
        u8::try_from(index)
            .ok()
            .filter(|index| usize::from(*index) < MAX_VIEWERS)
            .map(Self)
    }
    pub fn index(self) -> usize {
        self.0.into()
    }
}
impl TryFrom<u8> for PeerSlot {
    type Error = &'static str;
    fn try_from(index: u8) -> Result<Self, Self::Error> {
        Self::new(index.into()).ok_or("peer cursor slot out of bounds")
    }
}
impl From<PeerSlot> for u8 {
    fn from(slot: PeerSlot) -> Self {
        slot.0
    }
}

/// A peer cursor palette index (`0..MAX_VIEWERS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct PeerColor(u8);
impl PeerColor {
    pub fn new(index: usize) -> Option<Self> {
        u8::try_from(index)
            .ok()
            .filter(|index| usize::from(*index) < MAX_VIEWERS)
            .map(Self)
    }
    pub fn as_u8(self) -> u8 {
        self.0
    }
}
impl TryFrom<u8> for PeerColor {
    type Error = &'static str;
    fn try_from(index: u8) -> Result<Self, Self::Error> {
        Self::new(index.into()).ok_or("peer cursor color out of bounds")
    }
}
impl From<PeerColor> for u8 {
    fn from(color: PeerColor) -> Self {
        color.0
    }
}

/// A lock-screen password carried by [`ViewerMessage::Unlock`]: 1..=256 UTF-8
/// bytes with no line breaks or NUL, redacted in `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct UnlockSecret(String);
impl UnlockSecret {
    pub fn new(password: String) -> Result<Self, &'static str> {
        if password.is_empty() || password.len() > UNLOCK_PASSWORD_MAX {
            return Err("unlock password length out of bounds");
        }
        if password.chars().any(|ch| matches!(ch, '\r' | '\n' | '\0')) {
            return Err("unlock password contains forbidden control character");
        }
        Ok(Self(password))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for UnlockSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("\"[redacted]\"")
    }
}
impl TryFrom<String> for UnlockSecret {
    type Error = &'static str;
    fn try_from(password: String) -> Result<Self, Self::Error> {
        Self::new(password)
    }
}
impl From<UnlockSecret> for String {
    fn from(secret: UnlockSecret) -> Self {
        secret.0
    }
}

/// The host's displays, as `StateRecord::displays` carries them: 1..=16, each
/// of a size within the protocol's bounds and a name of at most 256 bytes, no
/// two with one id. Decoding refuses any other list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Display>", into = "Vec<Display>")]
pub struct DisplayList(Vec<Display>);
impl DisplayList {
    pub fn new(displays: Vec<Display>) -> Result<Self, &'static str> {
        if !(1..=MAX_DISPLAYS).contains(&displays.len()) {
            return Err("display list length out of bounds");
        }
        if !displays.iter().all(Self::carries) {
            return Err("display out of bounds");
        }
        if displays
            .iter()
            .enumerate()
            .any(|(at, display)| displays[..at].iter().any(|other| other.id == display.id))
        {
            return Err("display listed twice");
        }
        Ok(Self(displays))
    }
    /// What a host's backend listed, as far as a list carries it: the
    /// displays of a size the protocol takes, the first 16 of them; `None`
    /// when none is left.
    pub fn listed(mut displays: Vec<Display>) -> Option<Self> {
        displays.retain(Self::carries);
        let mut unique = Vec::with_capacity(displays.len().min(MAX_DISPLAYS));
        for display in displays {
            if unique.len() == MAX_DISPLAYS {
                break;
            }
            if !unique.iter().any(|kept: &Display| kept.id == display.id) {
                unique.push(display);
            }
        }
        Self::new(unique).ok()
    }
    /// A display of a size within the protocol's bounds and a short name.
    fn carries(display: &Display) -> bool {
        let side = 1..=MAX_SIDE;
        side.contains(&display.width)
            && side.contains(&display.height)
            && display.name.len() <= DISPLAY_NAME_MAX
    }
    pub fn as_slice(&self) -> &[Display] {
        &self.0
    }
    pub fn get(&self, id: u32) -> Option<&Display> {
        self.0.iter().find(|display| display.id == id)
    }
}
impl TryFrom<Vec<Display>> for DisplayList {
    type Error = &'static str;
    fn try_from(displays: Vec<Display>) -> Result<Self, Self::Error> {
        Self::new(displays)
    }
}
impl From<DisplayList> for Vec<Display> {
    fn from(list: DisplayList) -> Self {
        list.0
    }
}

/// Capability lists hold at most 16 values of `[a-z0-9_]{1,32}`. A receiver
/// ignores values it does not know, but a malformed list is a protocol error.
pub fn valid_capabilities(capabilities: &[String]) -> bool {
    capabilities.len() <= MAX_CAPABILITIES
        && capabilities.iter().all(|value| {
            (1..=32).contains(&value.len())
                && value
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        })
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ViewerMessage {
    /// First and only first message. The host answers `Accepted` or `Rejected`.
    Authenticate {
        /// The 43-character base64url form of the invitation's 32-byte token.
        token: String,
        /// One or two codecs, in the viewer's preference order; never
        /// `h265`, which is the capability of that name.
        codecs: Vec<VideoCodec>,
        /// Constant for the session.
        limits: VideoLimits,
        /// The initial preset.
        quality: QualityPreset,
        /// The v2.0 viewer sends none.
        capabilities: Vec<String>,
        /// The `Accepted::ticket` of this viewer's live session: this one
        /// is its standby, which starts paused, holds no slot of its own
        /// and takes that session's place when the viewer resumes it. Only
        /// to a host that listed `standby`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standby_for: Option<String>,
    },
    /// Cumulative transport receipt: every `Video` with `seq` up to this one was
    /// fully read. Send credit only; it grants, renews or proves nothing about
    /// input.
    Received {
        seq: u64,
        /// When the viewer finished reading `seq`'s `Video`, its payload
        /// included, in microseconds since its session began. Only to a host
        /// that listed `arrival_time`, and an observation, never authority.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_us: Option<u64>,
    },
    /// Echo of `HostMessage::Probe`, written by the viewer's network task.
    ProbeEcho {
        nonce: u64,
        /// When the viewer finished reading the probe, on the clock of
        /// `Received::at_us`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_us: Option<u64>,
    },
    /// The newest frame actually presented and validated by the viewer's
    /// `VideoSink`. Input authorisation only.
    Presented { generation: u64, frame_id: u64 },
    Keyframe {
        reason: KeyframeReason,
        /// The last `Video` seq the viewer had read when it asked, sent only
        /// while predicted frames are of no use to it before the next IDR:
        /// the host then stops sending them until it admits an IDR, unless it
        /// admitted one after this seq. Only to a host that listed
        /// `keyframe_seq`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_seq: Option<u64>,
    },
    /// 1..=120: a runtime limit, separate from `limits`.
    FpsCap { fps: u32 },
    /// Live: never a reconnect, never an encoder rebuild.
    Quality { preset: QualityPreset },
    /// The viewer is hidden: the host ends control and stops capture.
    Pause {},
    /// The host forces an IDR and restarts its QoS startup. On a standby
    /// session it is the promotion: the standby takes its live session's
    /// place, which ends.
    Resume {},
    /// Sent on change: resets the host's RTT baseline.
    Path { route: Route },
    /// Ordered input lane.
    Control { enabled: bool },
    /// Ordered input lane.
    Release {},
    /// Ordered input lane; includes `Input::Lock`.
    Input { event: InputEvent },
    /// Only after `PING_IDLE` without any other message.
    Ping {},
    /// Ordered input lane: change the host display's mode to one it listed
    /// in `StateRecord::modes`. Only to a host that listed `display_mode`.
    DisplayMode { width: u32, height: u32 },
    /// Ordered input lane: back to the display's original mode. Only to a
    /// host that listed `display_mode`.
    RestoreDisplayMode {},
    /// Ordered input lane: wake a locked host display and enter its login
    /// password without requiring a fresh video frame. Only to a host that
    /// listed `unlock`.
    Unlock { password: UnlockSecret },
    /// Ordered input lane: share the host display `id`, one it listed in
    /// `StateRecord::displays`, in place of the one it shares now. Only to a
    /// host that listed `display_switch`.
    SelectDisplay { id: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Direct,
    RelayTcp,
    RelayQuic,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostMessage {
    Accepted {
        codec: VideoCodec,
        limits: VideoLimits,
        nominal_fps: u32,
        quality: QualityPreset,
        capabilities: Vec<String>,
        /// What a standby of this session presents in
        /// `Authenticate::standby_for`: the base64url form of 32 random
        /// bytes, the same for the session and every standby that takes its
        /// place. Only to a viewer that listed `standby`, and never to a
        /// standby.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket: Option<String>,
    },
    /// Written only after the token check, within a 1 s timeout, then close.
    Rejected {
        reason: RejectReason,
    },
    State(StateRecord),
    /// Followed by exactly one payload record (an Annex B access unit or a JPEG).
    Video {
        /// 1, 2, 3 … per session, assigned at admission.
        seq: u64,
        generation: u64,
        /// Monotonic for the session, never reused.
        frame_id: u64,
        keyframe: bool,
        /// A re-encode of an unchanged picture: the liveness repeat of a
        /// static desktop, a keyframe of one, or, from a host whose encoder
        /// refines, a refinement repeat of a picture that just stopped
        /// changing, which sharpens it. Presented as any unit; not a new
        /// picture for frame rates.
        duplicate: bool,
        width: u32,
        height: u32,
        pts_us: u64,
        /// Encoder submit to socket write start: encode, hand-off and credit wait.
        host_us: u32,
    },
    Cursor {
        generation: u64,
        x: i32,
        y: i32,
        visible: bool,
        /// The sequence of the last input the host had taken off its lane,
        /// applied or not, when it sampled the pointer: below the viewer's
        /// newest move, the report predates that move. Only to a viewer that
        /// listed `cursor_sequence`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_sequence: Option<u64>,
        /// The pointer's shape: a slot a `CursorShape` defined earlier in
        /// the session. Only when both ends listed `cursor_shape`. A viewer
        /// takes it from every report, whether or not it takes the position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shape: Option<ShapeSlot>,
    },
    /// Defines a pointer shape in its slot, followed by exactly one payload
    /// record: its straight RGBA8 bitmap. Only when both ends listed
    /// `cursor_shape`, and before the first `Cursor` naming that slot.
    CursorShape(ShapeRecord),
    /// Another controlling viewer's pointer, in the display's physical pixels.
    /// Only when both ends listed `peer_cursors`.
    PeerCursor {
        generation: u64,
        peer: PeerSlot,
        color: PeerColor,
        x: i32,
        y: i32,
        visible: bool,
    },
    /// 1, 2, 3 …; one outstanding at a time, in stream order.
    Probe {
        nonce: u64,
    },
    /// Every `STATS_INTERVAL`; also the host-to-viewer liveness.
    Stats(StatsRecord),
    Notice {
        code: NoticeCode,
        message: String,
    },
    /// Final and best effort (`STOP_WRITE_TIMEOUT`).
    Stopped {
        reason: StopReason,
        message: String,
    },
}

/// What a `Stats` message carries.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatsRecord {
    pub capture_fps: f32,
    pub pace_fps: u32,
    pub target_fps: u32,
    /// 0 = no viewer cap.
    pub fps_cap: u32,
    /// Expected: bits per frame × pace.
    pub bitrate: u32,
    pub encoder_bitrate: u32,
    pub sent_bitrate: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rtt_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_delay_ms: Option<u32>,
    pub ack_queue_ms: u32,
    /// The receipts' queue toward the viewer, from its arrival times: the
    /// median over the ack queue's receipts. Only to a viewer that listed
    /// `arrival_time`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_queue_ms: Option<u32>,
    /// The receipts' queue on their way back: the median of the newest three.
    /// Only to a viewer that listed `arrival_time`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverse_queue_ms: Option<u32>,
    /// The median time a unit stayed in the encoder, from submit to output,
    /// over the last second. Only to a viewer that listed `encoder_dwell`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder_dwell_ms: Option<u32>,
    pub dropped_frames: u64,
    /// Ticks skipped for transport backpressure or a full encoder.
    pub skipped_ticks: u64,
    pub keyframes: u64,
    pub frames: u64,
    pub bytes: u64,
    pub adaptation: Adaptation,
    pub rate_model: RateModel,
    pub gop: u32,
}

/// What a `State` message carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateRecord {
    pub state: SessionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<StateReason>,
    /// Human text; a UI keys off `reason`.
    pub message: String,
    pub control_allowed: bool,
    pub controlling: bool,
    pub generation: u64,
    /// Physical pixels: the input space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<Display>,
    pub desktop: DesktopKind,
    /// The encoded size of this generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoSize>,
    /// The display's modes, as they are in this generation. Only to a
    /// viewer that listed `display_mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<ModeList>,
    /// Every display the host could share, the one it shares (`display`)
    /// among them: what `SelectDisplay` may name. Only when both ends listed
    /// `display_switch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub displays: Option<DisplayList>,
}

/// What a `CursorShape` message carries: the slot it defines and the shape
/// but its bitmap, which the payload record holds. Each side is
/// 1..=`CursorShape::MAX_SIDE` and the hotspot lies inside; decoding refuses
/// anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UncheckedShapeRecord")]
pub struct ShapeRecord {
    pub id: ShapeSlot,
    pub kind: CursorKind,
    pub hot_x: u16,
    pub hot_y: u16,
    pub width: u16,
    pub height: u16,
}
impl ShapeRecord {
    /// The record that defines `shape` in `id`.
    pub fn new(id: ShapeSlot, shape: &CursorShape) -> Self {
        let side = |value: u32| u16::try_from(value).unwrap_or(u16::MAX);
        let (hot_x, hot_y) = shape.hotspot();
        Self {
            id,
            kind: shape.kind(),
            hot_x: side(hot_x),
            hot_y: side(hot_y),
            width: side(shape.width()),
            height: side(shape.height()),
        }
    }
    /// The length its payload must have.
    pub fn payload_len(&self) -> usize {
        CursorShape::bytes(self.width.into(), self.height.into())
    }
    /// The shape it defines, with its payload.
    pub fn shape(&self, rgba: &[u8]) -> std::io::Result<CursorShape> {
        CursorShape::new(
            self.kind,
            self.width.into(),
            self.height.into(),
            (self.hot_x.into(), self.hot_y.into()),
            rgba,
        )
    }
}
/// A `ShapeRecord` as it arrives, before its bounds are checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UncheckedShapeRecord {
    id: ShapeSlot,
    kind: CursorKind,
    hot_x: u16,
    hot_y: u16,
    width: u16,
    height: u16,
}
impl TryFrom<UncheckedShapeRecord> for ShapeRecord {
    type Error = &'static str;
    fn try_from(record: UncheckedShapeRecord) -> Result<Self, Self::Error> {
        let UncheckedShapeRecord {
            id,
            kind,
            hot_x,
            hot_y,
            width,
            height,
        } = record;
        let side = 1..=CursorShape::MAX_SIDE;
        if !side.contains(&width.into())
            || !side.contains(&height.into())
            || hot_x >= width
            || hot_y >= height
        {
            return Err("cursor shape out of bounds");
        }
        Ok(Self {
            id,
            kind,
            hot_x,
            hot_y,
            width,
            height,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    Denied,
    Busy,
    InvalidRequest,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Connecting,
    Streaming,
    Paused,
    CaptureUnavailable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateReason {
    SecureDesktop,
    HelperUnavailable,
    CaptureFailed,
    InputFailed,
    ControlDenied,
    InputCongestion,
    StalePresentation,
    DisplayLost,
    /// Capture failed within the settle window of a display mode change.
    /// Only to a viewer that listed `display_mode`.
    DisplayChanging,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopKind {
    Ordinary,
    Secure,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoSize {
    pub width: u32,
    pub height: u32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adaptation {
    #[default]
    Startup,
    Steady,
    Raising,
    LoweringFps,
    LoweringBitrate,
    Unresponsive,
    Paused,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateModel {
    #[default]
    Nominal,
    Timestamp,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeCode {
    Locked,
    LockFailed,
    /// A display mode change or restore was refused, or failed. Only to a
    /// viewer that listed `display_mode`.
    DisplayModeFailed,
    /// Waking and unlocking a locked host failed, or was refused. Only to a
    /// viewer that listed `unlock`.
    UnlockFailed,
    /// A display switch was refused, or failed. Only when both ends listed
    /// `display_switch`.
    DisplaySwitchFailed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    HostStopped,
    HostEnded,
    Restarting,
    Revoked,
    CaptureFailed,
    ProtocolError,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Button, Input, Key};
    use serde_json::{Value, json};

    /// Serialise, parse back and serialise again: the JSON must not change.
    fn round_trip<T: Serialize + serde::de::DeserializeOwned>(message: &T) -> Value {
        let first = serde_json::to_value(message).unwrap();
        let parsed: T = serde_json::from_value(first.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), first);
        first
    }

    /// The same JSON with one more field must be rejected.
    fn rejects_extra_field<T: serde::de::DeserializeOwned>(mut value: Value) {
        value["unexpected"] = json!(1);
        assert!(serde_json::from_value::<T>(value).is_err());
    }

    fn event(input: Input) -> InputEvent {
        InputEvent {
            generation: 2,
            frame_id: 7,
            sequence: 9,
            input,
        }
    }

    #[test]
    fn strict_parsing() {
        let limits = VideoLimits::for_viewer(60.0);
        let viewer = [
            ViewerMessage::Authenticate {
                token: "t".repeat(43),
                codecs: vec![VideoCodec::H264, VideoCodec::Jpeg],
                limits,
                quality: QualityPreset::Balanced,
                capabilities: vec![],
                standby_for: None,
            },
            ViewerMessage::Received {
                seq: 3,
                at_us: None,
            },
            ViewerMessage::Received {
                seq: 4,
                at_us: Some(1_250_000),
            },
            ViewerMessage::ProbeEcho {
                nonce: 1,
                at_us: None,
            },
            ViewerMessage::ProbeEcho {
                nonce: 2,
                at_us: Some(u64::MAX),
            },
            ViewerMessage::Presented {
                generation: 2,
                frame_id: 7,
            },
            ViewerMessage::Keyframe {
                reason: KeyframeReason::DecoderError,
                after_seq: None,
            },
            ViewerMessage::Keyframe {
                reason: KeyframeReason::Gap,
                after_seq: Some(41),
            },
            ViewerMessage::FpsCap { fps: 30 },
            ViewerMessage::Quality {
                preset: QualityPreset::Smooth,
            },
            ViewerMessage::Pause {},
            ViewerMessage::Resume {},
            ViewerMessage::Path {
                route: Route::RelayQuic,
            },
            ViewerMessage::Control { enabled: true },
            ViewerMessage::Release {},
            ViewerMessage::Input {
                event: event(Input::Button {
                    button: Button::Left,
                    down: true,
                    drag_start: true,
                }),
            },
            ViewerMessage::Input {
                event: event(Input::Key {
                    key: Key::Digit7,
                    down: false,
                }),
            },
            ViewerMessage::Input {
                event: event(Input::Lock {}),
            },
            ViewerMessage::Input {
                event: event(Input::PhysicalKey {
                    usage: 0xE1,
                    down: true,
                }),
            },
            ViewerMessage::Ping {},
            ViewerMessage::DisplayMode {
                width: 1920,
                height: 1080,
            },
            ViewerMessage::RestoreDisplayMode {},
            ViewerMessage::SelectDisplay { id: 69_734_208 },
        ];
        for message in &viewer {
            rejects_extra_field::<ViewerMessage>(round_trip(message));
        }
        let host = [
            HostMessage::Accepted {
                codec: VideoCodec::H264,
                limits,
                nominal_fps: 60,
                quality: QualityPreset::Quality,
                capabilities: vec![CAPABILITY_LOCK.into(), "secure_desktop".into()],
                ticket: None,
            },
            HostMessage::Rejected {
                reason: RejectReason::Busy,
            },
            HostMessage::State(StateRecord {
                state: SessionState::CaptureUnavailable,
                reason: Some(StateReason::SecureDesktop),
                message: "secure desktop".into(),
                control_allowed: true,
                controlling: false,
                generation: 4,
                display: Some(Display {
                    id: 1,
                    name: "main".into(),
                    x: -1920,
                    y: 0,
                    width: 1920,
                    height: 1080,
                }),
                desktop: DesktopKind::Secure,
                video: Some(VideoSize {
                    width: 1280,
                    height: 720,
                }),
                modes: Some(ModeList {
                    current: crate::Mode {
                        width: 1920,
                        height: 1080,
                    },
                    original: crate::Mode {
                        width: 2560,
                        height: 1440,
                    },
                    supported: vec![crate::Mode {
                        width: 1920,
                        height: 1080,
                    }],
                }),
                displays: Some(
                    DisplayList::new(vec![
                        Display {
                            id: 1,
                            name: "main".into(),
                            x: -1920,
                            y: 0,
                            width: 1920,
                            height: 1080,
                        },
                        Display {
                            id: 2,
                            name: "37D8832A-2D66-02CA-B9F7-8F30A301B230".into(),
                            x: 0,
                            y: 0,
                            width: 3840,
                            height: 2160,
                        },
                    ])
                    .unwrap(),
                ),
            }),
            HostMessage::Video {
                seq: 1,
                generation: 4,
                frame_id: 11,
                keyframe: true,
                duplicate: false,
                width: 1280,
                height: 720,
                pts_us: 16_666,
                host_us: 4_000,
            },
            HostMessage::Cursor {
                generation: 4,
                x: -3,
                y: 8,
                visible: true,
                input_sequence: Some(12),
                shape: ShapeSlot::new(CURSOR_SLOTS - 1),
            },
            HostMessage::CursorShape(ShapeRecord {
                id: ShapeSlot::new(3).unwrap(),
                kind: CursorKind::ResizeNwse,
                hot_x: 0,
                hot_y: 255,
                width: 1,
                height: 256,
            }),
            HostMessage::PeerCursor {
                generation: 4,
                peer: PeerSlot::new(1).unwrap(),
                color: PeerColor::new(2).unwrap(),
                x: 120,
                y: 340,
                visible: true,
            },
            HostMessage::Probe { nonce: 2 },
            HostMessage::Stats(StatsRecord {
                capture_fps: 59.5,
                pace_fps: 60,
                target_fps: 60,
                fps_cap: 0,
                bitrate: 4_000_000,
                encoder_bitrate: 4_000_000,
                sent_bitrate: 3_900_000,
                rtt_ms: Some(40),
                base_rtt_ms: None,
                queue_delay_ms: Some(2),
                ack_queue_ms: 0,
                forward_queue_ms: Some(1),
                reverse_queue_ms: Some(300),
                encoder_dwell_ms: Some(3),
                dropped_frames: 0,
                skipped_ticks: 1,
                keyframes: 1,
                frames: 60,
                bytes: 500_000,
                adaptation: Adaptation::Steady,
                rate_model: RateModel::Nominal,
                gop: u32::MAX,
            }),
            HostMessage::Notice {
                code: NoticeCode::LockFailed,
                message: "access denied".into(),
            },
            HostMessage::Notice {
                code: NoticeCode::DisplayModeFailed,
                message: "the remote resolution is still changing".into(),
            },
            HostMessage::Notice {
                code: NoticeCode::UnlockFailed,
                message: "incorrect Mac login password".into(),
            },
            HostMessage::Notice {
                code: NoticeCode::DisplaySwitchFailed,
                message: "the remote computer no longer has that display".into(),
            },
            HostMessage::Stopped {
                reason: StopReason::HostEnded,
                message: String::new(),
            },
        ];
        for message in &host {
            rejects_extra_field::<HostMessage>(round_trip(message));
        }

        let unlock = ViewerMessage::Unlock {
            password: UnlockSecret::new("S3cr3t!Pass".into()).unwrap(),
        };
        assert!(!format!("{unlock:?}").contains("S3cr3t!Pass"));
        rejects_extra_field::<ViewerMessage>(round_trip(&unlock));
        for bad in [
            "".to_owned(),
            "a\nb".to_owned(),
            "x".repeat(UNLOCK_PASSWORD_MAX + 1),
        ] {
            assert!(
                serde_json::from_value::<ViewerMessage>(json!({"op": "unlock", "password": bad}))
                    .is_err()
            );
        }

        // drag_start is omitted when false, and absent means false.
        let press = |drag_start| {
            serde_json::to_value(Input::Button {
                button: Button::Left,
                down: true,
                drag_start,
            })
            .unwrap()
        };
        assert_eq!(press(true)["drag_start"], true);
        assert_eq!(
            press(false),
            json!({"kind": "button", "button": "left", "down": true})
        );
        assert!(matches!(
            serde_json::from_value(press(false)).unwrap(),
            Input::Button {
                drag_start: false,
                ..
            }
        ));

        // Nested structs, unknown ops and unknown values fail in both directions.
        let mut nested = serde_json::to_value(&viewer[0]).unwrap();
        nested["limits"]["bitrate"] = json!(1);
        assert!(serde_json::from_value::<ViewerMessage>(nested).is_err());
        let mut nested = serde_json::to_value(&viewer[15]).unwrap();
        assert_eq!(nested["op"], "input");
        nested["event"]["input"]["unexpected"] = json!(true);
        assert!(serde_json::from_value::<ViewerMessage>(nested).is_err());
        // An arrival time and a keyframe's seq are left out when absent, as
        // a host that never listed them reads these messages, and absent
        // means none.
        for (message, golden) in [
            (&viewer[1], json!({"op": "received", "seq": 3})),
            (
                &viewer[2],
                json!({"op": "received", "seq": 4, "at_us": 1_250_000}),
            ),
            (&viewer[3], json!({"op": "probe_echo", "nonce": 1})),
            (
                &viewer[6],
                json!({"op": "keyframe", "reason": "decoder_error"}),
            ),
            (
                &viewer[7],
                json!({"op": "keyframe", "reason": "gap", "after_seq": 41}),
            ),
        ] {
            assert_eq!(serde_json::to_value(message).unwrap(), golden);
        }
        assert!(matches!(
            serde_json::from_value(json!({"op": "received", "seq": 3})).unwrap(),
            ViewerMessage::Received {
                seq: 3,
                at_us: None
            }
        ));
        assert!(
            serde_json::from_value::<ViewerMessage>(json!({"op": "probe", "nonce": 1})).is_err()
        );
        assert!(serde_json::from_value::<HostMessage>(json!({"t": "status"})).is_err());
        assert!(
            serde_json::from_value::<HostMessage>(
                json!({"t": "rejected", "reason": "maybe_later"})
            )
            .is_err()
        );
        // A shape slot, a side or a hotspot out of bounds is no message.
        let shape = serde_json::to_value(&host[5]).unwrap();
        assert_eq!(shape["t"], "cursor_shape");
        for (field, value) in [
            ("id", json!(CURSOR_SLOTS)),
            ("height", json!(CursorShape::MAX_SIDE + 1)),
            ("hot_y", json!(256)),
            ("kind", json!("spinner")),
        ] {
            let mut broken = shape.clone();
            broken[field] = value;
            assert!(
                serde_json::from_value::<HostMessage>(broken).is_err(),
                "{field}"
            );
        }
        let mut cursor = serde_json::to_value(&host[4]).unwrap();
        cursor["shape"] = json!(CURSOR_SLOTS);
        assert!(serde_json::from_value::<HostMessage>(cursor).is_err());
        let peer_cursor = serde_json::to_value(&host[6]).unwrap();
        assert_eq!(peer_cursor["t"], "peer_cursor");
        for field in ["peer", "color"] {
            let mut broken = peer_cursor.clone();
            broken[field] = json!(MAX_VIEWERS);
            assert!(
                serde_json::from_value::<HostMessage>(broken).is_err(),
                "{field}"
            );
        }

        assert!(valid_capabilities(&[
            "lock".into(),
            "secure_desktop".into()
        ]));
        assert!(!valid_capabilities(&["Lock".into()]));
        assert!(!valid_capabilities(&vec!["a".into(); MAX_CAPABILITIES + 1]));
    }

    /// A ticket and a standby's claim are left out when absent, so a peer
    /// that never listed `standby` reads `Accepted` and `Authenticate` as it
    /// always did, and absent means none. Present, each round-trips, and
    /// the messages still refuse a field they do not know.
    #[test]
    fn standby_fields_are_left_out_unless_set() {
        let limits = VideoLimits::for_viewer(60.0);
        let authenticate = |standby_for| ViewerMessage::Authenticate {
            token: "t".repeat(43),
            codecs: vec![VideoCodec::H264],
            limits,
            quality: QualityPreset::Balanced,
            capabilities: vec![CAPABILITY_STANDBY.into()],
            standby_for,
        };
        let accepted = |ticket| HostMessage::Accepted {
            codec: VideoCodec::H264,
            limits,
            nominal_fps: 60,
            quality: QualityPreset::Balanced,
            capabilities: vec![CAPABILITY_STANDBY.into()],
            ticket,
        };
        let plain = serde_json::to_value(authenticate(None)).unwrap();
        assert!(plain.get("standby_for").is_none(), "{plain}");
        let plain = serde_json::to_value(accepted(None)).unwrap();
        assert!(plain.get("ticket").is_none(), "{plain}");
        let ticket = "k".repeat(43);
        let claim = round_trip(&authenticate(Some(ticket.clone())));
        assert_eq!(claim["standby_for"], json!(ticket));
        rejects_extra_field::<ViewerMessage>(claim);
        let granted = round_trip(&accepted(Some(ticket.clone())));
        assert_eq!(granted["ticket"], json!(ticket));
        rejects_extra_field::<HostMessage>(granted);
        let mut old = serde_json::to_value(accepted(None)).unwrap();
        old.as_object_mut().unwrap().remove("ticket");
        assert!(matches!(
            serde_json::from_value(old).unwrap(),
            HostMessage::Accepted { ticket: None, .. }
        ));
    }

    /// A state without displays leaves the field out, as a viewer that never
    /// listed `display_switch` reads it. A list is 1..=16 displays of sizes
    /// within bounds, short names and distinct ids, and decoding refuses
    /// any other; what a backend lists is cut to such a list.
    #[test]
    fn display_lists_are_bounded_and_left_out_unless_set() {
        let display = |id: u32| Display {
            id,
            name: format!("display-{id}"),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let record = StateRecord {
            state: SessionState::Streaming,
            reason: None,
            message: String::new(),
            control_allowed: true,
            controlling: true,
            generation: 1,
            display: Some(display(1)),
            desktop: DesktopKind::Ordinary,
            video: None,
            modes: None,
            displays: None,
        };
        let plain = serde_json::to_value(HostMessage::State(record.clone())).unwrap();
        assert!(plain.get("displays").is_none(), "{plain}");

        let state = |displays: Value| {
            let mut state = plain.clone();
            state["displays"] = displays;
            serde_json::from_value::<HostMessage>(state)
        };
        let listed = |count: u32| json!((1..=count).map(display).collect::<Vec<_>>());
        assert!(state(listed(2)).is_ok());
        assert!(state(listed(MAX_DISPLAYS as u32)).is_ok());
        assert!(state(listed(0)).is_err());
        assert!(state(listed(MAX_DISPLAYS as u32 + 1)).is_err());
        for (field, value) in [
            ("width", json!(0)),
            ("name", json!("x".repeat(DISPLAY_NAME_MAX + 1))),
            ("id", json!(1)),
            ("unexpected", json!(true)),
        ] {
            let mut displays = listed(2);
            displays[1][field] = value;
            assert!(state(displays).is_err(), "{field}");
        }

        let empty = Display {
            width: 0,
            ..display(30)
        };
        let cut = DisplayList::listed(
            [display(1), empty.clone(), display(1)]
                .into_iter()
                .chain((2..=20).map(display))
                .collect(),
        )
        .unwrap();
        let ids: Vec<u32> = cut.as_slice().iter().map(|display| display.id).collect();
        assert_eq!(ids, (1..=16).collect::<Vec<_>>());
        assert_eq!(cut.get(30), None);
        assert!(DisplayList::listed(vec![empty]).is_none());
    }

    /// `Stats` as peers of every v2 version read it: the tag first, the
    /// fields in their order, and an absent optional figure left out.
    #[test]
    fn stats_keep_their_wire_bytes() {
        let full = HostMessage::Stats(StatsRecord {
            capture_fps: 59.5,
            pace_fps: 60,
            target_fps: 50,
            fps_cap: 45,
            bitrate: 4_000_000,
            encoder_bitrate: 3_800_000,
            sent_bitrate: 3_900_000,
            rtt_ms: Some(40),
            base_rtt_ms: Some(35),
            queue_delay_ms: Some(2),
            ack_queue_ms: 1,
            forward_queue_ms: Some(1),
            reverse_queue_ms: Some(300),
            encoder_dwell_ms: Some(3),
            dropped_frames: 4,
            skipped_ticks: 5,
            keyframes: 6,
            frames: 60,
            bytes: 500_000,
            adaptation: Adaptation::LoweringFps,
            rate_model: RateModel::Timestamp,
            gop: u32::MAX,
        });
        let sparse = HostMessage::Stats(StatsRecord {
            capture_fps: 0.0,
            pace_fps: 1,
            target_fps: 2,
            fps_cap: 0,
            bitrate: 3,
            encoder_bitrate: 4,
            sent_bitrate: 5,
            rtt_ms: None,
            base_rtt_ms: None,
            queue_delay_ms: None,
            ack_queue_ms: 6,
            forward_queue_ms: None,
            reverse_queue_ms: None,
            encoder_dwell_ms: None,
            dropped_frames: 7,
            skipped_ticks: 8,
            keyframes: 9,
            frames: 10,
            bytes: 11,
            adaptation: Adaptation::Startup,
            rate_model: RateModel::Nominal,
            gop: 0,
        });
        for (message, golden) in [
            (
                full,
                r#"{"t":"stats","capture_fps":59.5,"pace_fps":60,"target_fps":50,"fps_cap":45,"bitrate":4000000,"encoder_bitrate":3800000,"sent_bitrate":3900000,"rtt_ms":40,"base_rtt_ms":35,"queue_delay_ms":2,"ack_queue_ms":1,"forward_queue_ms":1,"reverse_queue_ms":300,"encoder_dwell_ms":3,"dropped_frames":4,"skipped_ticks":5,"keyframes":6,"frames":60,"bytes":500000,"adaptation":"lowering_fps","rate_model":"timestamp","gop":4294967295}"#,
            ),
            (
                sparse,
                r#"{"t":"stats","capture_fps":0.0,"pace_fps":1,"target_fps":2,"fps_cap":0,"bitrate":3,"encoder_bitrate":4,"sent_bitrate":5,"ack_queue_ms":6,"dropped_frames":7,"skipped_ticks":8,"keyframes":9,"frames":10,"bytes":11,"adaptation":"startup","rate_model":"nominal","gop":0}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&message).unwrap(), golden);
            let read: HostMessage = serde_json::from_str(golden).unwrap();
            assert_eq!(serde_json::to_string(&read).unwrap(), golden);
        }
    }
}
