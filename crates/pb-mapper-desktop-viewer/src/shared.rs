//! The state the API, the reader, the writer and the sink share, each slot
//! under its own lock, and the status read from it.
use super::*;

/// The session as the reader, the writer and the API see it.
pub(super) struct ViewerStateSlot {
    pub(super) codec: VideoCodec,
    pub(super) capabilities: Vec<String>,
    pub(super) quality: QualityPreset,
    /// The last host `State`.
    pub(super) host: Option<StateRecord>,
    pub(super) host_at: Option<Instant>,
    /// Local delivery sequence. The viewer's own number can change on
    /// handover without a corresponding change to the device roster.
    pub(super) operator_seq: u64,
    pub(super) operators: Option<(
        u64,
        Instant,
        Box<pb_mapper_desktop_proto::access::OperatorView>,
    )>,
    pub(super) activity: Option<(u64, pb_mapper_desktop_proto::activity::Sample)>,
    pub(super) network: ViewerNetwork,
    pub(super) route: Option<Route>,
    /// The direct link under `route`, as of the last path sample.
    pub(super) link: Option<ViewerLink>,
    pub(super) paused: bool,
    /// The app asked for control and has not revoked it since. The host's
    /// `controlling` counts only while this holds.
    pub(super) control_requested: bool,
    /// What the app last asked `request_control` for on this viewer; `None`
    /// before it asked. A pause or congestion ends control, clearing
    /// `control_requested`, but not this.
    pub(super) control_wanted: Option<bool>,
    /// A reason the viewer itself caused, until control is requested again.
    pub(super) local_reason: Option<ViewerReason>,
    pub(super) notice: Option<Notice>,
    pub(super) stopped: Option<Stopped>,
    /// When the session last became streaming: video is due only from then,
    /// so a pause or unavailable capture never counts as time without it.
    pub(super) entered_streaming: Instant,
}

/// The host's last notice.
pub(super) struct Notice {
    pub(super) code: NoticeCode,
    pub(super) message: String,
    /// Its number in this session.
    pub(super) seq: u64,
    /// When it came.
    pub(super) at: Instant,
}

/// How the session ended; no reason: stopped here.
#[derive(Clone, Default)]
pub(super) struct Stopped {
    pub(super) reason: Option<ViewerReason>,
    pub(super) message: String,
}

impl ViewerStateSlot {
    /// Make a change, noting when it starts the session streaming.
    pub(super) fn update(&mut self, now: Instant, change: impl FnOnce(&mut Self)) {
        let streaming = self.streaming();
        change(self);
        if !streaming && self.streaming() {
            self.entered_streaming = now;
        }
    }
    pub(super) fn viewer_state(&self) -> ViewerState {
        if self.stopped.is_some() {
            return ViewerState::Stopped;
        }
        if self.paused {
            return ViewerState::Paused;
        }
        match self.host.as_ref().map(|host| host.state) {
            None | Some(SessionState::Connecting) => ViewerState::Connecting,
            Some(SessionState::Streaming) => ViewerState::Streaming,
            Some(SessionState::Paused) => ViewerState::Paused,
            Some(SessionState::CaptureUnavailable) => ViewerState::CaptureUnavailable,
        }
    }
    pub(super) fn operator_snapshot(
        &self,
    ) -> Option<(Instant, &pb_mapper_desktop_proto::access::OperatorView)> {
        let (generation, at, view) = self.operators.as_ref()?;
        (self.stopped.is_none() && !self.paused && self.generation() == *generation)
            .then_some((*at, view))
    }

    pub(super) fn operators(
        &self,
        now: Instant,
    ) -> Option<pb_mapper_desktop_proto::access::OperatorView> {
        let (at, view) = self.operator_snapshot()?;
        let mut view = view.clone();
        view.age(at, now);
        self.host.as_ref()?.filter_operators(&mut view);
        Some(view)
    }

