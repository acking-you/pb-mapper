//! Processes on a Unix host (macOS, Linux): each child leads a process
//! group, killed whole; and the host's name.

use std::sync::atomic::{AtomicBool, Ordering};
use tokio::process::{Child, Command};

/// Make `command`'s child the leader of a process group of its own.
pub(crate) fn contain(command: &mut Command) {
    command.process_group(0);
}

/// The process group a child leads.
pub(crate) struct Tree {
    group: Option<i32>,
    /// Cleared once the tree is known gone: a process group's number is
    /// reused after its last process, and must not be signalled then.
    armed: AtomicBool,
}

impl Tree {
    /// The group `child` leads, which `contain` made it lead.
    pub(crate) fn adopt(child: &Child) -> Result<Self, pb_mapper_computer_proto::Failure> {
        Ok(Self {
            group: child.id().and_then(|pid| i32::try_from(pid).ok()),
            armed: AtomicBool::new(true),
        })
    }

    /// Kill every process of the tree. Best effort; never blocks.
    pub(crate) fn kill(&self) -> bool {
        if !self.armed.load(Ordering::Acquire) {
            return true;
        }
        if let Some(group) = self.group {
            // SAFETY: a signal to a process group this host made, still armed.
            return unsafe { libc::killpg(group, libc::SIGKILL) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        }
        true
    }

    /// Kill what is left of the tree once its first process has exited and
    /// been reaped, then never signal it again: its group's number may be
    /// another group's later.
    pub(crate) fn finish(&self) -> bool {
        let confirmed = self.kill();
        self.armed.store(false, Ordering::Release);
        confirmed
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

pub fn hostname() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: a writable buffer and its length; the name is NUL-terminated
    // when it fits.
    if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } != 0 {
        return String::new();
    }
    let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(buffer.get(..end).unwrap_or_default()).into_owned()
}
