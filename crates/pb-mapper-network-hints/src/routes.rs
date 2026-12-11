//! Address changes on macOS and iOS, from the kernel's routing socket.
//!
//! The kernel writes a message to every routing socket when an address is
//! added or removed and when an interface goes up or down. Waiting for those
//! leaves the watcher asleep while nothing changes, where the poll reads every
//! address every two seconds. A message only says when to look: the addresses
//! are read and compared as the poll reads them, so what counts as a change,
//! and the one hint it raises, stay the same. Like the poll, and unlike the
//! system's change callbacks, it needs no thread of its own.

use std::convert::Infallible;
use std::io::{self, Read};

use socket2::{Domain, Socket, Type};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::watch;
use tokio::time::{Duration, Instant};

use super::{Addresses, POLL, raise};

/// How long the socket must stay quiet after a message before the addresses
/// are read. A change comes as a run of messages (each address, the
/// interface), and an address being removed may still be listed when its
/// message arrives.
const QUIET: Duration = Duration::from_millis(250);

/// The longest a reading waits for a socket that does not go quiet: the
/// poll's period, so a storm of messages costs no more than the poll did.
const LONGEST_WAIT: Duration = POLL;

/// How often the addresses are read without a message, for a change the
/// socket missed: the kernel drops messages for a reader that falls behind.
const SAFETY: Duration = Duration::from_secs(60);

const _: () = assert!(
    QUIET.as_millis() < LONGEST_WAIT.as_millis() && LONGEST_WAIT.as_millis() < SAFETY.as_millis(),
    "the waits nest: a quiet socket within the longest wait, that within the safety period"
);

/// Room for one message. Only its header is looked at, and a longer message
/// is cut short, not split.
const MESSAGE: usize = 2048;

/// The most reads in one wake, so that a flood of messages cannot hold the
/// task and the reading it schedules.
const DRAIN: usize = 64;

/// The socket's receive buffer. Darwin drops what does not fit without
/// telling the reader, and a network switch writes a message for every
/// neighbour route it clears beside the few that tell of the change; the
/// default buffer holds about forty.
const BUFFER: usize = 256 * 1024;

/// `<net/route.h>`'s message types. libc names them for macOS only; iOS runs
/// the same kernel, with the same values and header.
const RTM_NEWADDR: u8 = 0xc;
const RTM_DELADDR: u8 = 0xd;
const RTM_IFINFO: u8 = 0xe;

/// The kernel's routing socket, read without blocking.
pub(super) struct Routes(AsyncFd<Socket>);

impl Routes {
    /// A routing socket for the messages of every address family.
    pub(super) fn open() -> io::Result<Self> {
        let socket = Socket::new(
            Domain::from(libc::PF_ROUTE),
            Type::from(libc::SOCK_RAW),
            None,
        )?;
        // Best effort: the safety reading still finds what a drop hides.
        if let Err(error) = socket.set_recv_buffer_size(BUFFER) {
            tracing::debug!(
                target: "pb_mapper_client::network::routes",
                event = "network_route_buffer_unchanged",
                %error,
            );
        }
        Self::from_socket(socket)
    }

    fn from_socket(socket: Socket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        // Nothing is written to it: no wake for room to write.
        Ok(Self(AsyncFd::with_interest(socket, Interest::READABLE)?))
    }

    /// Wait for messages, then read those waiting, up to [`DRAIN`]. Cancel
    /// safe: nothing is read before the socket is readable, and from then on
    /// it completes without waiting. Stopping at [`DRAIN`] leaves the socket
    /// marked readable, so the next call reads on without waiting.
    async fn next(&self, buffer: &mut [u8]) -> io::Result<Messages> {
        let mut guard = self.0.readable().await?;
        let mut messages = Messages::default();
        for _ in 0..DRAIN {
            match guard.try_io(|socket| socket.get_ref().read(buffer)) {
                // Every message has a header: nothing at all means the socket
                // was shut, and reading on would spin.
                Ok(Ok(0)) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(Ok(read)) => {
                    messages.read += 1;
                    messages.change |= buffer.get(..read).is_some_and(tells_of_change);
                }
                Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
                // Some kernels report messages they dropped for this socket;
                // one of them may have told of a change.
                Ok(Err(error)) if error.raw_os_error() == Some(libc::ENOBUFS) => {
                    messages.change = true;
                }
                Ok(Err(error)) => return Err(error),
                Err(_would_block) => break,
            }
        }
        // Darwin drops without a word: a wake that found the socket still
        // full may have lost a message that told of a change.
        messages.change |= messages.read == DRAIN;
        Ok(messages)
    }
}

