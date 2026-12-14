//! Commands the agent runs: one-shot `exec`, whose output comes back in
//! the reply, and the pieces `jobs` shares. Each child leads a process tree
//! of its own (a process group on Unix, a job object on Windows) that is
//! killed whole on a timeout, a kill or the host stopping, so a build's
//! compilers do not outlive it. Stdin is closed unless given, and prompts
//! and pagers are off.

use base64::Engine;
use pb_mapper_computer_proto::{
    DEFAULT_EXEC_TIMEOUT_MS, DEFAULT_MAX_OUTPUT, ExecReply, ExecRequest, Failure, FailureKind,
    MAX_EXEC_TIMEOUT_MS, MAX_OUTPUT, Shell,
};
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

pub(crate) use crate::process::Tree;

/// How long readers may run on after the child exits: a grandchild that
/// kept the pipes open is killed with the tree after it.
pub(crate) const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(2);

/// A command line ready to spawn.
pub(crate) fn command(
    line: &str,
    args: Option<&[String]>,
    shell: Shell,
    cwd: Option<&str>,
    env: &BTreeMap<String, String>,
) -> Result<Command, Failure> {
    if line.trim().is_empty() {
        return Err(Failure::invalid("the command is empty"));
    }
    if line.len() > 64 * 1024 {
        return Err(Failure::invalid("the command is longer than 64 KiB"));
    }
    let mut command = match args {
        Some(args) => {
            let mut command = Command::new(line);
            command.args(args);
            command
        }
        None => through_shell(line, shell)?,
    };
    let cwd = match cwd {
        Some(cwd) => crate::files::resolve(cwd)?,
        None => dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")),
    };
    command
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .envs(env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::process::contain(&mut command);
    Ok(command)
}

/// Unix's `sh`: Android has no `/bin`.
const SH: &str = if cfg!(target_os = "android") {
    "/system/bin/sh"
} else {
    "/bin/sh"
};

fn through_shell(line: &str, shell: Shell) -> Result<Command, Failure> {
    let powershell = |program: &str| {
        // UTF-8 out, and the script encoded so that no quoting can break it.
        let script = format!(
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;$OutputEncoding=[System.Text.Encoding]::UTF8;{line}"
        );
        let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut command = Command::new(program);
        command.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &base64::engine::general_purpose::STANDARD.encode(utf16),
        ]);
        command
    };
    let unix = |program: &str, login: bool| {
        let mut command = Command::new(program);
        command.args(if login { ["-lc", line] } else { ["-c", line] });
        command
    };
    Ok(match shell {
        Shell::Default if cfg!(windows) => powershell("powershell.exe"),
        Shell::Default => {
            let login = std::env::var("SHELL")
                .ok()
                .filter(|shell| shell.starts_with('/'))
                .unwrap_or_else(|| SH.into());
            unix(&login, true)
        }
        Shell::Sh if !cfg!(windows) => unix(SH, false),
        Shell::Bash if !cfg!(windows) => unix("bash", false),
        Shell::Bash => unix("bash.exe", false),
        Shell::Powershell if cfg!(windows) => powershell("powershell.exe"),
        Shell::Pwsh => powershell(if cfg!(windows) { "pwsh.exe" } else { "pwsh" }),
        Shell::Cmd => cmd(line)?,
        Shell::Sh | Shell::Powershell => {
            return Err(Failure::unsupported(format!(
                "the {shell:?} shell is not available on this host"
            )));
        }
    })
}

/// `cmd /C`, a Windows shell.
#[cfg(windows)]
fn cmd(line: &str) -> Result<Command, Failure> {
    Ok(crate::process::cmd(line))
}

#[cfg(not(windows))]
fn cmd(_: &str) -> Result<Command, Failure> {
    Err(Failure::unsupported(
        "the Cmd shell is not available on this host",
    ))
}

/// Discard bytes before extending the queue so a full output buffer
/// never grows just to accommodate the next read.
pub(crate) fn keep_tail(queue: &mut VecDeque<u8>, bytes: &[u8], limit: usize) -> u64 {
    let skip = bytes.len().saturating_sub(limit);
    let bytes = &bytes[skip..];
    let evict = queue.len().saturating_sub(limit - bytes.len());
    queue.drain(..evict);
    queue.extend(bytes);
    (skip + evict) as u64
}

/// The start and the end of a stream, at most `limit` bytes in all.
struct Capture {
    head_limit: usize,
    tail_limit: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: u64,
}

