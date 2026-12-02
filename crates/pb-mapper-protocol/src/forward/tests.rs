use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use pb_mapper_core::error::Error;
use tokio::sync::Notify;

use super::*;

#[tokio::test]
async fn encrypted_stream_fin_requires_complete_authenticated_frames() {
    use crate::{data::DATA_PROTOCOL_V2, secure::HeaderProtocol};
    for protocol in [None, Some(DATA_PROTOCOL_V2)] {
        let codec = DataCodec::negotiate([7; 32], protocol, HeaderProtocol::V2).unwrap();
        let (_, encoder) = codec.endpoint_codecs().unwrap();
        let mut wire = Vec::new();
        CodecMessageWriter::for_session_key(&mut wire, encoder, [8; 32])
            .write_msg(b"response tail")
            .await
            .unwrap();
        let (decoder, _) = codec.relay_codecs().unwrap();
        let mut input = wire.as_slice();
        let mut reader = CodecForwardReader::new(&mut input, decoder).with_checksum_key([8; 32]);
        assert_eq!(reader.read().await.unwrap(), b"response tail");
        assert!(reader.read().await.unwrap().is_empty());

        // EOF within either the header or encrypted body is never FIN.
        for end in [3, wire.len() - 1] {
            let (decoder, _) = codec.relay_codecs().unwrap();
            let mut input = &wire[..end];
            assert!(
                CodecForwardReader::new(&mut input, decoder)
                    .with_checksum_key([8; 32])
                    .read()
                    .await
                    .is_err()
            );
        }
        *wire.last_mut().unwrap() ^= 1;
        let (decoder, _) = codec.relay_codecs().unwrap();
        let mut input = wire.as_slice();
        assert!(
            CodecForwardReader::new(&mut input, decoder)
                .with_checksum_key([8; 32])
                .read()
                .await
                .is_err()
        );

        // A complete authenticated empty record is valid; missing control
        // and datagram frames still use the strict MessageReader API.
        let (_, encoder) = codec.endpoint_codecs().unwrap();
        let mut empty = Vec::new();
        CodecMessageWriter::for_session_key(&mut empty, encoder, [8; 32])
            .write_msg(&[])
            .await
            .unwrap();
        let (decoder, _) = codec.relay_codecs().unwrap();
        let mut input = empty.as_slice();
        let mut reader = CodecMessageReader::for_session_key(&mut input, decoder, [8; 32]);
        assert!(reader.read_msg().await.unwrap().is_empty());
        assert!(reader.read_msg().await.is_err());
    }
}

#[tokio::test]
async fn tcp_forward_disables_nagle_on_the_local_leg() {
    use tokio::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (local, accepted) = tokio::join!(
        TcpStream::connect(listener.local_addr().unwrap()),
        listener.accept()
    );
    let socket = local.unwrap().into_std().unwrap();
    let observer = socket.try_clone().unwrap();
    assert!(!observer.nodelay().unwrap());
    let mut local = TcpStreamImpl::new(TcpStream::from_std(socket).unwrap());
    let (mut peer, _) = accepted.unwrap();
    let (remote, mut echo) = tokio::io::duplex(64);
    let forwarding = tokio::spawn(async move {
        let (reader, writer) = local.split();
        let (remote_reader, remote_writer) = tokio::io::split(remote);
        TcpStreamImpl::forward_local_to_remote(
            None,
            [0; 32],
            reader,
            writer,
            remote_reader,
            remote_writer,
        )
        .await
        .unwrap();
    });
    peer.write_all(b"x").await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), echo.read_u8())
            .await
            .unwrap()
            .unwrap(),
        b'x'
    );
    assert!(observer.nodelay().unwrap());
    forwarding.abort();
}

enum ReadAction {
    Data(Vec<u8>),
    Eof,
    Pending,
    Error(io::ErrorKind),
}

struct ScriptedReader {
    actions: VecDeque<ReadAction>,
    current: Vec<u8>,
}

impl ScriptedReader {
    fn new(actions: impl IntoIterator<Item = ReadAction>) -> Self {
        Self {
            actions: actions.into_iter().collect(),
            current: Vec::new(),
        }
    }
}

impl ForwardReader for ScriptedReader {
    async fn read(&mut self) -> Result<&'_ [u8]> {
        match self.actions.pop_front().unwrap_or(ReadAction::Pending) {
            ReadAction::Data(data) => {
                self.current = data;
                Ok(&self.current)
            }
            ReadAction::Eof => {
                self.current.clear();
                Ok(&self.current)
            }
            ReadAction::Pending => std::future::pending().await,
            ReadAction::Error(kind) => Err(Error::MsgForward {
                action: "read",
                source: io::Error::new(kind, "scripted read error"),
            }),
        }
    }
}

