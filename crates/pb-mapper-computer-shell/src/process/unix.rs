//! Processes on a Unix host (macOS, Linux): each child leads a process
//! group, killed whole; and the host's name.

use nix::{
    errno::Errno,
    sys::signal::{Signal, killpg},
    unistd::{Pid, gethostname},
};
use parking_lot::Mutex;
use tokio::process::{Child, Command};

/// Make `command`'s child the leader of a process group of its own.
pub(crate) fn contain(command: &mut Command) {
    command.process_group(0);
}

/// Serialize cancellation with retiring a job's group number. Once the
/// last process is reaped, another group may be given the same number.
pub(crate) struct Tree {
    group: Mutex<Option<Pid>>,
}

impl Tree {
    pub(crate) fn adopt(child: &Child) -> Result<Self, pb_mapper_computer_proto::Failure> {
        let group = child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .filter(|&pid| pid > 1)
            .ok_or_else(|| {
                pb_mapper_computer_proto::Failure::failed("missing child process group")
            })?;
        Ok(Self {
            group: Mutex::new(Some(Pid::from_raw(group))),
        })
    }

    pub(crate) fn kill(&self) {
        let mut group = self.group.lock();
        if let Some(id) = *group
            && killpg(id, Signal::SIGKILL) == Err(Errno::ESRCH)
        {
            *group = None;
        }
    }

    /// Retire the group before the final signal. No lock spans a wait.
    pub(crate) async fn finish(&self) -> bool {
        let Some(group) = self.group.lock().take() else {
            return true;
        };
        match killpg(group, Signal::SIGKILL) {
            Ok(()) | Err(Errno::ESRCH) => true,
            #[cfg(target_vendor = "apple")]
            Err(Errno::EPERM) => reaped(group).await,
            Err(_) => false,
        }
    }
}

// Darwin's killpg skips zombies and can return EPERM until their parent
// reaps them. Only ESRCH confirms disappearance. Probe with signal zero:
// never repeat a destructive signal against a potentially reused number.
#[cfg(target_vendor = "apple")]
async fn reaped(group: Pid) -> bool {
    use tokio::time::{Duration, sleep, timeout};

    timeout(crate::exec::DRAIN_AFTER_EXIT, async {
        loop {
            match killpg(group, None) {
                Err(Errno::ESRCH) => return true,
                Err(Errno::EPERM) => sleep(Duration::from_millis(10)).await,
                _ => return false,
            }
        }
    })
    .await
    .unwrap_or(false)
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

pub fn hostname() -> String {
    gethostname()
        .unwrap_or_default()
        .into_string()
        .unwrap_or_else(|name| name.to_string_lossy().into_owned())
}
