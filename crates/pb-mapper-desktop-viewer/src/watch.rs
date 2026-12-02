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
    *state == b.state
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

#[cfg(test)]
mod tests {
    use super::same_viewer;
    use crate::{
        DecoderInfo, DesktopKind, NoticeCode, NoticeInfo, PresentedInfo, QualityPreset,
        ViewerState, ViewerStats, ViewerStatus,
    };

    /// What moves with every frame or with the clock is no change; a new
    /// notice, or anything else about the session, is.
    #[test]
    fn what_moves_with_frames_or_the_clock_is_no_change() {
        let viewer = ViewerStatus {
            state: ViewerState::Streaming,
            stage: None,
            reason: None,
            message: String::new(),
            control_allowed: true,
            controlling: false,
            control_wanted: None,
            fresh: false,
            paused: false,
            generation: 1,
            display: None,
            desktop: DesktopKind::Ordinary,
            video: None,
            presented: None,
            last_video_age_ms: None,
            quality: QualityPreset::Balanced,
            modes: None,
            displays: None,
            host_os: None,
            capabilities: Vec::new(),
            notice: Some(NoticeInfo {
                code: NoticeCode::Locked,
                message: String::new(),
                seq: 1,
                age_ms: 0,
            }),
            decoder: DecoderInfo::default(),
            stats: ViewerStats::default(),
        };
        let mut framed = viewer.clone();
        framed.fresh = true;
        framed.presented = Some(PresentedInfo {
            generation: 1,
            frame_id: 2,
            age_ms: 3,
        });
        framed.last_video_age_ms = Some(4);
        framed.stats.presented_fps = 60.0;
        framed.notice.as_mut().unwrap().age_ms = 5;
        assert!(same_viewer(&viewer, &framed));
        framed.notice.as_mut().unwrap().seq = 2;
        assert!(!same_viewer(&viewer, &framed));
    }
}
