//! The host's listener: each connection's handshake and session.

use super::{BACKEND_ANSWER_WAIT, Room, Shared, TicketDigest, ticket_digest};
use crate::{
    Display, QualityPreset, Result, VideoCodec, VideoLimits, VideoSize,
    launch::Launch,
    protocol::{
        AdmissionReason, CAPABILITY_ACCESS, CAPABILITY_ARRIVAL_TIME, CAPABILITY_H265,
        CAPABILITY_KEYFRAME_SEQ, CAPABILITY_MANAGE, CAPABILITY_PEER_CURSORS, CAPABILITY_ROOM,
        CAPABILITY_SHARED, CAPABILITY_STANDBY, CAPABILITY_STILLS, Codecs, HostMessage, PeerColor,
        PeerSlot, RejectReason, RoomRejection, ViewerMessage, valid_capabilities,
    },
    qos::scaled_size,
    session::{self, Session},
    wire,
    worker::{self, RoomShared, RoomSlotConfig},
};
use pb_mapper_desktop_access::{Authority, Channel, Command, Permit, Refusal};
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use tokio_util::sync::CancellationToken;

/// The TLS handshake and the viewer's `Authenticate` must arrive within this.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
/// A `Rejected` and the close after it.
const REJECT_WRITE_TIMEOUT: Duration = Duration::from_secs(1);
/// Connections in their handshake or session at once; up to `MAX_VIEWERS` hold viewer slots.
const MAX_CONNECTIONS: usize = 12;

/// What the viewer asked for in a valid `Authenticate`.
struct Request {
    access: Option<Permit>,
    /// One or two, never `h265`.
    codecs: Vec<VideoCodec>,
    limits: VideoLimits,
    quality: QualityPreset,
    /// What the viewer listed; values this host does not know are ignored.
    capabilities: Vec<String>,
    /// The ticket of the pair this connection asks to stand by for.
    standby_for: Option<String>,
}
impl Request {
    fn offered(&self) -> Codecs {
        Codecs::offered(&self.codecs, self.listed(CAPABILITY_H265))
    }
    fn stills(&self) -> bool {
        self.listed(CAPABILITY_STILLS)
    }
    fn refusal(&self, room: Option<&Room>, reason: AdmissionReason) -> RejectReason {
        if !self.listed(CAPABILITY_ROOM) {
            return RejectReason::Busy;
        }
        let mut info = match room {
            Some(room) => room.info(self.offered(), self.stills()),
            None => crate::shared::room_info(
                std::iter::empty(),
                VideoCodec::Jpeg,
                self.offered(),
                self.stills(),
            ),
        };
        if reason == AdmissionReason::RoomFull {
            info.seats_free = 0;
        }
        RejectReason::Room(RoomRejection { reason, room: info })
    }
    fn listed(&self, wanted: &str) -> bool {
        self.capabilities
            .iter()
            .any(|capability| capability == wanted)
    }
}

/// A viewer that holds a room slot, or stands by for one, and heard
/// `Accepted`. The room holds its admission permit.
struct Admitted {
    stream: TlsStream<TcpStream>,
    request: Request,
    codec: VideoCodec,
    /// The size the encoder is expected to produce.
    video: VideoSize,
    room: Arc<Room>,
    slot: PeerSlot,
    conn_id: u64,
    session: Arc<Session>,
}

/// A session's codec: H.265 when the viewer decodes it and the backend
/// encodes it (`h265`), else as every v2 host chooses: H.264 when listed,
/// else JPEG.
fn choose_codec(codecs: &[VideoCodec], h265: bool) -> VideoCodec {
    if h265 {
        VideoCodec::H265
    } else if codecs.contains(&VideoCodec::H264) {
        VideoCodec::H264
    } else {
        VideoCodec::Jpeg
    }
}