    pub(super) fn activity(
        &self,
        now: Instant,
    ) -> Option<pb_mapper_desktop_proto::activity::Activity> {
        if let Some((at, view)) = self.operator_snapshot() {
            let host = self.host.as_ref()?;
            if !self.streaming() || host.desktop != crate::DesktopKind::Ordinary {
                return None;
            }
            return view
                .roster
                .operators
                .iter()
                .filter(|m| m.kind == pb_mapper_desktop_proto::access::OperatorKind::Agent)
                .filter_map(|m| m.activity)
                .max_by_key(|a| a.seq)
                .and_then(|a| {
                    pb_mapper_desktop_proto::activity::Sample::received(a, at).current(now)
                });
        }
        let (generation, sample) = self.activity?;
        let host = self.host.as_ref()?;
        let current = sample.current(now)?;
        (self.streaming() && generation == host.generation && host.accepts_activity(current))
            .then_some(current)
    }

    /// Presentations of the current generation can authorise input.
    pub(super) fn streaming(&self) -> bool {
        self.viewer_state() == ViewerState::Streaming
    }
    pub(super) fn generation(&self) -> u64 {
        self.host.as_ref().map_or(0, |host| host.generation)
    }
    pub(super) fn controlling(&self) -> bool {
        self.stopped.is_none()
            && self.control_requested
            && self.host.as_ref().is_some_and(|host| host.controlling)
    }
    pub(super) fn control_allowed(&self) -> bool {
        self.stopped.is_none() && self.host.as_ref().is_some_and(|host| host.control_allowed)
    }
    pub(super) fn reason(&self) -> Option<ViewerReason> {
        match &self.stopped {
            Some(stopped) => stopped.reason,
            None => self
                .local_reason
                .or_else(|| self.host.as_ref()?.reason.map(ViewerReason::from)),
        }
    }
    pub(super) fn video_size(&self) -> Option<VideoSize> {
        self.host.as_ref()?.video
    }
    pub(super) fn input_state(
        &self,
        presented: Option<sink::Presented>,
        now: Instant,
    ) -> ViewerInputState {
        let generation = self.generation();
        ViewerInputState {
            state: self.viewer_state(),
            reason: self.reason(),
            generation,
            access: self.host.as_ref().and_then(|host| host.access),
            controlling: self.controlling(),
            control_allowed: self.control_allowed(),
            fresh: presented.is_some_and(|p| p.fresh(self.streaming(), generation, now)),
            host_os: self
                .capabilities
                .iter()
                .find_map(|capability| HostOs::from_capability(capability)),
            physical_keys: self.listed(CAPABILITY_PHYSICAL_KEYS),
        }
    }

    pub(super) fn listed(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|listed| listed == capability)
    }
    /// The host display's modes, from a host that offers them.
    pub(super) fn modes(&self) -> Option<&ModeList> {
        self.listed(CAPABILITY_DISPLAY_MODE)
            .then(|| self.host.as_ref()?.modes.as_ref())
            .flatten()
    }
    /// The host's displays, from a host that offers a switch.
    pub(super) fn displays(&self) -> Option<&DisplayList> {
        self.listed(CAPABILITY_DISPLAY_SWITCH)
            .then(|| self.host.as_ref()?.displays.as_ref())
            .flatten()
    }
}

/// State shared by the API, the reader, the writer and the sink.
///
/// Lock discipline: `Outbound`'s input queue may be held while taking the
/// state slot, the sink, the control barriers or the outbound slots, the
/// state slot while taking the control barriers, and the sink while taking
/// the outbound slots; no other lock is held while taking another, and none
/// across an `.await`.
pub(super) struct ViewerShared {
    pub(super) state: Mutex<ViewerStateSlot>,
    pub(super) stats: Mutex<ViewerStatsAcc>,
    pub(super) cursor: Mutex<CursorSlot>,
    pub(super) peer_cursors: Mutex<PeerCursorsSlot>,
    /// Taken apart from the others, never while one is held.
    pub(super) shapes: Mutex<ShapeTable>,
    pub(super) outbound: Outbound,
}

impl ViewerShared {
    /// The first end wins: a later transport error never replaces the host's
    /// own reason.
    pub(super) fn mark_stopped(&self, reason: Option<ViewerReason>, message: String) {
        let mut state = self.state.lock();
        if state.stopped.is_none() {
            state.stopped = Some(Stopped { reason, message });
        }
    }
}

