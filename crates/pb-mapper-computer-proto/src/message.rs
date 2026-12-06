//! Headers, requests and replies.
//!
//! Requests tolerate fields they do not know and every field added later is
//! optional, so an older host still serves a newer controller; a request the
//! host does not know at all is answered with [`FailureKind::Unsupported`].

use crate::geometry::{CaptureMeta, Point, Rect};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The most actions one input request carries.
pub const MAX_ACTIONS: usize = 64;
/// The longest text one `type` action carries, in bytes.
pub const MAX_TEXT: usize = 8 * 1024;
/// The longest one `wait` action pauses.
pub const MAX_WAIT_MS: u32 = 10_000;
/// The longest all the `wait` actions of one request pause together, so
/// that a request ends well within the time a host gives it.
pub const MAX_INPUT_WAIT_MS: u32 = 30_000;
/// The default longest side of a screenshot: what vision models read
/// without shrinking it again, which would make every click land short.
pub const DEFAULT_MAX_SIZE: u32 = 1568;
/// Exec defaults and ceilings.
pub const DEFAULT_EXEC_TIMEOUT_MS: u64 = 120_000;
pub const MAX_EXEC_TIMEOUT_MS: u64 = 3_600_000;
pub const DEFAULT_MAX_OUTPUT: u32 = 256 * 1024;
/// Each stream's ceiling: both, every byte widened to the three of U+FFFD,
/// still fit in one reply.
pub const MAX_OUTPUT: u32 = 512 * 1024;
/// File transfer ceiling per call; larger files go in several calls.
pub const MAX_FILE_CHUNK: u32 = 3 * 1024 * 1024;
/// Accessibility tree defaults and ceilings.
pub const DEFAULT_TREE_NODES: u32 = 300;
pub const MAX_TREE_NODES: u32 = 3000;

/// The header record of every message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case", deny_unknown_fields)]
pub enum Header {
    /// The controller's first message.
    Hello { version: u32, token: String },
    /// The host accepted the token.
    Welcome { version: u32 },
    /// The host refused; the connection closes.
    Denied { reason: DenyReason },
    /// A request: the payload is `json` bytes of [`Request`], then `binary`
    /// bytes of data.
    Call { id: u64, json: u32, binary: u32 },
    /// The answer to call `id`: `json` bytes of an [`Outcome`], then
    /// `binary` bytes of data.
    Reply { id: u64, json: u32, binary: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    /// The token is not this host's.
    Token,
    /// The controller speaks another protocol version.
    Version,
    /// Too many controllers are connected.
    Busy,
    #[serde(other)]
    Other,
}

/// What a reply's JSON is: the result, or why there is none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome<T> {
    Ok(T),
    Error(Failure),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
}

impl Failure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(FailureKind::InvalidRequest, message)
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Unsupported, message)
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Failed, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(FailureKind::NotFound, message)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.message)
    }
}
impl std::error::Error for Failure {}

/// Why a request failed, which is what a controller branches on: the
/// fallback to the remote desktop follows `SecureDesktop`,
/// `PermissionDenied` and `Unsupported`, never the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    InvalidRequest,
    /// This host cannot do it: another OS, an app without accessibility.
    Unsupported,
    /// An OS permission is missing (macOS Accessibility, Screen Recording).
    PermissionDenied,
    NotFound,
    /// An element of a snapshot that is gone; take a new tree.
    Stale,
    /// UAC, the lock screen or another session owns the screen.
    SecureDesktop,
    Timeout,
    /// The host owner turned this capability off.
    Disabled,
    Busy,
    Failed,
    /// The computer did not answer: the agent's own verdict, never sent by a
    /// host.
    Unreachable,
    #[serde(other)]
    Unknown,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Unsupported => "unsupported",
            Self::PermissionDenied => "permission_denied",
            Self::NotFound => "not_found",
            Self::Stale => "stale",
            Self::SecureDesktop => "secure_desktop",
            Self::Timeout => "timeout",
            Self::Disabled => "disabled",
            Self::Busy => "busy",
            Self::Failed => "failed",
            Self::Unreachable => "unreachable",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Info,
    Screenshot(ScreenshotRequest),
    Input(InputRequest),
    Windows(WindowsRequest),
    Focus(FocusRequest),
    Launch(LaunchRequest),
    UiTree(UiTreeRequest),
    UiAct(UiActRequest),
    Exec(ExecRequest),
    Spawn(SpawnRequest),
    Jobs,
    JobOutput(JobOutputRequest),
    JobKill(JobRef),
    ReadFile(ReadFileRequest),
    WriteFile(WriteFileRequest),
    ListDir(ListDirRequest),
    /// Splice the connection to a local TCP port the host allows, after the
    /// reply: ssh's `ProxyCommand` path.
    Forward(ForwardRequest),
    /// A request of a newer controller.
    #[serde(other)]
    Unknown,
}