impl Capture {
    pub fn new(limit: usize) -> Self {
        let head_limit = limit / 4;
        Self {
            head_limit,
            tail_limit: limit - head_limit,
            head: Vec::new(),
            tail: VecDeque::new(),
            dropped: 0,
        }
    }

    pub fn push(&mut self, mut bytes: &[u8]) {
        let room = self.head_limit - self.head.len();
        if room > 0 {
            let (first, rest) = bytes.split_at(room.min(bytes.len()));
            self.head.extend_from_slice(first);
            bytes = rest;
        }
        self.dropped += keep_tail(&mut self.tail, bytes, self.tail_limit);
    }

    /// The text kept, with a marker where the middle went, and how many
    /// bytes went. Nothing dropped, head and tail are one run of bytes and
    /// decode as one; otherwise each end keeps whole characters. Control
    /// characters but tab and line breaks show as U+FFFD, which no encoding
    /// of the reply widens past three bytes.
    pub fn finish(mut self) -> (String, u64) {
        let mut head = self.head;
        let tail = self.tail.make_contiguous();
        let mut text = String::new();
        if self.dropped == 0 {
            head.extend_from_slice(tail);
            append_printable(&mut text, &head);
            return (text, 0);
        }
        if let Err(error) = std::str::from_utf8(&head)
            && error.error_len().is_none()
        {
            head.truncate(error.valid_up_to());
        }
        // Continuation bytes of a character the cut began.
        let skip = tail
            .iter()
            .take(3)
            .take_while(|&&b| b & 0xc0 == 0x80)
            .count();
        append_printable(&mut text, &head);
        let _ = write!(text, "\n…[{} bytes omitted]…\n", self.dropped);
        append_printable(&mut text, &tail[skip..]);
        (text, self.dropped)
    }
}

/// `bytes` as text a reply can carry: invalid UTF-8 and control characters
/// but tab and line breaks become U+FFFD.
fn append_printable(text: &mut String, bytes: &[u8]) {
    let clean = String::from_utf8_lossy(bytes);
    text.reserve(clean.len());
    text.extend(clean.chars().map(|c| {
        if c.is_control() && !matches!(c, '\n' | '\r' | '\t') {
            '\u{fffd}'
        } else {
            c
        }
    }));
}

pub(crate) enum Stop {
    Timeout,
    Cancelled,
}

pub(crate) struct Outcome {
    pub status: std::io::Result<std::process::ExitStatus>,
    stop: Option<Stop>,
    cleaned: bool,
}

/// Both kinds of command use the same lifetime for the child and its
/// pipes. Borrowed sinks stay on this task, including during cancellation.
pub(crate) async fn supervise(
    mut child: Child,
    tree: &Tree,
    stop: impl Future<Output = Stop>,
    input: Option<String>,
    stdout: impl FnMut(&[u8]),
    stderr: impl FnMut(&[u8]),
) -> Outcome {
    let (stdin, out, err) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (status, stop) = {
        let pipes = async move {
            let write = async move {
                if let (Some(text), Some(mut stdin)) = (input, stdin) {
                    let _ = stdin.write_all(text.as_bytes()).await;
                }
            };
            tokio::join!(write, pump(out, stdout), pump(err, stderr));
        };
        let wait = async {
            tokio::select! {
                biased;
                status = child.wait() => (status, None),
                reason = stop => {
                    tree.kill();
                    let _ = child.start_kill();
                    (child.wait().await, Some(reason))
                }
            }
        };
        tokio::pin!(wait, pipes);
        // Pipes may close before the child exits, or a descendant may
        // keep them open after it exits. Never poll a completed future.
        tokio::select! {
            biased;
            result = &mut wait => {
                if tokio::time::timeout(DRAIN_AFTER_EXIT, &mut pipes).await.is_err() {
                    tree.kill();
                    let _ = tokio::time::timeout(DRAIN_AFTER_EXIT, &mut pipes).await;
                }
                result
            }
            () = &mut pipes => wait.await,
        }
    };
    Outcome {
        status,
        stop,
        cleaned: tree.finish().await,
    }
}

/// Read the stream to its end, retaining only what the sink needs.
async fn pump(stream: Option<impl AsyncRead + Unpin>, mut sink: impl FnMut(&[u8])) {
    let Some(mut stream) = stream else { return };
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => sink(&buffer[..read]),
        }
    }
}

