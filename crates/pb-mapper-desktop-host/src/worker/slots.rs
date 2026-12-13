//! The viewers' slots on thread C: keeping them in step with the room's,
//! detaching one, and publishing each one's state and notices.
use super::*;

/// Per-viewer state owned by thread C.
pub(super) struct ViewerSlot {
    pub conn_id: u64,
    pub slot: PeerSlot,
    pub color: PeerColor,
    pub shared: Arc<SessionShared>,
    pub writing: Option<pb_mapper_desktop_access::Writing>,
    pub legacy_seat: Option<pb_mapper_desktop_access::operators::Seat>,
    pub input_lease: Option<pb_mapper_desktop_access::operators::InputLease>,
    pub limits: VideoLimits,
    pub cursor_shapes: bool,
    pub peer_cursors: bool,
    /// The viewer reads the host's displays (`display_switch`).
    pub display_switch: bool,
    /// The copy published to `shared.state` after every iteration.
    pub state: EngineState,
    /// Why control last ended, kept until the viewer asks for control again.
    pub control_note: Option<(StateReason, String)>,
    /// A frame was produced for this slot since the last desktop change.
    pub streaming: bool,
    pub still_served: u64,
    /// First frame id in the current uninterrupted focus interval.
    /// A newly produced frame may not have reached the viewer yet.
    pub still_focus: Option<(u64, Option<u64>)>,
    pub still_error: Option<(StateReason, String)>,
    pub paused: bool,
    /// The last input sequence taken off the lane, applied or not.
    pub sequence: u64,
    pub cursor: CursorEcho,
    pub last_lease: Option<Instant>,
    /// Held input was released for a presentation gone stale; nothing new is
    /// admitted until a fresh one arrives.
    pub stale_released: bool,
    /// The lane's commands while they run, reused by every drain.
    pub drained: VecDeque<(LaneCommand, Instant, u64)>,
    pub hold: DragHold,
    pub held: Held,
    /// Last pointer coordinates injected by this viewer in the current generation.
    pub pointer: Option<(u32, u32)>,
    pub activity_seq: u64,
    pub notice_serial: u64,
    pub notice_until: Option<Instant>,
}

impl Drop for ViewerSlot {
    fn drop(&mut self) {
        self.shared.sync_presence(Some(false));
    }
}

impl ViewerSlot {
    pub fn participant(&self) -> Option<u32> {
        self.legacy_seat
            .as_ref()
            .map(|s| s.participant())
            .or_else(|| self.shared.access.as_ref().map(|p| p.participant()))
    }

    pub fn retain_input(&mut self, lease: Option<pb_mapper_desktop_access::operators::InputLease>) {
        if !self.held.is_empty() || self.hold.until.is_some() {
            self.input_lease = lease;
        }
    }
}