#[derive(Default)]
struct WriterState {
    chunks: Vec<Vec<u8>>,
    shutdowns: usize,
}

#[derive(Clone, Default)]
struct ScriptedWriter {
    state: Arc<Mutex<WriterState>>,
}

impl ScriptedWriter {
    fn chunks(&self) -> Vec<Vec<u8>> {
        self.state.lock().chunks.clone()
    }

    fn shutdowns(&self) -> usize {
        self.state.lock().shutdowns
    }
}

impl ForwardWriter for ScriptedWriter {
    async fn write(&mut self, src: &[u8]) -> Result<()> {
        self.state.lock().chunks.push(src.to_vec());
        Ok(())
    }

    async fn shutdown(&mut self) {
        self.state.lock().shutdowns += 1;
    }
}

struct EofAfterWriteStartsReader {
    write_started: Arc<Notify>,
    returned_eof: bool,
    empty: Vec<u8>,
}

impl EofAfterWriteStartsReader {
    fn new(write_started: Arc<Notify>) -> Self {
        Self {
            write_started,
            returned_eof: false,
            empty: Vec::new(),
        }
    }
}

impl ForwardReader for EofAfterWriteStartsReader {
    async fn read(&mut self) -> Result<&'_ [u8]> {
        if self.returned_eof {
            return std::future::pending().await;
        }
        self.write_started.notified().await;
        self.returned_eof = true;
        Ok(&self.empty)
    }
}

#[derive(Clone)]
struct DelayedWriter {
    state: Arc<Mutex<WriterState>>,
    write_started: Arc<Notify>,
    delay: Duration,
}

impl DelayedWriter {
    fn new(write_started: Arc<Notify>, delay: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(WriterState::default())),
            write_started,
            delay,
        }
    }

    fn chunks(&self) -> Vec<Vec<u8>> {
        self.state.lock().chunks.clone()
    }
}

impl ForwardWriter for DelayedWriter {
    async fn write(&mut self, src: &[u8]) -> Result<()> {
        self.write_started.notify_one();
        tokio::time::sleep(self.delay).await;
        self.state.lock().chunks.push(src.to_vec());
        Ok(())
    }

    async fn shutdown(&mut self) {
        self.state.lock().shutdowns += 1;
    }
}

#[tokio::test(start_paused = true)]
async fn half_close_idle_timeout_closes_stalled_peer() {
    let client_reader = ScriptedReader::new([ReadAction::Eof]);
    let client_writer = ScriptedWriter::default();
    let server_reader = ScriptedReader::new([ReadAction::Pending]);
    let server_writer = ScriptedWriter::default();
    let server_writer_state = server_writer.clone();

    tokio::time::timeout(
        Duration::from_millis(200),
        start_forward_with_config(
            client_reader,
            client_writer,
            server_reader,
            server_writer,
            ForwardTimeoutConfig {
                tunnel_idle_timeout: Duration::from_secs(60 * 60),
                half_close_idle_timeout: Duration::from_millis(20),
            },
            None,
        ),
    )
    .await
    .expect("half-closed tunnel did not stop after half-close idle timeout");

    assert_eq!(server_writer_state.shutdowns(), 1);
}

#[tokio::test(start_paused = true)]
async fn expected_disconnect_stops_waiting_for_pending_peer() {
    let client_reader = ScriptedReader::new([ReadAction::Error(io::ErrorKind::ConnectionReset)]);
    let client_writer = ScriptedWriter::default();
    let server_reader = ScriptedReader::new([ReadAction::Pending]);
    let server_writer = ScriptedWriter::default();

    tokio::time::timeout(
        Duration::from_millis(200),
        start_forward_with_config(
            client_reader,
            client_writer,
            server_reader,
            server_writer,
            ForwardTimeoutConfig {
                tunnel_idle_timeout: Duration::from_secs(60 * 60),
                half_close_idle_timeout: Duration::from_secs(60),
            },
            None,
        ),
    )
    .await
    .expect("expected disconnect did not stop the tunnel");
}

