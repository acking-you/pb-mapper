//! A room: the sessions that share one thread C, a slot each, with the
//! standby that may take a slot's place, and the codec they agreed on.
use super::*;

/// A viewer slot's pair: its live session and, while one is open, the
/// standby that may take its place. Both hold an admission permit, which
/// stays with the slot when the standby takes it.
pub(crate) struct RoomSlot {
    pub conn_id: u64,
    pub session: Arc<Session>,
    pub(super) permit: OwnedSemaphorePermit,
    /// The pair's ticket, for a viewer that listed `standby`.
    pub(super) ticket: Option<TicketDigest>,
    pub(super) standby: Option<Standby>,
}

impl RoomSlot {
    /// `standby` takes the live session's place in this pair, which keeps
    /// its permit and ticket: the session it replaced, the standby's own
    /// permit, freed by the caller once it lets go of the room's lock, and
    /// thread C's view of the slot now. `promoted`: its viewer resumed it,
    /// and it takes over the replaced session's control; else it is still
    /// paused, and takes over nothing.
    pub(super) fn take_over(
        &mut self,
        slot: PeerSlot,
        standby: Standby,
        promoted: bool,
    ) -> ((Arc<Session>, OwnedSemaphorePermit), RoomSlotConfig) {
        let Standby {
            conn_id,
            session,
            limits,
            permit,
        } = standby;
        session.leave_standby();
        let config = slot_config(slot, &session, limits, promoted.then_some(self.conn_id));
        self.conn_id = conn_id;
        let replaced = std::mem::replace(&mut self.session, session);
        ((replaced, permit), config)
    }
}

/// What thread C holds of `session` in `slot`; `succeeds`: the session it
/// takes over from.
pub(super) fn slot_config(
    slot: PeerSlot,
    session: &Session,
    limits: VideoLimits,
    succeeds: Option<u64>,
) -> RoomSlotConfig {
    RoomSlotConfig {
        shared: session.shared.clone(),
        color: PeerColor::new(slot.index()).unwrap_or_default(),
        limits,
        cursor_shapes: session.cursor_shape,
        peer_cursors: session.peer_cursors,
        display_switch: session.display_switch,
        succeeds,
    }
}

/// A paused session that holds no slot of its own and takes its pair's
/// place when its viewer resumes it.
pub(super) struct Standby {
    pub(super) conn_id: u64,
    pub(super) session: Arc<Session>,
    pub(super) limits: VideoLimits,
    pub(super) permit: OwnedSemaphorePermit,
}

pub(super) struct RoomInner {
    pub(super) closed: bool,
    pub(super) codec: VideoCodec,
    pub(super) next_conn_id: u64,
    pub(super) slots: [Option<RoomSlot>; MAX_VIEWERS],
}

/// A live desktop room sharing one thread C across up to `MAX_VIEWERS` viewers.
pub(crate) struct Room {
    pub shared: Arc<RoomShared>,
    pub host_capabilities: Vec<String>,
    pub display: Option<Display>,
    pub h265: bool,
    /// The backend's rate model, which every viewer's QoS starts from.
    pub rate_model: RateModel,
    pub(super) inner: Mutex<RoomInner>,
    pub(super) exit_rx: tokio::sync::watch::Receiver<Option<WorkerExit>>,
    pub(super) join: AsyncMutex<Option<tokio::task::JoinHandle<WorkerExit>>>,
}