impl<B: Backend, K: Clock> Engine<B, K> {
    /// Synchronize attached viewer slots and negotiated codec from `room.state`.
    pub(crate) fn sync_slots(&mut self) {
        if self.room.epoch.load(Ordering::Acquire) == self.room_epoch {
            return;
        }
        let (codec, incoming) = {
            let state = self.room.state.lock();
            self.room_epoch = self.room.epoch.load(Ordering::Acquire);
            (state.codec, state.slots.clone())
        };
        if codec != self.codec {
            self.codec = codec;
            self.keyframe = true;
            match self
                .backend
                .configure_video(self.limits, self.limits.max_fps)
            {
                Ok(()) => self.reset_throughput(),
                Err(failure) => self.fail(failure, self.clock.now()),
            }
        }
        let mut added_peer_reader = false;
        for (idx, next) in incoming.into_iter().enumerate() {
            let detach_current = match (&self.slots[idx], &next) {
                (Some(cur), Some((conn_id, cfg))) => {
                    cur.conn_id != *conn_id || cfg.shared.cancel.is_cancelled()
                }
                (Some(_), None) => true,
                (None, _) => false,
            };
            // A standby its viewer resumed keeps the control the session it
            // replaces had, and the lease with it; its held input is
            // released all the same, failing closed.
            let carried = detach_current
                && self.allowed()
                && match (&self.slots[idx], &next) {
                    (Some(cur), Some((_, cfg))) => {
                        cur.state.record.controlling
                            && cfg.shared.can_write()
                            && cfg.succeeds == Some(cur.conn_id)
                            && !cfg.shared.targets.paused.load(Ordering::Acquire)
                    }
                    _ => false,
                };
            let lease = if carried { self.lease.take() } else { None };
            let legacy_seat = if carried {
                self.slots[idx].as_mut().and_then(|s| s.legacy_seat.take())
            } else {
                None
            };
            if detach_current {
                self.detach_slot(idx);
            }
            if self.slots[idx].is_none()
                && let Some((conn_id, cfg)) = next
                && !cfg.shared.cancel.is_cancelled()
                && cfg.limits.validate().is_ok()
            {
                let mut state = cfg.shared.state.borrow().clone();
                state.record.control_allowed = cfg.shared.can_write();
                state.record.controlling = carried;
                if carried {
                    self.lease = lease;
                }
                if let Some(context) = &self.context {
                    state.record.display = Some(context.display.clone());
                    state.record.desktop = context.desktop;
                }
                state.record.modes = self.modes.clone();
                state.record.displays = self.displays.clone();
                if !cfg.shared.stills {
                    state.record.video = self.video;
                }
                state.gop = self.gop;
                state.capture_fps = self.stats.capture_fps;
                state.encoder_dwell = self.stats.encoder_dwell;
                state.input_wait = self.stats.input_wait;
                let mut cursor = CursorEcho::default();
                if cfg.cursor_shapes
                    && let Some(shape) = &self.cursor_shape
                {
                    cursor.reshape(shape.clone());
                }
                if cfg.peer_cursors {
                    added_peer_reader = true;
                }
                // A cap at the encoder's throughput already holds the pace
                // this viewer is sent at.
                cfg.shared
                    .encoder_cap
                    .store(self.throughput.cap().unwrap_or(0), Ordering::Release);
                // A paused join, a standby that took its pair's place before
                // its viewer resumed it, costs the room no keyframe: its
                // resume asks for one.
                let paused = cfg.shared.targets.paused.load(Ordering::Acquire);
                let starts_video = !paused && !cfg.shared.stills;
                cfg.shared.sync_presence(Some(true));
                self.slots[idx] = Some(ViewerSlot {
                    conn_id,
                    slot: cfg.shared.slot,
                    color: cfg.color,
                    writing: None,
                    legacy_seat,
                    input_lease: None,
                    shared: cfg.shared,
                    limits: cfg.limits,
                    cursor_shapes: cfg.cursor_shapes,
                    peer_cursors: cfg.peer_cursors,
                    display_switch: cfg.display_switch,
                    state,
                    control_note: None,
                    streaming: false,
                    still_served: 0,
                    still_focus: None,
                    still_error: None,
                    paused,
                    sequence: 0,
                    cursor,
                    last_lease: None,
                    stale_released: false,
                    drained: VecDeque::new(),
                    hold: DragHold::default(),
                    held: Held::default(),
                    pointer: None,
                    activity_seq: 0,
                    notice_serial: 0,
                    notice_until: None,
                });
                if starts_video {
                    self.keyframe = true;
                }
            } else if carried {
                // The successor never came: the lease is kept only while
                // another viewer controls.
                self.lease = lease;
                self.sync_lease();
            }
        }
        self.cursor_shapes = self
            .slots
            .iter()
            .flatten()
            .any(|slot| !slot.paused && slot.cursor_shapes);
        self.stills.subscribed = self.slots.iter().flatten().any(|s| s.shared.stills);
        if !self.stills.subscribed {
            self.stills.cancel();
        }
        let room = crate::shared::room_info(
            self.slots.iter().flatten().map(|slot| slot.shared.as_ref()),
            self.codec,
            Default::default(),
            false,
        );
        for slot in self
            .slots
            .iter_mut()
            .flatten()
            .filter(|slot| slot.shared.room_info)
        {
            slot.state.record.room = Some(crate::protocol::RoomInfo {
                offered: slot.shared.offered,
                stills: slot.shared.stills,
                ..room
            });
        }
        if added_peer_reader {
            let snapshot = self.peer_cursors_local;
            self.room.peer_cursors.send_if_modified(|published| {
                let changed = *published != snapshot;
                if changed {
                    *published = snapshot;
                }
                changed
            });
        }
    }

