//! A shared shelf for one host run. Only the file's display name crosses the
//! wire. Its local path belongs to the end that picked it. Text and chunks
//! are payloads so that a header always fits the desktop framing limit.
use serde::{Deserialize, Serialize};

pub const MAX_CHUNK: usize = 1024 * 1024;
pub const MAX_MESSAGE: usize = 2048;
pub const MAX_CLIPBOARD: usize = 64 * 1024;
pub const MAX_FILES: usize = 32;
pub const MAX_MESSAGES: usize = 64;
pub const MAX_TOTAL: u64 = 8 * 1024 * 1024 * 1024;
pub const MAX_SNAPSHOT: usize = 2 * 1024 * 1024;

/// A portable display name, also suitable for suggesting to a save dialog.
/// Never resolve one against a directory supplied by a peer.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 240
        && name == name.trim()
        && !name.ends_with('.')
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// Portable subset for a login suggested in a command or an ssh_config
/// directive. No shell syntax, OpenSSH tokens, leading option or line break.
pub fn valid_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 128
        && login.trim() == login
        && !login.starts_with('-')
        && login
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | '@' | ' '))
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 43
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Sender {
    Host,
    Controller,
    Agent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
    pub sender: Sender,
    pub text: String,
    pub seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub sender: Sender,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub session: String,
    pub revision: u64,
    pub messages: Vec<Text>,
    pub files: Vec<File>,
    /// Only text explicitly shared. No protocol operation reads the OS clipboard.
    pub clipboard: Option<Text>,
    /// The owner permits SSH. Connecting still requires a listening SSH server.
    pub ssh: bool,
}

impl Snapshot {
    pub fn valid(&self) -> bool {
        valid_id(&self.session)
            && self.files.len() <= MAX_FILES
            && self.messages.len() <= MAX_MESSAGES
            && self.files.iter().all(File::valid)
            && self.messages.iter().all(|m| m.text.len() <= MAX_MESSAGE)
            && self
                .clipboard
                .as_ref()
                .is_none_or(|c| c.text.len() <= MAX_CLIPBOARD)
    }
}

impl File {
    pub fn valid(&self) -> bool {
        valid_id(&self.id)
            && valid_name(&self.name)
            && self.size <= MAX_TOTAL
            && self.sha256.len() == 64
            && self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

/// The first chunk has no ID. The reply gives the uploader an opaque
/// continuation ID, never listed until all bytes have arrived.
/// Writers borrow names and IDs. Readers own the decoded strings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upload<S = String> {
    pub id: Option<S>,
    pub name: S,
    pub offset: u64,
    pub size: u64,
}

impl<S: AsRef<str>> Upload<S> {
    pub fn valid(&self, bytes: usize) -> bool {
        valid_name(self.name.as_ref())
            && self.size <= MAX_TOTAL
            && self
                .offset
                .checked_add(bytes as u64)
                .is_some_and(|end| end <= self.size)
            && (bytes != 0 || self.size == 0)
            && bytes <= MAX_CHUNK
            && match &self.id {
                None => self.offset == 0,
                Some(id) => self.offset > 0 && valid_id(id.as_ref()),
            }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request<S = String> {
    List {
        since: Option<u64>,
    },
    Message,
    Clipboard,
    Put(Upload<S>),
    /// Release a partial upload. Completed files are never removed by a sender.
    Abort {
        id: S,
    },
    Get {
        id: S,
        offset: u64,
        limit: u32,
    },
    Ssh,
    /// Only on a pipe which echoed the session on a full List response.
    /// Request a watch only when creating a mapping. A second echo on
    /// the reply then keeps this pipe open until the grant ends. Only
    /// single-byte 0x00 keepalives follow on an accepted watch.
    SshInfo {
        #[serde(default)]
        watch: bool,
    },
}

impl<S: AsRef<str>> Request<S> {
    pub fn valid(&self, len: usize) -> bool {
        match self {
            Self::List { .. } | Self::Ssh | Self::SshInfo { .. } => len == 0,
            Self::Message => (1..=MAX_MESSAGE).contains(&len),
            Self::Clipboard => len <= MAX_CLIPBOARD,
            Self::Put(upload) => upload.valid(len),
            Self::Abort { id } => len == 0 && valid_id(id.as_ref()),
            Self::Get { id, limit, .. } => {
                len == 0 && valid_id(id.as_ref()) && (1..=MAX_CHUNK).contains(&(*limit as usize))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    Invalid,
    Disabled,
    IdentityChanged,
    NoControl,
    Full,
    Missing,
    Conflict,
    Storage,
    SshUnavailable,
    Busy,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    Snapshot,
    Unchanged,
    Aborted,
    Sent {
        seq: u64,
    },
    Stored {
        id: String,
        next: u64,
        file: Option<File>,
    },
    Chunk {
        file: File,
        offset: u64,
    },
    Ssh,
    SshInfo {
        listening: bool,
        login: Option<String>,
    },
    Refused {
        reason: Refusal,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record<T, S = String> {
    /// Requests pin the target room. Echoing its ID answers a full List with
    /// support for the session-bound SshInfo query on this pipe, and an
    /// incremental one with the owner taking clipboard text from this end.
    /// A v1 reader already accepts and ignores the echo. A v1 writer omits it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<S>,
    pub header: T,
    pub bytes: u32,
}