impl Request {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Screenshot(_) => "screenshot",
            Self::Input(_) => "input",
            Self::Windows(_) => "windows",
            Self::Focus(_) => "focus",
            Self::Launch(_) => "launch",
            Self::UiTree(_) => "ui_tree",
            Self::UiAct(_) => "ui_act",
            Self::Exec(_) => "exec",
            Self::Spawn(_) => "spawn",
            Self::Jobs => "jobs",
            Self::JobOutput(_) => "job_output",
            Self::JobKill(_) => "job_kill",
            Self::ReadFile(_) => "read_file",
            Self::WriteFile(_) => "write_file",
            Self::ListDir(_) => "list_dir",
            Self::Forward(_) => "forward",
            Self::Unknown => "unknown",
        }
    }
}

// ---- info ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostInfo {
    /// `macos`, `windows`, `linux`.
    pub os: String,
    #[serde(default)]
    pub os_version: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub user: String,
    /// The pb-mapper version of the host.
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub displays: Vec<DisplayInfo>,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub features: Features,
    /// The desktop service sharing this screen, when there is one.
    #[serde(default)]
    pub desktop_service: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: u32,
    #[serde(default)]
    pub name: String,
    /// In screen space.
    pub bounds: Rect,
    /// Physical pixels per screen unit.
    pub scale: f64,
    #[serde(default)]
    pub primary: bool,
}

/// `None` where the OS has no such permission.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub accessibility: Option<bool>,
    #[serde(default)]
    pub screen_recording: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Features {
    #[serde(default)]
    pub gui: bool,
    #[serde(default)]
    pub accessibility: bool,
    #[serde(default)]
    pub shell: bool,
    #[serde(default)]
    pub files: bool,
    /// Local ports `forward` may reach.
    #[serde(default)]
    pub forward: Vec<u16>,
}

// ---- screen and input ----

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    #[default]
    Png,
    Jpeg,
}

