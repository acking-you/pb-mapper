//! State shared by one host session's tasks: B-recv and B-send (tokio) and the
//! desktop-bound worker thread C.
//!
//! Lock discipline: never hold two of `auth`, `idr`, the lane's queue or the
//! network task's credit and QoS locks at once; never hold any of them across
//! an `.await` or a backend call; keep each critical section O(1) or O(256).
use crate::{
    CursorShape,
    auth::AuthLedger,
    idr::IdrPolicy,
    lane::{InputLane, LaneCommand},
    outgoing::Outgoing,
    protocol::{
        DesktopKind, MAX_VIEWERS, NoticeCode, PeerColor, PeerSlot, SessionState, StateRecord,
    },
    scheduler::Wake,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

/// The host's control permission: bit 0 allows control, and every change
/// advances the epoch above it.
pub(crate) struct Policy {
    epoch: AtomicU64,
    pub activity: pb_mapper_desktop_proto::activity::Publisher,
    pub operators: pb_mapper_desktop_access::operators::Operators,
}
impl Policy {
    pub fn new(
        allow: bool,
        activity: pb_mapper_desktop_proto::activity::Publisher,
        operators: pb_mapper_desktop_access::operators::Operators,
    ) -> Self {
        Self {
            epoch: AtomicU64::new(u64::from(allow)),
            activity,
            operators,
        }
    }
    pub fn get(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
    pub fn allowed(&self) -> bool {
        self.get() & 1 != 0
    }
    pub fn set(&self, allow: bool) {
        // A revoke followed immediately by a grant still invalidates the old
        // input generation, even if both occur between capture iterations.
        self.operators.clear(None, None);
        self.activity.clear();
        let _ = self
            .epoch
            .try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
                Some(((old & !1) + 2) | u64::from(allow))
            });
    }
}

/// Both the GUI thread installing a primary and the receiver changing
/// its pause state contribute to one presence. A standby never watches.
#[derive(Default)]
struct Supervision {
    installed: bool,
    watching: Option<pb_mapper_desktop_access::Presence>,
}

pub(crate) struct SessionShared {
    supervision: parking_lot::Mutex<Supervision>,
    /// Session start, for the host status's `since_ms`.
    pub epoch: Instant,
    pub offered: crate::protocol::Codecs,
    pub room_info: bool,
    pub stills: bool,
    pub activity: bool,
    pub operator_cursors: bool,
    pub participant: AtomicU32,
    /// Latest requested JPEG. Thread C keeps the last one it served.
    pub still_request: AtomicU64,
    /// This viewer's slot in the shared room.
    pub slot: PeerSlot,
    pub cancel: CancellationToken,
    pub policy: Arc<Policy>,
    pub access: Option<pb_mapper_desktop_access::Permit>,
    pub scoped: bool,
    pub collaboration: bool,
    pub auth: parking_lot::Mutex<AuthLedger>,
    pub lane: InputLane,
    pub outgoing: Outgoing,
    pub idr: parking_lot::Mutex<IdrPolicy>,
    /// B tasks to C.
    pub targets: Targets,
    /// C to B-send and `Host::status`.
    pub state: tokio::sync::watch::Sender<EngineState>,
    /// C to B-send: the newest pointer report.
    pub cursor: tokio::sync::watch::Sender<Option<CursorReport>>,
    /// C to every B-send in the room: each controlling viewer's pointer.
    pub peer_cursors: Arc<tokio::sync::watch::Sender<PeerCursorSnapshot>>,
    /// C to B: the pace cap at the encoder's measured throughput, 0 for
    /// none (`worker::throughput`). C paces within it itself; the session's
    /// QoS takes it into the pace it expects and reports.
    pub encoder_cap: AtomicU32,
    /// Wakes C's waiter.
    pub wake: Wake,
}
/// Describe the common video decoders separately from the still subscribers.
pub(crate) fn room_info<'a>(
    sessions: impl Iterator<Item = &'a SessionShared>,
    codec: crate::VideoCodec,
    offered: crate::protocol::Codecs,
    stills: bool,
) -> crate::protocol::RoomInfo {
    let mut seats_free = MAX_VIEWERS as u8;
    let common = sessions
        .filter(|session| {
            seats_free = seats_free.saturating_sub(1);
            !session.stills
        })
        .map(|session| session.offered)
        .reduce(crate::protocol::Codecs::intersect);
    crate::protocol::RoomInfo {
        video: common.map(|_| codec),
        common,
        offered,
        seats_free,
        stills,
    }
}