impl Room {
    #[expect(
        clippy::too_many_arguments,
        reason = "each is a distinct fact of the backend or the first session"
    )]
    pub(crate) fn new_with_first_slot(
        shared: Arc<RoomShared>,
        mut worker: WorkerHandle,
        host_capabilities: Vec<String>,
        display: Option<Display>,
        h265: bool,
        rate_model: RateModel,
        codec: VideoCodec,
        first: (Arc<Session>, OwnedSemaphorePermit, Option<TicketDigest>),
    ) -> Arc<Self> {
        let (exit_tx, exit_rx) = tokio::sync::watch::channel(None);
        let join = tokio::spawn(async move {
            let exit = worker.exited().await;
            let _ = exit_tx.send(Some(exit.clone()));
            exit
        });
        let (session, permit, ticket) = first;
        let mut slots: [Option<RoomSlot>; MAX_VIEWERS] = std::array::from_fn(|_| None);
        slots[PeerSlot::FIRST.index()] = Some(RoomSlot {
            conn_id: 1,
            session,
            permit,
            ticket,
            standby: None,
        });
        Arc::new(Self {
            shared,
            host_capabilities,
            display,
            h265,
            rate_model,
            inner: Mutex::new(RoomInner {
                closed: false,
                codec,
                next_conn_id: 2,
                slots,
            }),
            exit_rx,
            join: AsyncMutex::new(Some(join)),
        })
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.inner.lock().closed || self.exit_rx.borrow().is_some()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.inner.lock().slots.iter().all(Option::is_none)
    }

    pub(crate) fn current_codec(&self) -> VideoCodec {
        self.inner.lock().codec
    }

    pub(crate) fn live_sessions(&self) -> Vec<(u64, Arc<Session>)> {
        self.inner
            .lock()
            .slots
            .iter()
            .flatten()
            .map(|slot| (slot.conn_id, slot.session.clone()))
            .collect()
    }

    /// End every session, standbys included.
    pub(crate) fn end_all(&self, reason: StopReason) {
        let message = stop_message(reason);
        let sessions: Vec<Arc<Session>> = self
            .inner
            .lock()
            .slots
            .iter()
            .flatten()
            .flat_map(|slot| {
                std::iter::once(slot.session.clone())
                    .chain(slot.standby.as_ref().map(|standby| standby.session.clone()))
            })
            .collect();
        for session in sessions {
            session.end(reason, message);
        }
    }

    /// The slot whose pair holds `presented` as its ticket, and the codec of
    /// its live session. Every slot's ticket is compared, each in constant
    /// time over the digests.
    pub(crate) fn pair(&self, presented: &TicketDigest) -> Option<(PeerSlot, VideoCodec)> {
        use subtle::ConstantTimeEq;
        let inner = self.inner.lock();
        if inner.closed || self.exit_rx.borrow().is_some() {
            return None;
        }
        let mut found = None;
        for (index, slot) in inner.slots.iter().enumerate() {
            let Some(slot) = slot else { continue };
            let Some(ticket) = &slot.ticket else { continue };
            if bool::from(ticket.ct_eq(presented)) {
                found = PeerSlot::new(index).map(|peer| (peer, slot.session.codec));
            }
        }
        found
    }

    /// Hold `session` as the standby of the pair in `slot`, if that pair
    /// still holds `ticket` and has none: paused, and taking the pair's
    /// place once its viewer resumes it. `Err(Denied)` once the pair is
    /// gone, `Err(Busy)` while it has a standby.
    pub(crate) fn attach_standby(
        self: &Arc<Self>,
        slot: PeerSlot,
        ticket: &TicketDigest,
        session: Arc<Session>,
        limits: VideoLimits,
        permit: OwnedSemaphorePermit,
    ) -> std::result::Result<u64, RejectReason> {
        let mut inner = self.inner.lock();
        let conn_id = inner.next_conn_id;
        let closed = inner.closed || self.exit_rx.borrow().is_some();
        let Some(held) = inner.slots[slot.index()]
            .as_mut()
            .filter(|held| !closed && held.ticket.as_ref() == Some(ticket))
        else {
            return Err(RejectReason::Denied);
        };
        if held.standby.is_some() {
            return Err(RejectReason::Busy);
        }
        // Under the room's lock, as is its taking the place, so a session
        // never stands by once it holds it.
        let room = Arc::downgrade(self);
        session.stand_by(Box::new(move || {
            room.upgrade()
                .is_some_and(|room| room.promote(slot, conn_id))
        }));
        held.standby = Some(Standby {
            conn_id,
            session,
            limits,
            permit,
        });
        inner.next_conn_id += 1;
        Ok(conn_id)
    }

    /// The standby `conn_id` of the pair in `slot` was resumed: under the
    /// room's lock it takes the live session's place, with the slot's
    /// admission permit and ticket, and thread C its control, if it held
    /// it, and the admission lease with it; the display's mode stays as
    /// it is, the room never emptying. The session it replaces ends
    /// without a word, its held input released as thread C lets it go.
    /// False when the standby no longer stands by: its pair is gone, or it
    /// took the place already.
    pub(crate) fn promote(&self, slot: PeerSlot, conn_id: u64) -> bool {
        let (replaced, _permit) = {
            let mut inner = self.inner.lock();
            let Some(held) = inner.slots[slot.index()].as_mut() else {
                return false;
            };
            let Some(standby) = held.standby.take_if(|standby| standby.conn_id == conn_id) else {
                return false;
            };
            let (replaced, config) = held.take_over(slot, standby, true);
            // Under the room's lock, so no detach of either session comes
            // between the pair's change and thread C's.
            self.shared.set_slot(slot, conn_id, config);
            replaced
        };
        replaced.close();
        self.shared.wake.notify();
        true
    }

    /// Pick a codec every live viewer in the room and the newcomer can decode,
    /// returning any live sessions whose current codec differs.
    pub(crate) fn negotiate_codec(
        &self,
        offered_codecs: &[VideoCodec],
        offered_h265: bool,
    ) -> Option<(VideoCodec, Vec<Arc<Session>>)> {
        let inner = self.inner.lock();
        if inner.closed || self.exit_rx.borrow().is_some() {
            return None;
        }
        // A compatible join should preserve every existing session and grant.
        let current_supported = match inner.codec {
            VideoCodec::H265 => offered_h265 && !worker::h265_failed(),
            codec => offered_codecs.contains(&codec),
        };
        if current_supported {
            return Some((inner.codec, Vec::new()));
        }
        let can_h265 = self.h265
            && !worker::h265_failed()
            && offered_h265
            && inner
                .slots
                .iter()
                .flatten()
                .all(|slot| slot.session.offered_h265);
        let can_h264 = offered_codecs.contains(&VideoCodec::H264)
            && inner
                .slots
                .iter()
                .flatten()
                .all(|slot| slot.session.offered_codecs.contains(&VideoCodec::H264));
        let can_jpeg = offered_codecs.contains(&VideoCodec::Jpeg)
            && inner
                .slots
                .iter()
                .flatten()
                .all(|slot| slot.session.offered_codecs.contains(&VideoCodec::Jpeg));
        let common = if can_h265 {
            VideoCodec::H265
        } else if can_h264 {
            VideoCodec::H264
        } else if can_jpeg {
            VideoCodec::Jpeg
        } else {
            return None;
        };
        let incompatible = inner
            .slots
            .iter()
            .flatten()
            .filter(|slot| slot.session.codec != common)
            .map(|slot| slot.session.clone())
            .collect();
        Some((common, incompatible))
    }

    pub(crate) fn set_codec(&self, codec: VideoCodec) {
        self.inner.lock().codec = codec;
        self.shared.set_codec(codec);
        self.shared.wake.notify();
    }

    pub(crate) fn free_slot(&self) -> Option<PeerSlot> {
        let inner = self.inner.lock();
        if inner.closed || self.exit_rx.borrow().is_some() {
            return None;
        }
        (0..MAX_VIEWERS)
            .find(|&idx| inner.slots[idx].is_none())
            .and_then(PeerSlot::new)
    }

    /// `session` takes the free `slot`, holding its admission `permit`, its
    /// pair under `ticket` when its viewer listed `standby`.
    pub(crate) fn attach(
        &self,
        slot: PeerSlot,
        session: Arc<Session>,
        limits: VideoLimits,
        permit: OwnedSemaphorePermit,
        ticket: Option<TicketDigest>,
    ) -> Option<u64> {
        let conn_id = {
            let mut inner = self.inner.lock();
            if inner.closed || inner.slots[slot.index()].is_some() {
                return None;
            }
            let conn_id = inner.next_conn_id;
            inner.next_conn_id += 1;
            inner.slots[slot.index()] = Some(RoomSlot {
                conn_id,
                session: session.clone(),
                permit,
                ticket,
                standby: None,
            });
            conn_id
        };
        self.shared
            .set_slot(slot, conn_id, slot_config(slot, &session, limits, None));
        self.shared.wake.notify();
        Some(conn_id)
    }

    /// Detach `(slot, conn_id)`, a pair's live session or its standby.
    /// When the live session's transport ended it, its standby takes its
    /// place, still paused, for its viewer to resume; when anything else
    /// did, its standby ends with it, for the same reason. Returns whether
    /// the room now holds zero slots. Permits free once the room's lock is
    /// let go.
    pub(crate) fn detach(&self, slot: PeerSlot, conn_id: u64) -> bool {
        let mut freed = None;
        let mut ended = None;
        let empty = {
            let mut inner = self.inner.lock();
            let held = &mut inner.slots[slot.index()];
            match held.as_mut() {
                Some(pair) if pair.conn_id == conn_id => match pair.standby.take() {
                    Some(standby) if pair.session.transport_ended() => {
                        let next = standby.conn_id;
                        let ((_, permit), config) = pair.take_over(slot, standby, false);
                        freed = Some(permit);
                        self.shared.set_slot(slot, next, config);
                    }
                    standby => {
                        let outcome = pair.session.outcome();
                        ended = standby.map(|standby| (standby, outcome));
                        freed = held.take().map(|pair| pair.permit);
                    }
                },
                Some(pair) => {
                    if let Some(standby) =
                        pair.standby.take_if(|standby| standby.conn_id == conn_id)
                    {
                        freed = Some(standby.permit);
                    }
                }
                None => {}
            }
            let empty = inner.slots.iter().all(Option::is_none);
            if empty {
                inner.closed = true;
            }
            empty
        };
        self.shared.clear_slot(slot, conn_id);
        if let Some((standby, outcome)) = ended {
            match outcome {
                Some((reason, message)) => standby.session.end(reason, message),
                None => standby.session.close(),
            }
        }
        drop(freed);
        self.shared.wake.notify();
        empty
    }

    pub(crate) async fn shutdown(&self) {
        self.inner.lock().closed = true;
        self.shared.cancel.cancel();
        self.shared.wake.notify();
        if let Some(join) = self.join.lock().await.take() {
            let _ = join.await;
        }
    }

    pub(crate) async fn wait_for_session(&self, session_cancel: CancellationToken) -> WorkerExit {
        let mut exit_rx = self.exit_rx.clone();
        if let Some(exit) = exit_rx.borrow().clone() {
            return exit;
        }
        tokio::select! {
            biased;
            found = exit_rx.wait_for(Option::is_some) => {
                found
                    .ok()
                    .and_then(|guard| guard.clone())
                    .unwrap_or(WorkerExit::Cancelled)
            }
            () = session_cancel.cancelled() => WorkerExit::Cancelled,
        }
    }
}