pub(crate) fn spawn_failure(error: std::io::Error) -> Failure {
    let kind = match error.kind() {
        std::io::ErrorKind::NotFound => FailureKind::NotFound,
        std::io::ErrorKind::PermissionDenied => FailureKind::PermissionDenied,
        _ => FailureKind::Failed,
    };
    Failure::new(kind, format!("cannot start the command: {error}"))
}

pub async fn exec(request: ExecRequest) -> Result<ExecReply, Failure> {
    exec_until(request, std::future::pending(), |_, _| {}).await
}

/// Arm the completion callback only after spawn. Dropping a task or
/// failing to adopt the child must leave the cleanup unconfirmed.
pub(crate) fn on_exit(finished: impl FnOnce(bool, bool)) -> impl FnOnce(&Outcome) {
    let pending = scopeguard::guard(finished, |report| report(false, false));
    move |outcome| {
        scopeguard::ScopeGuard::into_inner(pending)(
            matches!(outcome.stop, Some(Stop::Cancelled)),
            outcome.status.is_ok() && outcome.cleaned,
        );
    }
}

/// Stop the entire process tree when the caller loses its grant. Do not
/// acknowledge cancellation until the child is reaped and readers close.
pub async fn exec_until(
    request: ExecRequest,
    cancelled: impl Future<Output = ()>,
    finished: impl FnOnce(bool, bool),
) -> Result<ExecReply, Failure> {
    let timeout = Duration::from_millis(
        request
            .timeout_ms
            .unwrap_or(DEFAULT_EXEC_TIMEOUT_MS)
            .clamp(1, MAX_EXEC_TIMEOUT_MS),
    );
    let limit = request
        .max_output
        .unwrap_or(DEFAULT_MAX_OUTPUT)
        .clamp(1024, MAX_OUTPUT) as usize;
    let mut command = command(
        &request.command,
        request.args.as_deref(),
        request.shell,
        request.cwd.as_deref(),
        &request.env,
    )?;
    command.stdin(if request.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let started = Instant::now();
    let mut child = command.spawn().map_err(spawn_failure)?;
    let report = on_exit(finished);
    let tree = match Tree::adopt(&child) {
        Ok(tree) => tree,
        Err(failure) => {
            let _ = child.start_kill();
            return Err(failure);
        }
    };
    let mut stdout = Capture::new(limit);
    let mut stderr = Capture::new(limit);
    let stop = async {
        tokio::select! {
            biased;
            () = cancelled => Stop::Cancelled,
            () = tokio::time::sleep(timeout) => Stop::Timeout,
        }
    };
    let outcome = supervise(
        child,
        &tree,
        stop,
        request.stdin,
        |bytes| stdout.push(bytes),
        |bytes| stderr.push(bytes),
    )
    .await;
    report(&outcome);
    let status = outcome
        .status
        .map_err(|e| Failure::failed(format!("cannot confirm process exit: {e}")))?;
    if !outcome.cleaned {
        return Err(Failure::failed("could not confirm command cleanup"));
    }
    let timed_out = outcome.stop.is_some();
    let (stdout, stdout_dropped) = stdout.finish();
    let (stderr, stderr_dropped) = stderr.finish();
    Ok(ExecReply {
        exit_code: if timed_out { None } else { status.code() },
        timed_out,
        stdout,
        stderr,
        stdout_dropped,
        stderr_dropped,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn exec_returns_output_and_exit_code() {
        let reply = exec(ExecRequest {
            command: "printf out; printf err >&2; exit 3".into(),
            shell: Shell::Sh,
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(reply.exit_code, Some(3));
        assert_eq!(
            (reply.stdout.as_str(), reply.stderr.as_str()),
            ("out", "err")
        );
        assert!(!reply.timed_out);
        let piped = exec(ExecRequest {
            command: "cat".into(),
            args: Some(vec![]),
            stdin: Some("through stdin".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(piped.stdout, "through stdin");
    }

    #[tokio::test]
    async fn a_timeout_kills_the_whole_tree() {
        let started = Instant::now();
        let reply = exec(ExecRequest {
            // The grandchild keeps stdout open; it must die with the group.
            command: "sleep 30 & echo started; wait".into(),
            shell: Shell::Sh,
            timeout_ms: Some(300),
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(reply.timed_out);
        assert_eq!(reply.exit_code, None);
        assert_eq!(reply.stdout.trim(), "started");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