/// The size the encoder makes of `display` for `limits`, or the bounds
/// themselves when the display is not known.
fn expected_video(display: Option<&Display>, limits: VideoLimits) -> VideoSize {
    let (width, height) = display.map_or((limits.max_width, limits.max_height), |display| {
        scaled_size(
            display.width,
            display.height,
            limits.max_width,
            limits.max_height,
        )
    });
    VideoSize { width, height }
}

/// What every host speaks, whatever its backend: each is listed back to a
/// viewer that listed it.
const SESSION_CAPABILITIES: [&str; 8] = [
    crate::protocol::CAPABILITY_ACTIVITY,
    CAPABILITY_ACCESS,
    CAPABILITY_ROOM,
    CAPABILITY_STILLS,
    CAPABILITY_PEER_CURSORS,
    CAPABILITY_ARRIVAL_TIME,
    CAPABILITY_KEYFRAME_SEQ,
    CAPABILITY_STANDBY,
];

/// A new pair's ticket, as `Accepted` carries it and as the room keeps it:
/// 32 bytes from the system's generator. `None` when it has none to give,
/// which leaves the pair without standbys.
fn new_ticket() -> Option<(String, TicketDigest)> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    let ticket = URL_SAFE_NO_PAD.encode(bytes);
    let digest = ticket_digest(&ticket);
    Some((ticket, digest))
}

/// `Accepted.capabilities`: the backend's, then each of
/// `SESSION_CAPABILITIES` the viewer listed.
fn negotiated_capabilities(host_caps: &[String], requested: &[String]) -> Vec<String> {
    let mut capabilities = host_caps.to_vec();
    for wanted in SESSION_CAPABILITIES {
        // Shared control subsumes scoped control. Keep the response
        // within the same bound even on a fully featured host.
        let wanted =
            if wanted == CAPABILITY_ACCESS && requested.iter().any(|c| c == CAPABILITY_SHARED) {
                CAPABILITY_SHARED
            } else if wanted == crate::protocol::CAPABILITY_ACTIVITY
                && requested
                    .iter()
                    .any(|c| c == crate::protocol::CAPABILITY_OPERATORS)
            {
                crate::protocol::CAPABILITY_OPERATORS
            } else {
                wanted
            };
        if requested.iter().any(|capability| capability == wanted)
            && !capabilities.iter().any(|capability| capability == wanted)
        {
            capabilities.push(wanted.to_owned());
        }
    }
    capabilities
}

async fn send_rejected(mut stream: TlsStream<TcpStream>, rejected: RejectReason) {
    tracing::info!(
        target: "pb_mapper_desktop::session",
        event = "desktop_host_rejected",
        reason = ?rejected,
    );
    let _ = tokio::time::timeout(REJECT_WRITE_TIMEOUT, async {
        let rejected = HostMessage::Rejected { reason: rejected };
        wire::write_message(&mut stream, &rejected, None).await?;
        stream.shutdown().await
    })
    .await;
}

/// Frees the viewer slot however `serve` ends, a panic or a dropped task
/// included: the host's status forgets this session, and says so, and the
/// display-mode retry looks, since thread C put the display back as the
/// session ended unless it could not.
struct SlotRelease<'a> {
    shared: &'a Shared,
    room: Arc<Room>,
    slot: PeerSlot,
    conn_id: u64,
    armed: bool,
}
impl Drop for SlotRelease<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.room.detach(self.slot, self.conn_id) {
            self.room.shared.cancel.cancel();
            self.room.shared.wake.notify();
            self.shared.clear_room(&self.room);
            self.shared.restore_pending.store(true, Ordering::Release);
            self.shared.restore.notify_one();
        }
        self.shared.changes.bump();
    }
}