    pub(crate) fn detach_slot(&mut self, idx: usize) {
        if self.slots[idx].is_none() {
            return;
        }
        self.release_slot_inputs(idx);
        self.drop_slot_held(idx);
        if let Some(slot) = &self.slots[idx]
            && self
                .last_pointer_owner
                .is_some_and(|(owner, _, _)| owner == slot.slot)
        {
            self.last_pointer_owner = None;
        }
        self.hide_peer_cursor(idx);
        self.clear_operator(idx);
        if self.slots[idx]
            .as_ref()
            .is_some_and(|slot| slot.shared.stills)
        {
            self.room
                .policy
                .activity
                .clear_source(pb_mapper_desktop_proto::activity::Source::Desktop);
        }
        // sync_slots can detach a scoped writer before iterate sees
        // the revoked permit. Restore before dropping its guard.
        if self.slots[idx]
            .as_ref()
            .is_some_and(|s| s.writing.is_some())
        {
            self.restore_mode(self.clock.now());
        }
        self.slots[idx] = None;
        self.sync_lease();
        self.cursor_shapes = self
            .slots
            .iter()
            .flatten()
            .any(|slot| !slot.paused && slot.cursor_shapes);
    }

    pub(crate) fn notice_slot(
        &mut self,
        idx: usize,
        code: NoticeCode,
        message: String,
        now: Instant,
    ) {
        let Some(slot) = &mut self.slots[idx] else {
            return;
        };
        slot.notice_serial += 1;
        slot.state.notice = Some((code, message, slot.notice_serial));
        slot.notice_until = Some(now + NOTICE_TTL);
    }

    pub(crate) fn notice_all(&mut self, code: NoticeCode, message: String, now: Instant) {
        for idx in 0..MAX_VIEWERS {
            if self.slots[idx].is_some() {
                self.notice_slot(idx, code, message.clone(), now);
            }
        }
    }

    pub(crate) fn publish_slot(&mut self, idx: usize) {
        let Some(slot) = &mut self.slots[idx] else {
            return;
        };
        if slot.shared.operator_cursors {
            slot.shared
                .participant
                .store(slot.participant().unwrap_or(0), Ordering::Release);
        }
        slot.state.record.state = if slot.paused {
            SessionState::Paused
        } else if self.unavailable.is_some() || slot.still_error.is_some() {
            SessionState::CaptureUnavailable
        } else if slot.streaming {
            SessionState::Streaming
        } else {
            SessionState::Connecting
        };
        let (reason, message) = match self
            .unavailable
            .as_ref()
            .or(slot.still_error.as_ref())
            .or(slot.control_note.as_ref())
        {
            Some((reason, message)) => (Some(*reason), message.as_str()),
            None => (None, ""),
        };
        slot.state.record.reason = reason;
        if slot.state.record.message != message {
            slot.state.record.message.clear();
            slot.state.record.message.push_str(message);
        }
        let next = &slot.state;
        slot.shared.state.send_if_modified(|published| {
            let changed = *published != *next;
            if changed {
                published.clone_from(next);
            }
            changed
        });
    }

    pub(crate) fn publish_all(&mut self) {
        for idx in 0..MAX_VIEWERS {
            if self.slots[idx].is_some() {
                self.publish_slot(idx);
            }
        }
    }
}