impl ImageFormat {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotRequest {
    /// A display id from `info`; the main display when unset.
    #[serde(default)]
    pub display: Option<u32>,
    /// Only this window's area (as it shows on screen, overlaps included).
    #[serde(default)]
    pub window: Option<u64>,
    /// Only this screen-space area.
    #[serde(default)]
    pub region: Option<Rect>,
    /// The longest side in pixels; `DEFAULT_MAX_SIZE` when unset, 0 for the
    /// display's own pixels.
    #[serde(default)]
    pub max_size: Option<u32>,
    #[serde(default)]
    pub format: ImageFormat,
    /// JPEG quality, 1..=100.
    #[serde(default)]
    pub quality: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotReply {
    pub meta: CaptureMeta,
    pub format: ImageFormat,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

fn one() -> u8 {
    1
}

/// One step of input, in screen space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    Move {
        at: Point,
    },
    /// Click `count` times (1..=3) at `at`, or where the pointer is.
    Click {
        #[serde(default)]
        at: Option<Point>,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u8,
    },
    /// Press or release a button where the pointer is.
    Button {
        button: MouseButton,
        down: bool,
    },
    Drag {
        from: Point,
        to: Point,
        #[serde(default)]
        button: MouseButton,
    },
    /// Scroll by notches at `at`, or where the pointer is: `dy` > 0 scrolls
    /// down (towards the end), `dx` > 0 right.
    Scroll {
        #[serde(default)]
        at: Option<Point>,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    /// Type text as the keyboard would, whatever the layout.
    Type {
        text: String,
    },
    /// Press and release a chord: `"cmd+s"`, `"enter"` (see `keys`).
    Keys {
        chord: String,
    },
    Wait {
        ms: u32,
    },
}

impl Action {
    /// Whether the action is within the protocol's bounds.
    pub fn validate(&self) -> Result<(), Failure> {
        let point = |p: &Point| {
            if p.is_finite() && p.x.abs() < 1e6 && p.y.abs() < 1e6 {
                Ok(())
            } else {
                Err(Failure::invalid(
                    "a coordinate is not a finite screen position",
                ))
            }
        };
        match self {
            Self::Move { at } => point(at),
            Self::Click { at, count, .. } => {
                if !(1..=3).contains(count) {
                    return Err(Failure::invalid("a click counts 1 to 3"));
                }
                at.as_ref().map_or(Ok(()), point)
            }
            Self::Button { .. } => Ok(()),
            Self::Drag { from, to, .. } => point(from).and_then(|()| point(to)),
            Self::Scroll { at, dx, dy } => {
                // `unsigned_abs`: `i32::MIN.abs()` overflows.
                if dx.unsigned_abs() > 100 || dy.unsigned_abs() > 100 {
                    return Err(Failure::invalid("scroll at most 100 notches at once"));
                }
                at.as_ref().map_or(Ok(()), point)
            }
            Self::Type { text } => {
                if text.len() > MAX_TEXT || text.contains('\0') {
                    return Err(Failure::invalid("type at most 8 KiB of text, without NUL"));
                }
                Ok(())
            }
            Self::Keys { chord } => {
                if chord.len() > 64 {
                    return Err(Failure::invalid("key chord too long"));
                }
                Ok(())
            }
            Self::Wait { ms } => {
                if *ms > MAX_WAIT_MS {
                    return Err(Failure::invalid("wait at most 10 s"));
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputRequest {
    pub actions: Vec<Action>,
}

impl InputRequest {
    /// Whether the request is within the protocol's bounds: at most
    /// `MAX_ACTIONS` valid actions, `MAX_TEXT` bytes typed and
    /// `MAX_INPUT_WAIT_MS` waited in all.
    pub fn validate(&self) -> Result<(), Failure> {
        if self.actions.len() > MAX_ACTIONS {
            return Err(Failure::invalid("at most 64 actions per request"));
        }
        let (mut typed, mut waited) = (0usize, 0u64);
        for action in &self.actions {
            action.validate()?;
            match action {
                Action::Type { text } => typed += text.len(),
                Action::Wait { ms } => waited += u64::from(*ms),
                _ => {}
            }
        }
        if typed > MAX_TEXT {
            return Err(Failure::invalid("type at most 8 KiB of text per request"));
        }
        if waited > u64::from(MAX_INPUT_WAIT_MS) {
            return Err(Failure::invalid("wait at most 30 s in all per request"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputReply {
    pub performed: u32,
}

// ---- windows and apps ----

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowsRequest {
    /// Only windows of apps whose name contains this, case-insensitively.
    #[serde(default)]
    pub app: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: u64,
    pub pid: u32,
    /// The app's name as the OS shows it, localized (计算器).
    #[serde(default)]
    pub app: String,
    /// Its executable's name (Calculator), the same in every language.
    #[serde(default)]
    pub process: String,
    #[serde(default)]
    pub title: String,
    pub bounds: Rect,
    #[serde(default)]
    pub focused: bool,
}

impl WindowInfo {
    /// Whether the app is `wanted`: its shown name or its executable's
    /// contains it, case-insensitively.
    pub fn is_app(&self, wanted: &str) -> bool {
        let wanted = wanted.trim().to_lowercase();
        !wanted.is_empty()
            && (self.app.to_lowercase().contains(&wanted)
                || self.process.to_lowercase().contains(&wanted))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowsReply {
    pub windows: Vec<WindowInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FocusRequest {
    #[serde(default)]
    pub window: Option<u64>,
    #[serde(default)]
    pub pid: Option<u32>,
    /// An app name, as `windows` lists it.
    #[serde(default)]
    pub app: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LaunchRequest {
    /// An app name, a macOS bundle id, a path or a URL.
    pub target: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LaunchReply {
    #[serde(default)]
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Empty {}

// ---- accessibility ----

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UiTreeRequest {
    /// The window to read; the focused window when nothing is set.
    #[serde(default)]
    pub window: Option<u64>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub app: Option<String>,
    /// Only nodes whose role, name or value contains this.
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub max_nodes: Option<u32>,
    #[serde(default)]
    pub max_depth: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiTree {
    /// What element ids of this tree start with; a later tree evicts it.
    pub snapshot: u32,
    #[serde(default)]
    pub window: Option<WindowInfo>,
    pub nodes: Vec<UiNode>,
    /// More nodes matched than `max_nodes`, or the walk ran out of time.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiNode {
    /// `s<snapshot>:<index>`, what `ui_act` takes.
    pub id: String,
    pub depth: u16,
    /// A role every OS shares where one fits (`button`, `text_field`,
    /// `checkbox`, `menu_item`…), else the OS's own.
    pub role: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
    /// In screen space.
    #[serde(default)]
    pub bounds: Option<Rect>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub actions: Vec<UiAction>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiAction {
    /// The element's default action: press, invoke, toggle, select.
    Press,
    Focus,
    SetValue,
    ShowMenu,
    Expand,
    Collapse,
    Toggle,
    Select,
    ScrollIntoView,
    Raise,
    Increment,
    Decrement,
    Confirm,
    Cancel,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiActRequest {
    pub element: String,
    pub action: UiAction,
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiActReply {
    /// What carried it out: an accessibility action's name.
    pub route: String,
    /// The element's value read back after a `set_value`.
    #[serde(default)]
    pub value: Option<String>,
}

// ---- shell ----

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shell {
    /// The user's login shell on Unix (`$SHELL -lc`), PowerShell on Windows.
    #[default]
    Default,
    Sh,
    Bash,
    Cmd,
    Powershell,
    Pwsh,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExecRequest {
    /// A shell command line, or the program when `args` is set.
    pub command: String,
    /// Run `command` directly with these arguments, without a shell.
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub shell: Shell,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub stdin: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Bytes kept of each of stdout and stderr: the start and the end.
    #[serde(default)]
    pub max_output: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecReply {
    /// `None` when killed by a signal or by the timeout.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    /// Bytes left out of the middle of each stream.
    #[serde(default)]
    pub stdout_dropped: u64,
    #[serde(default)]
    pub stderr_dropped: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub command: String,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub shell: Shell,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpawnReply {
    pub job: u32,
    #[serde(default)]
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobInfo {
    pub job: u32,
    #[serde(default)]
    pub pid: Option<u32>,
    pub command: String,
    pub running: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Output bytes so far, stdout and stderr interleaved.
    pub output: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobsReply {
    pub jobs: Vec<JobInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JobOutputRequest {
    pub job: u32,
    /// The first output byte wanted, counted from the job's start.
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub max_bytes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobOutputReply {
    pub job: u32,
    /// Where `data` starts; later than asked when older output was dropped.
    pub offset: u64,
    /// The offset to ask for next.
    pub next: u64,
    pub data: String,
    pub running: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRef {
    pub job: u32,
}

// ---- files ----

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReadFileRequest {
    pub path: String,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub max_bytes: Option<u32>,
}

/// The bytes follow as binary data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadFileReply {
    pub size: u64,
    pub offset: u64,
    pub eof: bool,
}

/// The bytes come as binary data.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WriteFileRequest {
    pub path: String,
    #[serde(default)]
    pub append: bool,
    #[serde(default)]
    pub create_dirs: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WriteFileReply {
    pub written: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ListDirRequest {
    pub path: String,
    #[serde(default)]
    pub max_entries: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Dir,
    Link,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    /// Seconds since the Unix epoch.
    #[serde(default)]
    pub modified: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListDirReply {
    /// The directory, resolved.
    pub path: String,
    pub entries: Vec<DirEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardRequest {
    pub port: u16,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_tagged_by_op() {
        let request = Request::Input(InputRequest {
            actions: vec![
                Action::Click {
                    at: Some(Point::new(1.0, 2.0)),
                    button: MouseButton::Left,
                    count: 2,
                },
                Action::Keys {
                    chord: "cmd+s".into(),
                },
            ],
        });
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.starts_with(r#"{"op":"input""#), "{json}");
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), request);
        // Defaults fill what a terse controller leaves out.
        let click: Action = serde_json::from_str(r#"{"kind":"click"}"#).unwrap();
        assert_eq!(
            click,
            Action::Click {
                at: None,
                button: MouseButton::Left,
                count: 1
            }
        );
    }

    #[test]
    fn newer_requests_and_fields_are_tolerated() {
        let unknown: Request = serde_json::from_str(r#"{"op":"teleport","to":"mars"}"#).unwrap();
        assert_eq!(unknown, Request::Unknown);
        let extra: Request =
            serde_json::from_str(r#"{"op":"screenshot","format":"jpeg","hdr":true}"#).unwrap();
        assert!(matches!(
            extra,
            Request::Screenshot(ScreenshotRequest {
                format: ImageFormat::Jpeg,
                ..
            })
        ));
        let kind: FailureKind = serde_json::from_str(r#""quota""#).unwrap();
        assert_eq!(kind, FailureKind::Unknown);
    }

    #[test]
    fn outcomes() {
        let ok: Outcome<InputReply> = serde_json::from_str(r#"{"ok":{"performed":3}}"#).unwrap();
        assert_eq!(ok, Outcome::Ok(InputReply { performed: 3 }));
        let error: Outcome<InputReply> =
            serde_json::from_str(r#"{"error":{"kind":"secure_desktop","message":"uac"}}"#).unwrap();
        assert!(matches!(
            error,
            Outcome::Error(Failure {
                kind: FailureKind::SecureDesktop,
                ..
            })
        ));
    }

    #[test]
    fn an_app_is_found_by_either_name() {
        let window = WindowInfo {
            id: 1,
            pid: 2,
            app: "计算器".into(),
            process: "Calculator".into(),
            title: String::new(),
            bounds: Rect::new(0.0, 0.0, 1.0, 1.0),
            focused: false,
        };
        assert!(window.is_app("calculator") && window.is_app("计算") && !window.is_app("notes"));
        assert!(!window.is_app(" "));
        // A host that predates the field still decodes.
        let old: WindowInfo = serde_json::from_str(
            r#"{"id":1,"pid":2,"app":"Finder","bounds":{"x":0,"y":0,"width":1,"height":1}}"#,
        )
        .unwrap();
        assert!(old.process.is_empty() && old.is_app("finder"));
    }

    #[test]
    fn actions_are_bounded() {
        assert!(
            Action::Click {
                at: None,
                button: MouseButton::Left,
                count: 4
            }
            .validate()
            .is_err()
        );
        assert!(
            Action::Move {
                at: Point::new(f64::NAN, 0.0)
            }
            .validate()
            .is_err()
        );
        assert!(
            Action::Type {
                text: "x".repeat(MAX_TEXT + 1)
            }
            .validate()
            .is_err()
        );
        assert!(Action::Wait { ms: 10_001 }.validate().is_err());
        assert!(
            Action::Scroll {
                at: None,
                dx: 0,
                dy: -100
            }
            .validate()
            .is_ok()
        );
        // Overflowing `abs` once let these through.
        let scroll = |dx, dy| Action::Scroll { at: None, dx, dy };
        assert!(scroll(0, i32::MIN).validate().is_err());
        assert!(scroll(i32::MIN, 0).validate().is_err());
        let waits = |n: usize| InputRequest {
            actions: vec![Action::Wait { ms: MAX_WAIT_MS }; n],
        };
        assert!(waits(3).validate().is_ok());
        assert!(waits(4).validate().is_err());
        let typing = |n: usize| InputRequest {
            actions: vec![
                Action::Type {
                    text: "x".repeat(MAX_TEXT / 2)
                };
                n
            ],
        };
        assert!(typing(2).validate().is_ok());
        assert!(typing(3).validate().is_err());
    }
}
