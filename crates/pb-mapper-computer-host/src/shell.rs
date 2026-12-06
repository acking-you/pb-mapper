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
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

/// How long readers may run on after the child exits: a grandchild that
/// kept the pipes open is killed with the tree after it.
const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(2);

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
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    {
        // No console window for console programs; GUI programs still show.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(command)
}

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
                .unwrap_or_else(|| "/bin/sh".into());
            unix(&login, true)
        }
        Shell::Sh if !cfg!(windows) => unix("/bin/sh", false),
        Shell::Bash if !cfg!(windows) => unix("bash", false),
        Shell::Bash => unix("bash.exe", false),
        Shell::Powershell if cfg!(windows) => powershell("powershell.exe"),
        Shell::Pwsh => powershell(if cfg!(windows) { "pwsh.exe" } else { "pwsh" }),
        Shell::Cmd if cfg!(windows) => cmd(line),
        Shell::Sh | Shell::Powershell | Shell::Cmd => {
            return Err(Failure::unsupported(format!(
                "the {shell:?} shell is not available on this host"
            )));
        }
    })
}

#[cfg(windows)]
fn cmd(line: &str) -> Command {
    let mut command = Command::new("cmd.exe");
    // cmd parses its own command line: hand it over verbatim.
    command.raw_arg(format!("/D /S /C \"chcp 65001>nul & {line}\""));
    command
}

#[cfg(not(windows))]
fn cmd(_: &str) -> Command {
    Command::new("cmd.exe")
}

/// The process tree a child leads, killed whole.
pub(crate) struct Tree {
    #[cfg(unix)]
    group: Option<i32>,
    #[cfg(windows)]
    job: Option<windows::Win32::Foundation::HANDLE>,
}

// SAFETY: a job object handle may be used and closed from any thread.
#[cfg(windows)]
unsafe impl Send for Tree {}
// SAFETY: as above; the handle is only read.
#[cfg(windows)]
unsafe impl Sync for Tree {}

impl Tree {
    #[cfg(unix)]
    pub fn adopt(child: &Child) -> Self {
        Self {
            group: child.id().and_then(|pid| i32::try_from(pid).ok()),
        }
    }

    #[cfg(windows)]
    pub fn adopt(child: &Child) -> Self {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        let Some(process) = child.raw_handle() else {
            return Self { job: None };
        };
        // SAFETY: a fresh job object, configured and then given a live
        // process handle tokio owns; on any failure the job is closed.
        let job = unsafe {
            let Ok(job) = CreateJobObjectW(None, None) else {
                return Self { job: None };
            };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if configured.is_err() || AssignProcessToJobObject(job, HANDLE(process)).is_err() {
                let _ = CloseHandle(job);
                return Self { job: None };
            }
            job
        };
        Self { job: Some(job) }
    }

    /// Kill every process of the tree. Best effort; never blocks.
    pub fn kill(&self) {
        #[cfg(unix)]
        if let Some(group) = self.group {
            // SAFETY: a signal to a process group this host made.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        #[cfg(windows)]
        if let Some(job) = self.job {
            // SAFETY: the job handle stays open until drop.
            let _ = unsafe { windows::Win32::System::JobObjects::TerminateJobObject(job, 1) };
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            // SAFETY: closed once, here.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(job) };
        }
    }
}

/// The start and the end of a stream, at most `limit` bytes in all.
pub(crate) struct Capture {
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
        self.tail.extend(bytes);
        let excess = self.tail.len().saturating_sub(self.tail_limit);
        if excess > 0 {
            self.tail.drain(..excess);
            self.dropped += excess as u64;
        }
    }

    /// The text kept, with a marker where the middle went, and how many
    /// bytes went.
    pub fn finish(self) -> (String, u64) {
        let mut text = String::from_utf8_lossy(&self.head).into_owned();
        if self.dropped > 0 {
            text.push_str(&format!("\n…[{} bytes omitted]…\n", self.dropped));
        }
        let (front, back) = self.tail.as_slices();
        let tail = [front, back].concat();
        text.push_str(&String::from_utf8_lossy(&tail));
        (text, self.dropped)
    }
}

/// Read `stream` to its end into `into`.
pub(crate) async fn pump(mut stream: impl AsyncRead + Unpin, mut sink: impl FnMut(&[u8])) {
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

pub(crate) async fn exec(request: ExecRequest) -> Result<ExecReply, Failure> {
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
    let tree = Tree::adopt(&child);
    if let (Some(text), Some(mut stdin)) = (request.stdin, child.stdin.take()) {
        tokio::spawn(async move {
            let _ = stdin.write_all(text.as_bytes()).await;
        });
    }
    let stdout = Arc::new(Mutex::new(Capture::new(limit)));
    let stderr = Arc::new(Mutex::new(Capture::new(limit)));
    let readers = {
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let (stdout, stderr) = (Arc::clone(&stdout), Arc::clone(&stderr));
        async move {
            let out = async {
                if let Some(out) = out {
                    pump(out, |bytes| lock(&stdout).push(bytes)).await;
                }
            };
            let err = async {
                if let Some(err) = err {
                    pump(err, |bytes| lock(&stderr).push(bytes)).await;
                }
            };
            tokio::join!(out, err);
        }
    };
    tokio::pin!(readers);
    let (status, timed_out) = tokio::select! {
        biased;
        status = child.wait() => (status.ok(), false),
        () = tokio::time::sleep(timeout) => (None, true),
    };
    if timed_out {
        tree.kill();
        let _ = child.wait().await;
    }
    if tokio::time::timeout(DRAIN_AFTER_EXIT, &mut readers)
        .await
        .is_err()
    {
        tree.kill();
    }
    drop(tree);
    let take = |capture: Arc<Mutex<Capture>>| {
        let capture = std::mem::replace(&mut *lock(&capture), Capture::new(0));
        capture.finish()
    };
    let (stdout, stdout_dropped) = take(stdout);
    let (stderr, stderr_dropped) = take(stderr);
    Ok(ExecReply {
        exit_code: status.and_then(|status| status.code()),
        timed_out,
        stdout,
        stderr,
        stdout_dropped,
        stderr_dropped,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_keeps_both_ends() {
        let mut capture = Capture::new(16);
        capture.push(b"0123");
        capture.push(b"456789abcdefghijklmnop");
        let (text, dropped) = capture.finish();
        // 4 bytes of head and 12 of tail kept of 26.
        assert_eq!(dropped, 10);
        assert!(text.starts_with("0123\n…[10 bytes omitted]…\n"), "{text}");
        assert!(text.ends_with("efghijklmnop"), "{text}");
        let mut small = Capture::new(1024);
        small.push(b"hello");
        assert_eq!(small.finish(), ("hello".to_string(), 0));
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[tokio::test]
    async fn a_missing_program_is_not_found() {
        let failure = exec(ExecRequest {
            command: "pb-mapper-no-such-program".into(),
            args: Some(vec![]),
            ..Default::default()
        })
        .await
        .unwrap_err();
        assert_eq!(failure.kind, FailureKind::NotFound);
    }
}