/// The listener's side of the host: every connection's handshake and session.
pub(super) struct Acceptor {
    pub(super) tls: TlsAcceptor,
    pub(super) invitation: super::Invitation,
    pub(super) access: Option<Authority>,
    pub(super) launch: Arc<dyn Launch>,
    pub(super) admission: Option<Arc<dyn crate::ControlAdmission>>,
    pub(super) shared: Arc<Shared>,
    pub(super) room: AsyncMutex<Option<Arc<Room>>>,
    /// Up to `MAX_VIEWERS` concurrent viewer slots.
    pub(super) slot: Arc<Semaphore>,
    /// Up to `MAX_VIEWERS` standbys, one per slot at most.
    pub(super) standby: Arc<Semaphore>,
    pub(super) cancel: CancellationToken,
}
impl Acceptor {
    pub(super) async fn accept(self: Arc<Self>, listener: TcpListener) {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
                accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                    let Ok((socket, _)) = accepted else { break };
                    connections.spawn(self.clone().serve(socket));
                }
            }
        }
        // Each session sees the cancel and ends with `Stopped`.
        while connections.join_next().await.is_some() {}
    }

    async fn serve(self: Arc<Self>, socket: TcpStream) {
        let accepted = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return,
            accepted = self.accept_session(socket) => accepted,
        };
        let Some(Admitted {
            stream,
            request,
            codec,
            video,
            room,
            slot,
            conn_id,
            session,
        }) = accepted
        else {
            return;
        };
        tracing::info!(
            target: "pb_mapper_desktop::session",
            event = "desktop_host_accepted",
            slot = slot.index(),
            standby = request.standby_for.is_some(),
            codec = ?codec,
            max_width = request.limits.max_width,
            max_height = request.limits.max_height,
            max_fps = request.limits.max_fps,
            width = video.width,
            height = video.height,
            quality = ?request.quality,
        );
        let mut release = SlotRelease {
            shared: &self.shared,
            room: room.clone(),
            slot,
            conn_id,
            armed: true,
        };
        let session_cancel = session.shared.cancel.clone();
        let worker_room = room.clone();
        session::run(session.clone(), stream, async move {
            worker_room.wait_for_session(session_cancel).await
        })
        .await;
        // Recorded before the slot frees, so a viewer that reconnects once
        // this one is gone starts from it. A session that leaves none keeps
        // the record as it was, with its own end, and so does a standby,
        // which never sent video.
        if !session.standing_by()
            && !session.shared.stills
            && let Some(rate) = session.closing_rate(Instant::now())
        {
            *self.shared.closing_rate.lock() = Some(rate);
        }
        {
            let mut active = self.room.lock().await;
            release.armed = false;
            let empty = room.detach(slot, conn_id);
            if empty || room.is_closed() {
                if active.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &room)) {
                    active.take();
                }
                self.shared.clear_room(&room);
            }
            // The status lists this viewer no longer: said before an emptied
            // room's thread C is waited for.
            self.shared.changes.bump();
            if empty {
                room.shutdown().await;
                self.shared.restore_pending.store(true, Ordering::Release);
                self.shared.restore.notify_one();
            }
        }
        // The room holds the permit, which frees with the slot.
        drop(release);
    }

    /// The handshake, then `Accepted` with the session's codec and
    /// capabilities. Thread C starts building the backend as soon as the
    /// viewer holds the slot, and `Accepted` waits until the backend described
    /// itself: which display it captures, which sizes the first IDR's budget;
    /// what it can do; and, for a viewer that decodes H.265, whether it
    /// encodes H.265, unless an H.265 encoder already failed in this process.
    async fn accept_session(&self, socket: TcpStream) -> Option<Admitted> {
        let (mut stream, permit, request) = self.handshake(socket).await?;
        if let Some(ticket) = request.standby_for.as_deref() {
            let ticket = ticket_digest(ticket);
            return self.accept_standby(stream, permit, request, ticket).await;
        }
        // A pair's ticket, for a viewer that may open standbys.
        let (ticket, digest) = request
            .listed(CAPABILITY_STANDBY)
            .then(new_ticket)
            .flatten()
            .unzip();
        let mut active = self.room.lock().await;
        if let Some(existing) = active.as_ref().cloned()
            && existing.is_closed()
        {
            active.take();
            self.shared.clear_room(&existing);
            self.shared.changes.bump();
            existing.shutdown().await;
            self.shared.restore_pending.store(true, Ordering::Release);
            self.shared.restore.notify_one();
        }
        let offered = request
            .capabilities
            .iter()
            .any(|capability| capability == CAPABILITY_H265);
        if let Some(room) = active.as_ref().cloned() {
            let info = room.info(request.offered(), request.stills());
            let Some(slot) = room.free_slot() else {
                let reason = if room.is_closed() {
                    AdmissionReason::RoomRestarting
                } else {
                    AdmissionReason::RoomFull
                };
                drop(active);
                send_rejected(stream, request.refusal(Some(&room), reason)).await;
                return None;
            };
            let codec = if request.stills() {
                VideoCodec::Jpeg
            } else if let Some(current) = info.video {
                if !info.offered.includes(current) {
                    drop(active);
                    send_rejected(
                        stream,
                        request.refusal(Some(&room), AdmissionReason::NoCommonCodec),
                    )
                    .await;
                    return None;
                }
                current
            } else {
                choose_codec(
                    &request.codecs,
                    offered && room.h265 && !worker::h265_failed(),
                )
            };
            let video = expected_video(room.display.as_ref(), request.limits);
            let capabilities =
                negotiated_capabilities(&room.host_capabilities, &request.capabilities);
            let accepted = HostMessage::Accepted {
                codec,
                limits: request.limits,
                nominal_fps: request.limits.max_fps,
                quality: request.quality,
                capabilities: capabilities.clone(),
                ticket: ticket.clone(),
            };
            tokio::time::timeout(
                HANDSHAKE_TIMEOUT,
                wire::write_message(&mut stream, &accepted, None),
            )
            .await
            .ok()?
            .ok()?;
            if !request.stills() && codec != room.current_codec() {
                room.set_codec(codec);
            }
            // A closed session's rate starts only a session that opens a
            // room: one that joins shares an encoder that runs at the least
            // of its viewers' rates, and would pull down those watching.
            let session = Session::new_in_room(
                slot,
                room.shared.wake.clone(),
                room.shared.peer_cursors.clone(),
                self.shared.policy.clone(),
                self.cancel.child_token(),
                codec,
                request.codecs.clone(),
                request.limits,
                request.quality,
                room.rate_model,
                None,
                &request.capabilities,
                &capabilities,
                self.shared.changes.clone(),
                request.access.clone(),
            );
            session.expect_video_size(video);
            let conn_id = room.attach(slot, session.clone(), request.limits, permit, digest)?;
            self.shared.changes.bump();
            return Some(Admitted {
                stream,
                request,
                codec,
                video,
                room,
                slot,
                conn_id,
                session,
            });
        }
        // Never H.265 again in this process once one of its encoders failed,
        // whatever a backend says.
        let probe = (offered || request.stills()) && !worker::h265_failed();
        let mut prepared = self.launch.prepare(probe);
        let deadline = tokio::time::Instant::now() + BACKEND_ANSWER_WAIT;
        let description = tokio::time::timeout_at(deadline, &mut prepared.description)
            .await
            .ok()
            .and_then(|answer| answer.ok())
            .and_then(Result::ok);
        let display = description
            .as_ref()
            .map(|described| described.display.clone());
        let video = expected_video(display.as_ref(), request.limits);
        let caps =
            description.map_or_else(|| self.launch.fallback_caps(), |described| described.caps);
        let h265 = match prepared.h265.as_mut() {
            Some(answer) => matches!(
                tokio::time::timeout_at(deadline, answer).await,
                Ok(Ok(true))
            ),
            None => false,
        };
        let can_h265 = probe && h265;
        let codec = choose_codec(&request.codecs, offered && can_h265);
        let host_capabilities = caps.values();
        let capabilities = negotiated_capabilities(&host_capabilities, &request.capabilities);
        let accepted = HostMessage::Accepted {
            codec,
            limits: request.limits,
            nominal_fps: request.limits.max_fps,
            quality: request.quality,
            capabilities: capabilities.clone(),
            ticket,
        };
        tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            wire::write_message(&mut stream, &accepted, None),
        )
        .await
        .ok()?
        .ok()?;
        let room_shared = RoomShared::new(self.shared.policy.clone(), codec);
        let slot = PeerSlot::FIRST;
        let previous = *self.shared.closing_rate.lock();
        let session = Session::new_in_room(
            slot,
            room_shared.wake.clone(),
            room_shared.peer_cursors.clone(),
            self.shared.policy.clone(),
            self.cancel.child_token(),
            codec,
            request.codecs.clone(),
            request.limits,
            request.quality,
            caps.rate_model,
            previous,
            &request.capabilities,
            &capabilities,
            self.shared.changes.clone(),
            request.access.clone(),
        );
        session.expect_video_size(video);
        room_shared.set_slot(
            slot,
            1,
            RoomSlotConfig {
                shared: session.shared.clone(),
                color: PeerColor::default(),
                limits: request.limits,
                cursor_shapes: session.cursor_shape,
                peer_cursors: session.peer_cursors,
                display_switch: session.display_switch,
                succeeds: None,
            },
        );
        let worker = prepared.start_room(room_shared.clone(), self.admission.clone());
        let room = Room::new_with_first_slot(
            room_shared,
            worker,
            host_capabilities,
            display,
            can_h265,
            caps.rate_model,
            codec,
            (session.clone(), permit, digest),
        );
        *active = Some(room.clone());
        *self.shared.room.lock() = Some(room.clone());
        self.shared.changes.bump();
        Some(Admitted {
            stream,
            request,
            codec,
            video,
            room,
            slot,
            conn_id: 1,
            session,
        })
    }

    /// A standby's admission, its token checked first: then its ticket, in
    /// constant time over the digests, against every pair's. It joins the
    /// pair whose ticket it presented, on that pair's codec and paused:
    /// thread C knows nothing of it, so it causes no keyframe, shows in no
    /// status and has no pointer, until it takes the pair's place. A
    /// ticket no pair holds is denied; a pair that has a standby is busy.
    async fn accept_standby(
        &self,
        mut stream: TlsStream<TcpStream>,
        permit: OwnedSemaphorePermit,
        request: Request,
        ticket: TicketDigest,
    ) -> Option<Admitted> {
        let room = self.room.lock().await.clone();
        let Some((room, slot, codec)) = room.and_then(|room| {
            let (slot, codec) = room.pair(&ticket)?;
            Some((room, slot, codec))
        }) else {
            send_rejected(stream, RejectReason::Denied).await;
            return None;
        };
        // The pair's codec, which its viewer offered when it opened it.
        let offered = match codec {
            VideoCodec::H265 => request.listed(CAPABILITY_H265),
            codec => request.codecs.contains(&codec),
        };
        if !offered {
            send_rejected(stream, RejectReason::InvalidRequest).await;
            return None;
        }
        let video = expected_video(room.display.as_ref(), request.limits);
        let capabilities = negotiated_capabilities(&room.host_capabilities, &request.capabilities);
        let session = Session::new_in_room(
            slot,
            room.shared.wake.clone(),
            room.shared.peer_cursors.clone(),
            self.shared.policy.clone(),
            self.cancel.child_token(),
            codec,
            request.codecs.clone(),
            request.limits,
            request.quality,
            room.rate_model,
            None,
            &request.capabilities,
            &capabilities,
            self.shared.changes.clone(),
            request.access.clone(),
        );
        session.expect_video_size(video);
        let conn_id =
            match room.attach_standby(slot, &ticket, session.clone(), request.limits, permit) {
                Ok(conn_id) => conn_id,
                Err(rejected) => {
                    send_rejected(stream, rejected).await;
                    return None;
                }
            };
        let accepted = HostMessage::Accepted {
            codec,
            limits: request.limits,
            nominal_fps: request.limits.max_fps,
            quality: request.quality,
            capabilities,
            ticket: None,
        };
        let written = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            wire::write_message(&mut stream, &accepted, None),
        )
        .await;
        if !matches!(written, Ok(Ok(()))) {
            session.close();
            room.detach(slot, conn_id);
            return None;
        }
        Some(Admitted {
            stream,
            request,
            codec,
            video,
            room,
            slot,
            conn_id,
            session,
        })
    }

    /// TLS and `Authenticate`; `Rejected` when it fails. The token is checked
    /// first, so `busy` never tells a stranger that someone is connected.
    async fn handshake(
        &self,
        socket: TcpStream,
    ) -> Option<(TlsStream<TcpStream>, OwnedSemaphorePermit, Request)> {
        // State and small video units must not wait for Nagle/delayed-ACK
        // coalescing on the publisher's accepted loopback connection.
        socket.set_nodelay(true).ok()?;
        let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
        let mut stream = tokio::time::timeout_at(deadline, self.tls.accept(socket))
            .await
            .ok()?
            .ok()?;
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(Some(ViewerMessage::Authenticate {
            token,
            codecs,
            limits,
            quality,
            capabilities,
            standby_for,
        })) = wire::read_header(&mut stream, remaining).await
        else {
            return None;
        };
        // A standby takes a standby's permit, never a viewer slot's.
        let permits = if standby_for.is_some() {
            &self.standby
        } else {
            &self.slot
        };
        let stills = capabilities.iter().any(|c| c == CAPABILITY_STILLS);
        let manage = capabilities.iter().any(|c| c == CAPABILITY_MANAGE);
        let exchange = capabilities == [crate::protocol::CAPABILITY_EXCHANGE]
            && codecs.is_empty()
            && standby_for.is_none()
            && limits.validate().is_ok();
        let channel = match (manage, stills, standby_for.is_some()) {
            _ if exchange => Channel::Exchange,
            (true, _, _) => Channel::Management,
            (_, true, true) => Channel::StillStandby,
            (_, true, false) => Channel::Still,
            (_, false, true) => Channel::Standby,
            (_, false, false) => Channel::Viewer,
        };
        let access = match &self.access {
            Some(authority) => match authority.admit(&token, channel) {
                Ok(permit) => Some(permit),
                Err(refusal) => {
                    let reason = match refusal {
                        Refusal::Busy => RejectReason::Busy,
                        Refusal::Denied | Refusal::Revoked => RejectReason::Denied,
                    };
                    send_rejected(stream, reason).await;
                    return None;
                }
            },
            None if !manage && self.token_matches(&token) => None,
            None => {
                send_rejected(stream, RejectReason::Denied).await;
                return None;
            }
        };
        if exchange {
            let Some(room) = self
                .shared
                .exchange
                .get()
                .filter(|_| self.shared.policy.allowed() && self.admission.is_none())
            else {
                send_rejected(stream, RejectReason::Denied).await;
                return None;
            };
            let mut sender = pb_mapper_exchange::Sender::Controller;
            let permit = if let Some(permit) = access {
                let view = permit.access();
                if view.role == pb_mapper_desktop_proto::access::Role::Agent {
                    if view.collaboration.is_some() {
                        send_rejected(stream, RejectReason::Denied).await;
                        return None;
                    }
                    sender = pb_mapper_exchange::Sender::Agent;
                }
                let Some(bound) = permit.bind(view.revision) else {
                    send_rejected(stream, RejectReason::Denied).await;
                    return None;
                };
                Some(bound)
            } else {
                None
            };
            let Some(channel) = room.try_admit(sender) else {
                send_rejected(stream, RejectReason::Busy).await;
                return None;
            };
            let accepted = HostMessage::Accepted {
                codec: VideoCodec::Jpeg,
                limits,
                nominal_fps: limits.max_fps,
                quality,
                capabilities,
                ticket: None,
            };
            tokio::select! {
                biased;
                () = async {
                    if let Some(permit) = &permit {
                        permit.cancelled().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {},
                () = room.cancelled() => {},
                () = async {
                    if wire::write_message(&mut stream, &accepted, None).await.is_ok() {
                        let _ = channel.serve(&mut stream).await;
                    }
                } => {},
            }
            return None;
        }
        let collaboration = capabilities == [CAPABILITY_MANAGE, CAPABILITY_SHARED];
        let admin = capabilities
            == [
                CAPABILITY_MANAGE,
                CAPABILITY_SHARED,
                crate::protocol::CAPABILITY_OPERATORS,
            ];
        if manage
            && (capabilities.len() == 1 || collaboration || admin)
            && codecs.is_empty()
            && standby_for.is_none()
            && limits.validate().is_ok()
        {
            let permit = access?;
            let accepted = HostMessage::Accepted {
                codec: VideoCodec::Jpeg,
                limits,
                nominal_fps: limits.max_fps,
                quality,
                capabilities,
                ticket: None,
            };
            tokio::time::timeout(
                HANDSHAKE_TIMEOUT,
                wire::write_message(&mut stream, &accepted, None),
            )
            .await
            .ok()?
            .ok()?;
            if admin {
                let command = wire::read_header(&mut stream, HANDSHAKE_TIMEOUT)
                    .await
                    .ok()??;
                let reply = permit.administer(command, &self.invitation).await?;
                if let Some(room) = self.shared.room.lock().clone() {
                    room.shared.wake.notify();
                }
                self.shared.changes.bump();
                let _ = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
                    wire::write_message(&mut stream, &reply, None).await?;
                    stream.shutdown().await
                })
                .await;
                return None;
            }
            let command: Command = wire::read_header(&mut stream, HANDSHAKE_TIMEOUT)
                .await
                .ok()??;
            if command.action.needs_collaboration() && !collaboration {
                return None;
            }
            let mut receipt = permit.manage(command).await;
            if !collaboration {
                receipt.access.collaboration = None;
            }
            if let Some(room) = self.shared.room.lock().clone() {
                room.shared.wake.notify();
            }
            self.shared.changes.bump();
            let _ = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
                wire::write_message(&mut stream, &receipt, None).await?;
                stream.shutdown().await
            })
            .await;
            return None;
        }
        let rejected = if manage || (!stills && !(1..=2).contains(&codecs.len()))
            // H.265 is the `h265` capability, never a codec offered.
            || codecs.contains(&VideoCodec::H265)
            || limits.validate().is_err()
            || !valid_capabilities(&capabilities)
            || (stills && (!codecs.is_empty() || capabilities.iter().any(|c| c == CAPABILITY_H265)))
        {
            RejectReason::InvalidRequest
        } else {
            let request = Request {
                access,
                codecs: if stills {
                    vec![VideoCodec::Jpeg]
                } else {
                    codecs
                },
                limits,
                quality,
                capabilities,
                standby_for,
            };
            if let Ok(permit) = permits.clone().try_acquire_owned() {
                return Some((stream, permit, request));
            }
            let room = self.shared.room.lock().clone();
            request.refusal(room.as_deref(), AdmissionReason::RoomFull)
        };
        send_rejected(stream, rejected).await;
        None
    }

    /// A constant-time comparison, over digests so the length leaks nothing.
    fn token_matches(&self, presented: &str) -> bool {
        use ring::digest::{SHA256, digest};
        use subtle::ConstantTimeEq;
        bool::from(
            digest(&SHA256, presented.as_bytes())
                .as_ref()
                .ct_eq(digest(&SHA256, self.invitation.token_text().as_bytes()).as_ref()),
        )
    }
}