impl SessionShared {
    pub fn sync_presence(&self, installed: Option<bool>) {
        let Some(permit) = self.access.as_ref() else {
            return;
        };
        let mut supervision = self.supervision.lock();
        if let Some(installed) = installed {
            supervision.installed = installed;
        }
        if supervision.installed
            && !self.targets.paused.load(Ordering::Acquire)
            && !self.cancel.is_cancelled()
        {
            supervision.watching.get_or_insert_with(|| {
                if self.collaboration {
                    permit.presence()
                } else {
                    permit.scoped_presence()
                }
            });
        } else {
            supervision.watching = None;
        }
    }

    pub fn enqueue(&self, command: LaneCommand) -> bool {
        let mut revision = 0;
        if let Some(permit) = &self.access {
            let access = if self.collaboration
                && matches!(
                    command,
                    LaneCommand::Input(_)
                        | LaneCommand::Unlock(_)
                        | LaneCommand::DisplayMode(_)
                        | LaneCommand::SelectDisplay(_)
                ) {
                permit.human_input()
            } else {
                permit.access()
            };
            if !permit.live()
                || !self.collaboration && access.collaboration.is_some()
                || !access.controls()
                    && !matches!(
                        command,
                        LaneCommand::Control { enabled: false }
                            | LaneCommand::Release
                            | LaneCommand::EndControl
                    )
            {
                return false;
            }
            if access.role == pb_mapper_desktop_access::Role::Agent
                && access.collaboration.is_some()
            {
                let confirm = match &command {
                    LaneCommand::Input(event) => matches!(
                        event.input,
                        crate::Input::Lock {}
                            | crate::Input::Key {
                                key: crate::Key::Delete,
                                down: true
                            }
                            | crate::Input::PhysicalKey {
                                usage: 0x4c,
                                down: true
                            }
                    ),
                    LaneCommand::Unlock(_)
                    | LaneCommand::DisplayMode(_)
                    | LaneCommand::SelectDisplay(_) => true,
                    _ => false,
                };
                if confirm {
                    self.interrupt(pb_mapper_desktop_access::PauseReason::Confirmation);
                    return false;
                }
            }
            revision = access.revision;
        }
        self.lane.push(command, revision)
    }

    pub fn live(&self) -> bool {
        self.access.as_ref().is_none_or(|grant| grant.live())
    }

    pub fn same_grant(&self, other: &Self) -> bool {
        match (&self.access, &other.access) {
            (None, None) => true,
            (Some(a), Some(b)) => a.live() && a.same_grant(b),
            _ => false,
        }
    }

    pub fn can_write(&self) -> bool {
        self.policy.allowed()
            && self.access.as_ref().is_none_or(|grant| {
                let access = grant.access();
                grant.live()
                    && access.controls()
                    && (self.collaboration || access.collaboration.is_none())
            })
    }

    pub fn interrupt(&self, reason: pb_mapper_desktop_access::PauseReason) {
        if let Some(permit) = &self.access {
            permit.pause(reason);
            self.wake.notify();
        }
    }

    pub async fn revoked(&self) {
        match &self.access {
            Some(access) => access.cancelled().await,
            None => std::future::pending().await,
        }
    }

    #[cfg(test)]
    pub fn new(policy: Arc<Policy>, cancel: CancellationToken, targets: Targets) -> Self {
        Self::new_in_room(
            PeerSlot::FIRST,
            Wake::new(),
            Arc::new(tokio::sync::watch::Sender::new(
                PeerCursorSnapshot::default(),
            )),
            policy,
            cancel,
            targets,
        )
    }

    pub fn new_in_room(
        slot: PeerSlot,
        wake: Wake,
        peer_cursors: Arc<tokio::sync::watch::Sender<PeerCursorSnapshot>>,
        policy: Arc<Policy>,
        cancel: CancellationToken,
        targets: Targets,
    ) -> Self {
        let control_allowed = policy.allowed();
        Self {
            epoch: Instant::now(),
            offered: Default::default(),
            room_info: false,
            stills: false,
            activity: false,
            operator_cursors: false,
            participant: AtomicU32::new(0),
            still_request: AtomicU64::new(0),
            slot,
            cancel,
            policy,
            access: None,
            scoped: false,
            collaboration: false,
            supervision: Default::default(),
            auth: parking_lot::Mutex::new(AuthLedger::new(EngineState::FIRST_GENERATION)),
            lane: InputLane::new(wake.clone()),
            outgoing: Outgoing::new(),
            idr: parking_lot::Mutex::new(IdrPolicy::new()),
            targets,
            state: tokio::sync::watch::Sender::new(EngineState::connecting(control_allowed)),
            cursor: tokio::sync::watch::Sender::new(None),
            peer_cursors,
            encoder_cap: AtomicU32::new(0),
            wake,
        }
    }