/// What one wake read.
#[derive(Debug, Default)]
struct Messages {
    read: usize,
    /// Whether one of them told of an address or interface change.
    change: bool,
}

/// Whether routing messages tell of an address added or removed, or an
/// interface going up or down; not of routes, which change with every
/// neighbour the system learns. Each message starts with its length (`u16`,
/// in the system's byte order), its version and its type. A read holds one;
/// any more are walked by their lengths.
fn tells_of_change(mut messages: &[u8]) -> bool {
    while let [low, high, _version, kind, ..] = *messages {
        if matches!(kind, RTM_NEWADDR | RTM_DELADDR | RTM_IFINFO) {
            return true;
        }
        let length = usize::from(u16::from_ne_bytes([low, high]));
        match messages.get(length..) {
            Some(rest) if length >= 4 => messages = rest,
            _ => break,
        }
    }
    false
}

/// When to read the addresses: once the socket goes quiet after a message
/// that tells of a change, and every [`SAFETY`] regardless.
#[derive(Debug)]
struct Schedule {
    /// When the addresses were last read.
    read_at: Instant,
    /// The first and the last message since then that told of a change.
    messages: Option<(Instant, Instant)>,
}

impl Schedule {
    fn new(now: Instant) -> Self {
        Self {
            read_at: now,
            messages: None,
        }
    }

    /// A message that tells of a change arrived at `now`.
    fn message(&mut self, now: Instant) {
        let first = self.messages.map_or(now, |(first, _)| first);
        self.messages = Some((first, now));
    }

    /// When the next reading is due.
    fn due(&self) -> Instant {
        match self.messages {
            Some((first, last)) => (last + QUIET).min(first + LONGEST_WAIT),
            None => self.read_at + SAFETY,
        }
    }

    /// The addresses were read at `now`.
    fn read(&mut self, now: Instant) {
        self.read_at = now;
        // A reading the longest wait forced while messages still came may
        // have run before the last of them took effect: read once more when
        // the socket goes quiet.
        self.messages = self
            .messages
            .filter(|&(_, last)| now < last + QUIET)
            .map(|(_, last)| (now, last));
    }
}

/// Raise a hint whenever the addresses change, reading them when a message
/// tells of a change and every [`SAFETY`] otherwise. Returns only when the
/// socket or a reading fails, for the caller to poll instead.
pub(super) async fn watch(
    routes: &Routes,
    changes: &watch::Sender<u64>,
    addresses: &mut Addresses,
) -> io::Result<Infallible> {
    // The socket is open before this first reading, so it holds a message for
    // any change after it.
    addresses.read().await?;
    let mut schedule = Schedule::new(Instant::now());
    let mut buffer = [0; MESSAGE];
    loop {
        tokio::select! {
            messages = routes.next(&mut buffer) => {
                let messages = messages?;
                tracing::trace!(
                    target: "pb_mapper_client::network::routes",
                    event = "network_route_messages",
                    read = messages.read,
                    change = messages.change,
                );
                if messages.change {
                    schedule.message(Instant::now());
                }
                continue;
            }
            () = tokio::time::sleep_until(schedule.due()) => {}
        }
        schedule.read(Instant::now());
        let changed = addresses.read().await?;
        tracing::trace!(
            target: "pb_mapper_client::network::routes",
            event = "network_addresses_read",
            changed,
        );
        if changed {
            tracing::debug!(
                target: "pb_mapper_client::network::routes",
                event = "network_addresses_changed",
            );
            raise(changes);
        }
    }
}
