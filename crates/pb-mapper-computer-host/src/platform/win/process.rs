//! Processes on a Windows host: each child in a job object, killed whole;
//! `cmd`'s own command line; and the host's name.

use pb_mapper_computer_proto::Failure;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::process::{Child, Command};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};

/// No console window for a console program; a GUI program still shows.
pub(crate) fn contain(command: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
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
    /// `child` in a job object of its own. Fails when it cannot be put in
    /// one: a child that could not be killed whole is not run.
    pub(crate) fn adopt(child: &Child) -> Result<Self, Failure> {
        // A child already gone has nothing left to contain.
        let Some(process) = child.raw_handle() else {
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
        Ok(Self {
            job: Some(job),
            armed: AtomicBool::new(true),
        })
    }

    /// Kill every process of the tree. Best effort; never blocks.
    pub(crate) fn kill(&self) {
        if !self.armed.load(Ordering::Acquire) {
            return;
        }
        if let Some(job) = self.job {
            // SAFETY: the job handle stays open until drop.
            let _ = unsafe { TerminateJobObject(job, 1) };
        }
    }

    /// Kill what is left once the first process exited; the job is the
    /// handle's own, so later kills would be harmless, but none follow.
    pub(crate) fn finish(&self) {
        self.kill();
        self.armed.store(false, Ordering::Release);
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

pub(crate) fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}
