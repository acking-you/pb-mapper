//! Thread C's view of the host's displays, and a viewer's switch to another
//! of them.

use super::{Clock, Engine, link_lost};
use crate::{
    Backend, DesktopKind, FailureKind, ModeList, failure_kind,
    protocol::{DisplayList, NoticeCode, StateReason},
};
use std::time::{Duration, Instant};

/// How often a context check reads the host's displays again while a viewer
/// reads them: one plugged in, or woken, meanwhile reaches its menu within
/// this.
pub(super) const DISPLAYS_REFRESH: Duration = Duration::from_secs(2);

impl<B: Backend, K: Clock> Engine<B, K> {
    /// A viewer's switch to the host display `id`. The display shared now
    /// needs nothing while its picture comes through; while it does not (a
    /// display still waking, or unplugged) it is opened again, so a viewer
    /// can always go back. Refused with a notice unless the viewer
    /// controls, the secure desktop does not show, `id` is listed, and no
    /// changed mode is still settling, which the switch would change again.
    /// The switch is the room's: a mode changed on the display shared now
    /// goes back first (on a display that is gone, the change went with
    /// it), and the new display is a new context, checked at once: a new
    /// generation, an IDR, held input released, the encoder built at the
    /// new size and its modes read, for every viewer.
    pub(super) fn select_display(&mut self, idx: usize, id: u32, now: Instant) {
        let controls = self.slots[idx]
            .as_ref()
            .is_some_and(|slot| slot.state.record.controlling)
            && self.slot_allowed(idx);
        let shared = self.unavailable.is_none()
            && self
                .context
                .as_ref()
                .is_some_and(|context| context.display.id == id);
        if controls && shared {
            return;
        }
        let secure = self
            .context
            .as_ref()
            .is_some_and(|context| context.desktop != DesktopKind::Ordinary)
            || matches!(self.unavailable, Some((StateReason::SecureDesktop, _)));
        let refused = if !controls {
            Some("control of the remote computer is needed to switch its display")
        } else if secure {
            Some("the remote display cannot change while the secure desktop shows")
        } else if self
            .displays
            .as_ref()
            .is_none_or(|displays| displays.get(id).is_none())
        {
            Some("the remote computer does not list that display")
        } else if self.settle_until.is_some_and(|until| now < until)
            && self.modes.as_ref().is_some_and(ModeList::changed)
        {
            Some("the remote resolution is still changing")
        } else {
            None
        };
        if let Some(refused) = refused {
            self.notice_slot(idx, NoticeCode::DisplaySwitchFailed, refused.into(), now);
            return;
        }
        // A resolution a viewer chose belongs to the display it chose it on.
        match self.backend.restore_display_mode() {
            Ok(changed) => self.mode_changed(changed, now),
            Err(failure) if link_lost(&failure) => {
                self.fatal = Some(failure);
                return;
            }
            // Gone, and its mode with it: the backend lets go of the change.
            Err(failure) if failure_kind(&failure) == Some(FailureKind::DisplayLost) => {}
            Err(failure) => {
                self.notice_slot(
                    idx,
                    NoticeCode::DisplaySwitchFailed,
                    failure.to_string(),
                    now,
                );
                return;
            }
        }
        match self.backend.select_display(id) {
            Ok(()) => {
                self.context_due = now;
                let _ = self.geometry(now);
            }
            Err(failure) if link_lost(&failure) => {
                self.fatal = Some(failure);
            }
            Err(failure) => {
                self.notice_slot(
                    idx,
                    NoticeCode::DisplaySwitchFailed,
                    failure.to_string(),
                    now,
                );
                self.read_displays(now);
            }
        }
    }

    /// The host's displays as the backend lists them now, for every viewer,
    /// while one reads them (`display_switch`): a session whose viewers
    /// read none asks the backend nothing. A failure keeps the last list.
    /// Read again `DISPLAYS_REFRESH` later.
    pub(super) fn read_displays(&mut self, now: Instant) {
        self.displays_due = now + DISPLAYS_REFRESH;
        if !self.slots.iter().flatten().any(|slot| slot.display_switch) {
            return;
        }
        let displays = match self.backend.displays() {
            Ok(displays) => displays.and_then(DisplayList::listed),
            Err(failure) => {
                tracing::debug!(
                    target: "pb_mapper_desktop::session",
                    event = "displays_unread",
                    detail = %failure,
                );
                return;
            }
        };
        if displays == self.displays {
            return;
        }
        self.displays = displays;
        for slot in self.slots.iter_mut().flatten() {
            slot.state.record.displays.clone_from(&self.displays);
        }
    }

    /// At a context check that found nothing changed, or could not read the
    /// display: the displays again once `DISPLAYS_REFRESH` has passed, so
    /// that a display plugged in or out meanwhile reaches the menu.
    pub(super) fn refresh_displays(&mut self, now: Instant) {
        if now >= self.displays_due {
            self.read_displays(now);
        }
    }
}