    /// The pace cap thread C set at its encoder's throughput, if any.
    pub fn encoder_cap(&self) -> Option<u32> {
        let cap = self.encoder_cap.load(Ordering::Acquire);
        (cap != 0).then_some(cap)
    }
}

/// One controlling viewer's latest pointer in the room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PeerCursorEntry {
    pub agent: bool,
    pub seq: u64,
    pub color: PeerColor,
    pub x: i32,
    pub y: i32,
    pub visible: bool,
}

/// Every slot's pointer in the room, published lock-free from C to B-send.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PeerCursorSnapshot {
    pub entries: [PeerCursorEntry; MAX_VIEWERS],
}

/// What the QoS controller asks of C, published after every change.
pub(crate) struct Targets {
    /// The pace before C's cap at its encoder's throughput, which C applies
    /// itself and lifts once it reaches this.
    pub pace_fps: AtomicU32,
    pub encoder_bps: AtomicU32,
    /// The preset's least pace: C caps the pace at its encoder's throughput
    /// no lower.
    pub min_fps: AtomicU32,
    pub paused: AtomicBool,
}
impl Targets {
    pub fn new(pace_fps: u32, encoder_bps: u32, min_fps: u32) -> Self {
        Self {
            pace_fps: AtomicU32::new(pace_fps),
            encoder_bps: AtomicU32::new(encoder_bps),
            min_fps: AtomicU32::new(min_fps),
            paused: AtomicBool::new(false),
        }
    }
}

/// C's published engine state. B-send writes a `State` when `record` changes,
/// and each notice serial once.
#[derive(Clone, PartialEq)]
pub(crate) struct EngineState {
    /// What `State` carries.
    pub record: StateRecord,
    pub capture_fps: f32,
    /// Median of the encoder's own submit to output time
    /// (`VideoFormat::encode_us`) of the units it returned in the last second;
    /// `None` when it returned none or measured none (JPEG).
    pub encoder_dwell: Option<Duration>,
    pub skipped_ticks: u64,
    pub dropped_frames: u64,
    /// The last unit's `VideoFormat::gop`; 0 when unknown (JPEG, or an
    /// encoder that reports none).
    pub gop: u32,
    /// `(code, message, serial)`; B-send writes each serial once.
    pub notice: Option<(NoticeCode, String, u64)>,
    pub input_wait: InputWaitStats,
}
impl EngineState {
    pub const FIRST_GENERATION: u64 = 1;

    pub fn connecting(control_allowed: bool) -> Self {
        Self {
            record: StateRecord {
                room: None,
                access: None,
                state: SessionState::Connecting,
                reason: None,
                message: String::new(),
                control_allowed,
                controlling: false,
                generation: Self::FIRST_GENERATION,
                display: None,
                desktop: DesktopKind::Ordinary,
                video: None,
                modes: None,
                displays: None,
            },
            capture_fps: 0.0,
            encoder_dwell: None,
            skipped_ticks: 0,
            dropped_frames: 0,
            gop: 0,
            notice: None,
            input_wait: InputWaitStats::default(),
        }
    }
}

/// `input_wait` (B-recv enqueue to execution on C) over the last second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InputWaitStats {
    pub p50_us: u32,
    pub p99_us: u32,
    pub max_us: u32,
}

/// A pointer sample, in the display's physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CursorUpdate {
    pub generation: u64,
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    /// Which shape C knew then, counted per session: 0 none, and each new
    /// one the next number. Only in a session whose viewer reads shapes.
    pub shape: u64,
}

/// A sample C reports. The serial counts reports, so that B-send writes each
/// one once, even one at a position it wrote before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CursorReport {
    pub serial: u64,
    pub cursor: CursorUpdate,
    /// The last input sequence C had taken off the lane when it sampled.
    pub input_sequence: u64,
    /// The shape `cursor.shape` counts, sharing its bitmap.
    pub shape: Option<CursorShape>,
}
