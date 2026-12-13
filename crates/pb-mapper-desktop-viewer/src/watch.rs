//! Status as a stream: `Viewer::watch` publishes a status when it changes,
//! and ends with the viewer.
use crate::{NoticeInfo, Viewer, ViewerState, ViewerStatus};
use std::time::Duration;
use tokio::sync::watch;

impl Viewer {
    /// This viewer's status now, then each time it changes, sampled every
    /// `every`. What moves with every frame is no change: `stats`,
    /// `presented`, `last_video_age_ms`, `fresh` and a notice's age (each new
    /// notice has a new `seq`); read them with [`Self::status`], or
    /// [`Self::view`] per frame. The stream ends, `changed()` failing, after
    /// the stopped status. Dropping every receiver ends its task. Needs a
    /// Tokio runtime.
    pub fn watch(&self, every: Duration) -> watch::Receiver<ViewerStatus> {
        let handle = self.status_handle();
        pb_mapper_core::watch::sampled(
            every,
            self.status(),
            move || Some(handle.status()),
            std::future::pending::<Option<ViewerStatus>>(),
            |status| status.state == ViewerState::Stopped,
            same_viewer,
        )
    }
}

/// The same viewer status, what moves with every frame aside.
fn same_viewer(a: &ViewerStatus, b: &ViewerStatus) -> bool {
    let ViewerStatus {
        operators,
        agent_activity,
        room,
        access,
        state,
        stage,
        reason,
        message,
        control_allowed,
        controlling,
        control_wanted,
        fresh: _,
        paused,
        generation,
        display,
        desktop,
        video,
        presented: _,
        last_video_age_ms: _,
        quality,
        modes,
        displays,
        host_os,
        capabilities,
        notice,
        decoder,
        stats: _,
    } = a;
    agent_activity.map(|a| a.seq) == b.agent_activity.map(|a| a.seq)
        && match (operators, &b.operators) {
            (Some(a), Some(b)) => {
                a.me == b.me
                    && a.roster.seq == b.roster.seq
                    && a.roster
                        .operators
                        .iter()
                        .map(|m| (m.participant, m.activity.map(|a| a.seq)))
                        .eq(b
                            .roster
                            .operators
                            .iter()
                            .map(|m| (m.participant, m.activity.map(|a| a.seq))))
            }
            (a, b) => a.is_none() && b.is_none(),
        }
        && *room == b.room
        && *access == b.access
        && *state == b.state
        && *stage == b.stage
        && *reason == b.reason
        && *message == b.message
        && *control_allowed == b.control_allowed
        && *controlling == b.controlling
        && *control_wanted == b.control_wanted
        && *paused == b.paused
        && *generation == b.generation
        && *display == b.display
        && *desktop == b.desktop
        && *video == b.video
        && *quality == b.quality
        && *modes == b.modes
        && *displays == b.displays
        && *host_os == b.host_os
        && *capabilities == b.capabilities
        && match (notice, &b.notice) {
            (Some(a), Some(b)) => same_notice(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
        && *decoder == b.decoder
}

fn same_notice(a: &NoticeInfo, b: &NoticeInfo) -> bool {
    let NoticeInfo {
        code,
        message,
        seq,
        age_ms: _,
    } = a;
    *code == b.code && *message == b.message && *seq == b.seq
}