#[tokio::test(start_paused = true)]
async fn half_closed_tunnel_drains_peer_before_timeout() {
    let client_reader = ScriptedReader::new([ReadAction::Eof]);
    let client_writer = ScriptedWriter::default();
    let client_writer_state = client_writer.clone();
    let server_reader =
        ScriptedReader::new([ReadAction::Data(b"response".to_vec()), ReadAction::Eof]);
    let server_writer = ScriptedWriter::default();

    tokio::time::timeout(
        Duration::from_millis(200),
        start_forward_with_config(
            client_reader,
            client_writer,
            server_reader,
            server_writer,
            ForwardTimeoutConfig {
                tunnel_idle_timeout: Duration::from_secs(60 * 60),
                half_close_idle_timeout: Duration::from_millis(200),
            },
            None,
        ),
    )
    .await
    .expect("half-closed tunnel failed to drain the peer");

    assert_eq!(client_writer_state.chunks(), vec![b"response".to_vec()]);
    assert_eq!(client_writer_state.shutdowns(), 1);
}

#[tokio::test(start_paused = true)]
async fn delayed_tail_write_survives_peer_half_close() {
    let write_started = Arc::new(Notify::new());
    let client_reader = EofAfterWriteStartsReader::new(write_started.clone());
    let client_writer = DelayedWriter::new(write_started, Duration::from_millis(20));
    let client_writer_state = client_writer.clone();
    let tail = vec![0x5a; 499];
    let server_reader = ScriptedReader::new([ReadAction::Data(tail.clone()), ReadAction::Eof]);
    let server_writer = ScriptedWriter::default();

    tokio::time::timeout(
        Duration::from_millis(300),
        start_forward_with_config(
            client_reader,
            client_writer,
            server_reader,
            server_writer,
            ForwardTimeoutConfig {
                tunnel_idle_timeout: Duration::from_secs(60 * 60),
                half_close_idle_timeout: Duration::from_millis(200),
            },
            None,
        ),
    )
    .await
    .expect("delayed response tail was lost after the peer half-closed");

    assert_eq!(client_writer_state.chunks(), vec![tail]);
}

#[tokio::test(start_paused = true)]
async fn open_tunnel_idle_timeout_closes_inactive_tunnel() {
    let client_reader = ScriptedReader::new([ReadAction::Pending]);
    let client_writer = ScriptedWriter::default();
    let server_reader = ScriptedReader::new([ReadAction::Pending]);
    let server_writer = ScriptedWriter::default();

    tokio::time::timeout(
        Duration::from_millis(200),
        start_forward_with_config(
            client_reader,
            client_writer,
            server_reader,
            server_writer,
            ForwardTimeoutConfig {
                tunnel_idle_timeout: Duration::from_millis(20),
                half_close_idle_timeout: Duration::from_secs(60),
            },
            None,
        ),
    )
    .await
    .expect("inactive open tunnel did not stop after tunnel idle timeout");
}

/// Datagrams from a script, then a failure: a datagram forward ends only
/// when one side fails. The pause lets the other side drain first.
struct ScriptedDatagrams(VecDeque<&'static [u8]>);

impl DatagramReader for ScriptedDatagrams {
    async fn recv(&mut self) -> Result<Bytes> {
        match self.0.pop_front() {
            Some(datagram) => Ok(Bytes::from_static(datagram)),
            None => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                Err(Error::MsgForward {
                    action: "read",
                    source: io::ErrorKind::ConnectionReset.into(),
                })
            }
        }
    }
}

struct Discard;

impl DatagramWriter for Discard {
    async fn send(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn a_metered_forward_counts_each_direction_into_its_totals_and_the_meter() {
    let meter = ByteMeter::default();
    let streamed = start_forward_with_config(
        ScriptedReader::new([ReadAction::Data(b"abc".to_vec()), ReadAction::Eof]),
        ScriptedWriter::default(),
        ScriptedReader::new([ReadAction::Data(b"hello".to_vec()), ReadAction::Eof]),
        ScriptedWriter::default(),
        ForwardTimeoutConfig {
            tunnel_idle_timeout: Duration::from_secs(60),
            half_close_idle_timeout: Duration::from_secs(1),
        },
        Some(&meter),
    )
    .await;
    assert_eq!(
        streamed,
        ForwardTotals {
            sent: 3,
            received: 5
        }
    );
    // Sent is what the local end read; the meter adds up every forward.
    let datagrams = datagram_forward(
        ScriptedDatagrams(VecDeque::from([&b"ab"[..], b"cde", b"f"])),
        Discard,
        ScriptedDatagrams(VecDeque::from([&b"xyz"[..]])),
        Discard,
        Some(&meter),
    )
    .await;
    assert_eq!(
        datagrams,
        ForwardTotals {
            sent: 6,
            received: 3
        }
    );
    assert_eq!(
        meter.totals(),
        ForwardTotals {
            sent: 9,
            received: 8
        }
    );
}
