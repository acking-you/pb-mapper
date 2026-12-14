//! Processes on a Windows host: each child in a job object, killed whole;
//! `cmd`'s own command line; and the host's name.

use pb_mapper_computer_proto::Failure;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::process::{Child, Command};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
};

/// No console window for a console program (a GUI program still shows),
/// and suspended: the child runs only once `Tree::adopt` put it in its job,
/// so nothing it starts is ever outside.
pub(crate) fn contain(command: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED.0);
}

/// `cmd /C`, which parses its own command line: `line` goes verbatim, with
/// UTF-8 output.
pub(crate) fn cmd(line: &str) -> Command {
    let mut command = Command::new("cmd.exe");
    command.raw_arg(format!("/D /S /C \"chcp 65001>nul & {line}\""));
    command
}

/// The job object a child and everything it starts run in.
pub(crate) struct Tree {
    job: Option<HANDLE>,
    armed: AtomicBool,
}

// SAFETY: a job object handle may be used and closed from any thread.
unsafe impl Send for Tree {}
// SAFETY: as above; the handle is only read until drop.
unsafe impl Sync for Tree {}

impl Tree {
    /// `child`, created suspended by `contain`, in a job object of its own,
    /// and then let run. Fails when it cannot be put in one: a child that
    /// could not be killed whole never runs.
    pub(crate) fn adopt(child: &Child) -> Result<Self, Failure> {
        // A child already gone has nothing left to contain.
        let (Some(process), Some(pid)) = (child.raw_handle(), child.id()) else {
            return Ok(Self {
                job: None,
                armed: AtomicBool::new(false),
            });
        };
        let uncontained = |error: windows::core::Error| {
            Failure::failed(format!("cannot put the command in a job object: {error}"))
        };
        // SAFETY: a fresh job object, configured and then given a live
        // process handle tokio owns; on any failure the job is closed.
        let job = unsafe {
            let job = CreateJobObjectW(None, None).map_err(uncontained)?;
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .and_then(|()| AssignProcessToJobObject(job, HANDLE(process)));
            if let Err(error) = configured {
                let _ = CloseHandle(job);
                return Err(uncontained(error));
            }
            job
        };
        if let Err(failure) = resume(pid) {
            // SAFETY: the job made above, closed once; closing it kills
            // the child inside, which never ran.
            let _ = unsafe { CloseHandle(job) };
            return Err(failure);
        }
        Ok(Self {
            job: Some(job),
            armed: AtomicBool::new(true),
        })
    }

    /// Kill every process of the tree. Best effort; never blocks.
    pub(crate) fn kill(&self) -> bool {
        if !self.armed.load(Ordering::Acquire) {
            return true;
        }
        if let Some(job) = self.job {
            // SAFETY: the job handle stays open until drop.
            return unsafe { TerminateJobObject(job, 1) }.is_ok();
        }
        true
    }

    /// Kill what is left once the first process exited; the job is the
    /// handle's own, so later kills would be harmless, but none follow.
    pub(crate) async fn finish(&self) -> bool {
        let confirmed = self.kill();
        self.armed.store(false, Ordering::Release);
        confirmed
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
        if let Some(job) = self.job.take() {
            // SAFETY: closed once, here.
            let _ = unsafe { CloseHandle(job) };
        }
    }
}

/// Let a child created suspended run: resume its thread.
fn resume(pid: u32) -> Result<(), Failure> {
    let failed =
        |error: windows::core::Error| Failure::failed(format!("cannot start the command: {error}"));
    let mut resumed = 0;
    // SAFETY: a snapshot of the system's threads, walked with an entry of
    // the size it states and then closed; a thread of `pid` is opened only
    // to resume it, and closed.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).map_err(failed)?;
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut walked = Thread32First(snapshot, &mut entry);
        while walked.is_ok() {
            if entry.th32OwnerProcessID == pid
                && let Ok(thread) = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)
            {
                if ResumeThread(thread) != u32::MAX {
                    resumed += 1;
                }
                let _ = CloseHandle(thread);
            }
            walked = Thread32Next(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
    }
    if resumed == 0 {
        return Err(Failure::failed(
            "cannot start the command: its thread was not found",
        ));
    }
    Ok(())
}

pub fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}