/// The newest cursor of the current generation.
#[derive(Clone, Copy, Default)]
pub(super) struct CursorSlot {
    pub(super) generation: u64,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) visible: bool,
    /// Advances with every update, so a reader can tell a new position.
    pub(super) seq: u64,
    /// The generation and sequence of the last move written to the host.
    pub(super) moved: Option<(u64, u64)>,
    /// The slot of the pointer's shape, from the host's last report that
    /// named one, and the number of the definition it holds (0: none).
    pub(super) slot: Option<ShapeSlot>,
    pub(super) shape: u16,
}

impl CursorSlot {
    /// A report of `generation` the host sampled before it took the last move
    /// this viewer wrote in that generation (`input_sequence` below the
    /// move's) is superseded while this viewer controls: the host's pointer has
    /// gone where this viewer put it since, and the host does not report that
    /// echo, so taking the report would leave the cursor where the host's is
    /// not. The first report of a generation is never superseded, nor is one
    /// without a watermark (an older host).
    pub(super) fn superseded(
        &self,
        generation: u64,
        input_sequence: Option<u64>,
        controlling: bool,
    ) -> bool {
        controlling
            && self.generation == generation
            && input_sequence
                .zip(self.moved)
                .is_some_and(|(taken, moved)| moved.0 == generation && taken < moved.1)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct PeerCursorEntry {
    pub(super) generation: u64,
    pub(super) color: u8,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) visible: bool,
}

#[derive(Clone, Copy, Default)]
pub(super) struct PeerCursorsSlot {
    pub(super) seq: u64,
    pub(super) peers: [PeerCursorEntry; MAX_VIEWERS],
}

/// The pointer shapes the host defined, one per slot, each with the number
/// this viewer gave its definition: what `DesktopView::cursor_shape` names.
/// Exactly `CURSOR_SLOTS` slots, which the host overwrites as it chooses.
///
/// A number names one definition while anyone can still take it for that
/// one: no two slots hold the same number, and the number last asked for is
/// never given to a new definition, so the caller that keeps it as what it
/// shows sees a new number whenever the shape changes. A number is reused
/// only once the counter has gone round, so whatever else a caller keeps,
/// it keeps by content.
#[derive(Default)]
pub(super) struct ShapeTable {
    /// Empty until the first definition, then `CURSOR_SLOTS` long.
    pub(super) slots: Vec<Option<(u16, CursorShape)>>,
    /// The last definition's number: 1, 2, … 65535, then round again.
    pub(super) defined: u16,
    /// The number `shape` was last asked for; 0 before.
    pub(super) asked: u16,
}

impl ShapeTable {
    /// Hold `shape` in `slot`, in place of what it held; its number, the
    /// next after the last that is not 0, held by a slot (that one
    /// included) or the one last asked for. At most `CURSOR_SLOTS + 2` are
    /// passed over, and only once the counter has gone round.
    pub(super) fn define(&mut self, slot: ShapeSlot, shape: CursorShape) -> u16 {
        if self.slots.is_empty() {
            self.slots.resize(CURSOR_SLOTS, None);
        }
        let mut number = self.defined.wrapping_add(1);
        while number == 0 || number == self.asked || self.holds(number) {
            number = number.wrapping_add(1);
        }
        self.defined = number;
        if let Some(held) = self.slots.get_mut(slot.index()) {
            *held = Some((number, shape));
        }
        number
    }
    /// The session moved to another host session, whose slots name
    /// definitions of its own. The numbers go on from where they stood.
    pub(super) fn forget_slots(&mut self) {
        self.slots.clear();
    }
    pub(super) fn holds(&self, number: u16) -> bool {
        self.slots.iter().flatten().any(|(held, _)| *held == number)
    }
    /// The number of the definition `slot` holds; `None` before the host
    /// defined it.
    pub(super) fn number(&self, slot: ShapeSlot) -> Option<u16> {
        self.slots
            .get(slot.index())
            .and_then(|held| held.as_ref().map(|(number, _)| *number))
    }
    /// The definition `number` names, if a slot still holds it.
    pub(super) fn shape(&mut self, number: u16) -> Option<CursorShape> {
        self.asked = number;
        self.slots
            .iter()
            .flatten()
            .find(|(held, _)| *held == number)
            .map(|(_, shape)| shape.clone())
    }
}

/// A viewer's status, readable from any task until the viewer is gone.
#[derive(Clone)]
pub(crate) struct ViewerStatusHandle {
    pub(super) shared: Arc<ViewerShared>,
    pub(super) sink: Arc<VideoSink>,
}

impl ViewerStatusHandle {
    pub(crate) fn status(&self) -> ViewerStatus {
        current_status(&self.shared, &self.sink)
    }
}

/// The session's status now, as `Viewer::status` reports it.
pub(super) fn current_status(shared: &ViewerShared, sink: &VideoSink) -> ViewerStatus {
    let now = Instant::now();
    let sink = sink.snapshot(now);
    let mut stats = ViewerStats::default();
    let last_video = {
        let mut acc = shared.stats.lock();
        acc.fill(now, sink.viewer_ms, &mut stats);
        (acc.last_video_at, acc.last_video_size)
    };
    let state = shared.state.lock();
    let input = state.input_state(sink.presented, now);
    let video = state
        .video_size()
        .map(|size| (size.width, size.height))
        .or(last_video.1)
        .map(|(width, height)| VideoInfo {
            codec: state.codec,
            width,
            height,
        });
    let (path, relay_transport) = match state.route {
        Some(Route::Direct) => ("direct", None),
        Some(Route::RelayTcp) => ("relay", Some("tcp")),
        Some(Route::RelayQuic) => ("relay", Some("quic")),
        None => ("", None),
    };
    stats.network = state.network;
    stats.path = path.into();
    stats.relay_transport = relay_transport.map(Into::into);
    stats.preset = state.quality;
    stats.link = state.link.clone();
    stats.presented_fps = sink.presented_fps;
    stats.width = video.map_or(0, |video| video.width);
    stats.height = video.map_or(0, |video| video.height);
    stats.codec = state.codec;
    stats.keyframes_requested = sink.keyframes_requested;
    stats.backlog_drops = sink.backlog_drops;
    stats.dropped_frames += sink.discarded;
    stats.present_interval = sink.present_interval;
    let host = state.host.as_ref();
    ViewerStatus {
        state: input.state,
        stage: None,
        reason: input.reason,
        message: match &state.stopped {
            Some(stopped) => stopped.message.clone(),
            None => host.map(|host| host.message.clone()).unwrap_or_default(),
        },
        operators: state.operators(now),
        agent_activity: state.activity(now),
        room: state.host.as_ref().and_then(|host| host.room),
        access: input.access,
        control_allowed: input.control_allowed,
        controlling: input.controlling,
        control_wanted: state.control_wanted,
        fresh: input.fresh,
        paused: state.paused,
        generation: input.generation,
        display: host.and_then(|host| host.display.clone()),
        desktop: host.map_or(DesktopKind::Ordinary, |host| host.desktop),
        video,
        presented: sink.presented.map(|presented| PresentedInfo {
            generation: presented.generation,
            frame_id: presented.frame_id,
            age_ms: saturating_millis(now.saturating_duration_since(presented.presented_at)),
        }),
        last_video_age_ms: last_video.0.map(|at| {
            saturating_millis(now.saturating_duration_since(at.max(state.entered_streaming)))
        }),
        quality: state.quality,
        modes: state.modes().cloned(),
        displays: state
            .displays()
            .map(|displays| displays.as_slice().to_vec()),
        host_os: input.host_os,
        capabilities: state.capabilities.clone(),
        notice: state.notice.as_ref().map(|notice| NoticeInfo {
            code: notice.code,
            message: notice.message.clone(),
            seq: notice.seq,
            age_ms: saturating_millis(now.saturating_duration_since(notice.at)),
        }),
        decoder: sink.decoder,
        stats,
    }
}
