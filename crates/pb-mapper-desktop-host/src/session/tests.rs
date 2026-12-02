use super::*;
use crate::{
    Display, KeyframeReason,
    outgoing::HostUnit,
    protocol::{HostMessage, NoticeCode, SessionState, VideoSize},
    shared::{CursorReport, CursorUpdate, EngineState},
};
use tokio::io::{AsyncReadExt, DuplexStream, ReadHalf, WriteHalf};

fn streaming(generation: u64) -> EngineState {
    let mut engine = EngineState::connecting(true);
    engine.record = StateRecord {
        state: SessionState::Streaming,
        generation,
        display: Some(Display {
            id: 1,
            name: "test".into(),
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        }),
        video: Some(VideoSize {
            width: 64,
            height: 64,
        }),
        ..engine.record
    };
    engine.encoder_dwell = Some(Duration::from_millis(3));
    engine
}

fn unit(generation: u64, frame_id: u64, keyframe: bool) -> HostUnit {
    HostUnit {
        generation,
        frame_id,
        codec: VideoCodec::H264,
        width: 64,
        height: 64,
        keyframe,
        duplicate: false,
        pts_us: frame_id * 16_667,
        encode_us: 0,
        ready_at: Instant::now(),
        bytes: crate::outgoing::FrameBytes::Owned(vec![frame_id as u8; 100]),
    }
}

/// A scripted viewer over an in-memory stream.
struct Viewer {
    read: ReadHalf<DuplexStream>,
    write: WriteHalf<DuplexStream>,
}
impl Viewer {
    async fn send(&mut self, message: ViewerMessage) {
        wire::write_message(&mut self.write, &message, None)
            .await
            .unwrap();
    }

    /// The next message other than a probe or stats, with its payload.
    async fn next(&mut self) -> (HostMessage, Option<bytes::Bytes>) {
        loop {
            let message = wire::read_header(&mut self.read, Duration::from_secs(5))
                .await
                .unwrap()
                .unwrap();
            match message {
                HostMessage::Probe { .. } | HostMessage::Stats { .. } => {}
                HostMessage::Video { .. } | HostMessage::CursorShape(_) => {
                    let payload = wire::read_payload(&mut self.read).await.unwrap();
                    return (message, Some(payload));
                }
                message => return (message, None),
            }
        }
    }

    /// The next `Stats`, skipping everything else.
    async fn stats(&mut self) -> HostMessage {
        loop {
            let message = wire::read_header(&mut self.read, Duration::from_secs(5))
                .await
                .unwrap()
                .unwrap();
            match message {
                HostMessage::Stats { .. } => return message,
                HostMessage::Video { .. } => {
                    wire::read_payload(&mut self.read).await.unwrap();
                }
                _ => {}
            }
        }
    }
}

fn video(message: &HostMessage) -> (u64, u64, u64) {
    match message {
        HostMessage::Video {
            seq,
            generation,
            frame_id,
            ..
        } => (*seq, *generation, *frame_id),
        other => panic!("expected video, got {other:?}"),
    }
}

fn state_generation(message: &HostMessage) -> u64 {
    match message {
        HostMessage::State(record) => record.generation,
        other => panic!("expected state, got {other:?}"),
    }
}

/// A session whose viewer, like the host, listed `listed`.
fn session_listing(listed: &[&str]) -> Arc<Session> {
    let listed: Vec<String> = listed.iter().map(|value| (*value).to_owned()).collect();
    Session::new(
        Arc::new(Policy::new(true)),
        CancellationToken::new(),
        VideoCodec::H264,
        VideoLimits::for_viewer(60.0),
        QualityPreset::Balanced,
        &listed,
        &listed,
    )
}

/// `rounds` probes every 500 ms from `from` ms after `t0`, each written with
/// a 5 KiB unit booked: the viewer reads both `read` ms after they went out,
/// stamping them on its own clock (7 s off the host's), and its receipt and
/// echo reach B-recv `back` ms after that. Returns when the last came.
fn answer(session: &Session, t0: Instant, from: u64, rounds: u64, read: u64, back: u64) -> Instant {
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut answered = at(from);
    for round in 0..rounds {
        let sent = from + round * 500;
        let at_us = Some(7_000_000 + (sent + read) * 1_000);
        answered = at(sent + read + back);
        session.qos.lock().probe_sent(sent, at(sent), false);
        let seq = session.credit.lock().book(5 * 1024, false, at(sent));
        session
            .handle(ViewerMessage::Received { seq, at_us }, answered)
            .unwrap();
        session
            .handle(ViewerMessage::ProbeEcho { nonce: sent, at_us }, answered)
            .unwrap();
    }
    answered
}

mod listed;
mod units;
mod window;
