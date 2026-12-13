//! Thread C's input lane and the control grant.

use super::{Clock, Engine, LeftPress, ShapeLook, link_lost};
use crate::{
    Backend, Button, Input, InputEvent,
    idr::IdrReason,
    input::held::Pressed,
    lane::LaneCommand,
    protocol::{MAX_VIEWERS, NoticeCode, StateReason},
};
use std::time::{Duration, Instant};

/// The least time between two helper lease renewals.
const LEASE_RENEW_MIN: Duration = Duration::from_millis(250);

impl<B: Backend, K: Clock> Engine<B, K> {
    fn other_slots_hold_any(&self, idx: usize) -> bool {
        self.slots
            .iter()
            .enumerate()
            .any(|(j, slot)| j != idx && slot.as_ref().is_some_and(|s| !s.held.is_empty()))
    }

    fn other_slots_hold(&self, idx: usize, pressed: Pressed) -> bool {
        self.slots
            .iter()
            .enumerate()
            .any(|(j, slot)| j != idx && slot.as_ref().is_some_and(|s| s.held.contains(pressed)))
    }

    /// Release held OS inputs attributable exclusively to slot `idx`.
    pub(super) fn release_slot_inputs(&mut self, idx: usize) {
        let _lease = self.slots[idx].as_mut().and_then(|s| s.input_lease.take());
        if !self.other_slots_hold_any(idx) {
            self.backend.release();
            self.last_scroll_slot = None;
            if let Some(slot) = &mut self.slots[idx] {
                slot.held.clear();
            }
            return;
        }
        if self.context.is_none() {
            self.backend.release();
            self.last_scroll_slot = None;
            if let Some(slot) = &mut self.slots[idx] {
                slot.held.clear();
            }
            return;
        }
        if self
            .slots
            .get(idx)
            .and_then(Option::as_ref)
            .is_some_and(|slot| self.last_scroll_slot == Some(slot.slot))
        {
            self.backend.forget_scroll();
            self.last_scroll_slot = None;
        }
        let mut to_release = Vec::new();
        if let Some(slot) = &mut self.slots[idx] {
            slot.held.release(|pressed| {
                to_release.push(pressed);
                Ok(())
            });
        }
        for pressed in to_release {
            if !self.other_slots_hold(idx, pressed)
                && let Some(context) = &self.context
            {
                let release_input = pressed.into_release_input();
                if self
                    .backend
                    .input_in_context(context, &release_input)
                    .is_err()
                    && let Some(permit) = self.slots[idx]
                        .as_ref()
                        .and_then(|slot| slot.shared.access.as_ref())
                {
                    permit.uncertain();
                }
            }
        }
    }

    pub(super) fn sync_lease(&mut self) {
        let any_controlling = self
            .slots
            .iter()
            .flatten()
            .any(|slot| slot.state.record.controlling);
        if !any_controlling {
            self.lease = None;
        }
    }

    /// A full lane means input is late beyond repair: end control rather than
    /// inject a burst the user no longer expects.
    pub(super) fn slot_congested(&mut self, idx: usize) {
        self.release_slot_control(idx);
        if let Some(slot) = &mut self.slots[idx] {
            slot.control_note = Some((
                StateReason::InputCongestion,
                "input arrived faster than the host could apply it; request control again".into(),
            ));
        }
    }

    /// The lane overflowed: its input is late beyond repair, only counted as
    /// taken, and control ends. A display mode command or a display switch
    /// is not input and runs, the owner's restore above all, which the host
    /// already said was queued. A viewer's is checked against control as the
    /// lane leaves it: after the viewer's own release or pause it is
    /// refused, as a drain refuses it, and a grant queued in the lane is not
    /// taken, as control ends anyway. Nothing runs once cancelled.
    pub(super) fn slot_overflowed(&mut self, idx: usize) {
        let Some(slot) = &mut self.slots[idx] else {
            return;
        };
        let mut drained = std::mem::take(&mut slot.drained);
        slot.shared.lane.drain_into(&mut drained);
        for (command, _, revision) in drained.drain(..) {
            if !self.current_command(idx, revision) {
                continue;
            }
            let cancelled = self.room.cancel.is_cancelled()
                || self.slots[idx]
                    .as_ref()
                    .is_none_or(|slot| slot.shared.cancel.is_cancelled() || !slot.shared.live());
            match command {
                LaneCommand::Input(event) => {
                    self.slot_taken(idx, &event);
                }
                LaneCommand::DisplayMode(command) if !cancelled => {
                    let now = self.clock.now();
                    self.display_mode(Some(idx), command, now);
                }
                LaneCommand::SelectDisplay(id) if !cancelled => {
                    let now = self.clock.now();
                    self.select_display(idx, id, now);
                }
                // `congested` below releases control in full.
                LaneCommand::Control { enabled: false } | LaneCommand::EndControl => {
                    if let Some(slot) = &mut self.slots[idx] {
                        slot.state.record.controlling = false;
                    }
                }
                LaneCommand::DisplayMode(_)
                | LaneCommand::SelectDisplay(_)
                | LaneCommand::Unlock(_)
                | LaneCommand::Control { enabled: true }
                | LaneCommand::Release => {}
            }
        }
        if let Some(slot) = &mut self.slots[idx] {
            slot.drained = drained;
        }
        self.slot_congested(idx);
    }

    /// Execute every queued command in order. False when cancelled: the rest
    /// of the lane is dropped, never executed.
    pub(super) fn drain_slot_lane(&mut self, idx: usize) -> bool {
        let Some(slot) = &mut self.slots[idx] else {
            return true;
        };
        if slot.shared.access.is_some()
            && slot.state.record.control_allowed
            && slot.writing.as_ref().is_none_or(|w| !w.current())
        {
            return true;
        }
        if !slot.shared.lane.pending() {
            return true;
        }
        // One batch runs without another source moving the OS pointer
        // or modifying a held key. Never block the capture loop.
        let Some(lease) = slot
            .input_lease
            .take()
            .or_else(|| self.room.policy.operators.try_input())
        else {
            return true;
        };
        let mut drained = std::mem::take(&mut slot.drained);
        slot.shared.lane.drain_through(
            &mut drained,
            slot.state.record.access.map_or(u64::MAX, |a| a.revision),
        );
        let mut finished = true;
        for (command, received, revision) in drained.drain(..) {
            if !self.current_command(idx, revision) {
                continue;
            }
            let cancelled = self.room.cancel.is_cancelled()
                || self.slots[idx]
                    .as_ref()
                    .is_none_or(|slot| slot.shared.cancel.is_cancelled() || !slot.shared.live());
            if cancelled {
                // The rest drop with the drain, never run.
                finished = false;
                break;
            }
            let now = self.clock.now();
            self.window.wait(now.saturating_duration_since(received));
            self.execute_slot(idx, command, now);
        }
        if let Some(slot) = &mut self.slots[idx] {
            slot.drained = drained;
            slot.retain_input(Some(lease));
        }
        finished
    }

    fn current_command(&self, idx: usize, revision: u64) -> bool {
        revision == 0
            || self.slots[idx]
                .as_ref()
                .and_then(|s| s.shared.access.as_ref())
                .is_some_and(|p| p.live() && p.access().revision == revision)
    }

    fn execute_slot(&mut self, idx: usize, command: LaneCommand, now: Instant) {
        // A display mode, display switch or unlock command is never held
        // behind a drag, nor ends one.
        let holding = self.slots[idx]
            .as_ref()
            .is_some_and(|slot| slot.hold.until.is_some());
        if holding
            && !matches!(
                command,
                LaneCommand::DisplayMode(_)
                    | LaneCommand::SelectDisplay(_)
                    | LaneCommand::Unlock(_)
            )
        {
            if !matches!(
                command,
                LaneCommand::Release
                    | LaneCommand::EndControl
                    | LaneCommand::Control { enabled: false }
            ) {
                let pushed = self.slots[idx]
                    .as_mut()
                    .is_some_and(|slot| slot.hold.push(command));
                if !pushed {
                    self.slot_congested(idx);
                }
                return;
            }
            // Ending control drops the whole hold: nothing in it was injected.
            self.drop_slot_held(idx);
        }
        match command {
            LaneCommand::Control { enabled } => self.slot_control(idx, enabled),
            LaneCommand::Release => self.release_slot_inputs(idx),
            LaneCommand::EndControl => self.release_slot_control(idx),
            LaneCommand::Input(event) => match self.drag_guard(idx, &event, now) {
                Some(until) => {
                    if let Some(slot) = &mut self.slots[idx] {
                        slot.hold.until = Some(until);
                        slot.hold.push(LaneCommand::Input(event));
                    }
                }
                None => self.slot_input(idx, event, now),
            },
            LaneCommand::DisplayMode(command) => self.display_mode(Some(idx), command, now),
            LaneCommand::SelectDisplay(id) => self.select_display(idx, id, now),
            LaneCommand::Unlock(password) => self.slot_unlock(idx, password.as_str(), now),
        }
    }

    /// When an admitted left press that starts a drag follows a click within
    /// the OS double-click time and box, it must wait until the returned time
    /// so the two never merge into a double click.
    fn drag_guard(&mut self, idx: usize, event: &InputEvent, now: Instant) -> Option<Instant> {
        let Input::Button {
            button: Button::Left,
            down: true,
            drag_start: true,
        } = event.input
        else {
            return None;
        };
        if !self.slot_allowed(idx) {
            return None;
        }
        let guard = self.backend.double_click_guard()?;
        let slot = self.slots[idx].as_ref()?;
        if !slot.state.record.controlling
            || !slot
                .shared
                .auth
                .lock()
                .admits(event.generation, event.frame_id, now)
        {
            return None;
        }
        let pointer = slot
            .pointer
            .or_else(|| self.last_pointer_owner.map(|(_, x, y)| (x, y)))?;
        self.last_left_press?.drag_deadline(pointer, guard, now)
    }

    /// The hold ended: each held command runs the full input path now, as if
    /// it had just left the lane. False when cancelled.
    pub(super) fn release_slot_hold(&mut self, idx: usize) -> bool {
        let Some(slot) = &mut self.slots[idx] else {
            return true;
        };
        let lease = slot.input_lease.take();
        let held = slot.hold.release();
        for command in held {
            let cancelled = self.room.cancel.is_cancelled()
                || self.slots[idx]
                    .as_ref()
                    .is_none_or(|slot| slot.shared.cancel.is_cancelled() || !slot.shared.live());
            if cancelled {
                return false;
            }
            let now = self.clock.now();
            self.execute_slot(idx, command, now);
        }
        if let Some(slot) = &mut self.slots[idx] {
            slot.retain_input(lease);
        }
        true
    }

    pub(super) fn slot_allowed(&self, idx: usize) -> bool {
        self.allowed()
            && self.slots[idx].as_ref().is_some_and(|slot| {
                slot.shared.access.is_none()
                    || (slot.writing.as_ref().is_some_and(|w| w.current())
                        && slot.shared.can_write())
            })
    }

    pub(super) fn allowed(&self) -> bool {
        self.room.policy.allowed() && self.room.policy.get() == self.policy
    }

    /// Wake a locked host display and submit its login password when control
    /// is allowed at the host, even while `CaptureUnavailable` hides the lock
    /// screen from ScreenCaptureKit.
    fn slot_unlock(&mut self, idx: usize, password: &str, now: Instant) {
        if !self.slot_allowed(idx) {
            self.notice_slot(
                idx,
                NoticeCode::UnlockFailed,
                "control is not authorized at the host".into(),
                now,
            );
            return;
        }
        let _seat = match self.reserve_operator(idx) {
            Ok(seat) => seat,
            Err(error) => {
                self.notice_slot(idx, NoticeCode::UnlockFailed, error.to_string(), now);
                return;
            }
        };
        if self.lease.is_none()
            && let Some(admission) = &self.admission
        {
            match admission.acquire() {
                Ok(lease) => self.lease = Some(lease),
                Err(failure) => {
                    self.notice_slot(idx, NoticeCode::UnlockFailed, failure.to_string(), now);
                    return;
                }
            }
        }
        if !self.slot_allowed(idx) {
            self.sync_lease();
            return;
        }
        let unlocked = self.backend.unlock(password);
        self.sync_lease();
        let after = self.clock.now();
        match unlocked {
            Ok(()) => {
                self.input_injected(after);
                self.context_due = after;
                let _ = self.geometry(after);
            }
            Err(failure) if link_lost(&failure) => {
                self.fatal = Some(failure);
            }
            Err(failure) => {
                self.notice_slot(idx, NoticeCode::UnlockFailed, failure.to_string(), after);
            }
        }
    }

    fn reserve_operator(
        &self,
        idx: usize,
    ) -> std::io::Result<Option<pb_mapper_desktop_access::operators::Seat>> {
        use pb_mapper_desktop_proto::access::OperatorKind;
        let Some(slot) = &self.slots[idx] else {
            return Ok(None);
        };
        if slot.shared.access.is_some() || slot.legacy_seat.is_some() {
            return Ok(None);
        }
        let kind = if slot.shared.stills {
            OperatorKind::Agent
        } else {
            OperatorKind::Human
        };
        self.room.policy.operators.reserve(kind, None).map(Some)
    }

    fn slot_control(&mut self, idx: usize, enabled: bool) {
        let allowed = self.slot_allowed(idx);
        let Some(currently_controlling) = self.slots[idx]
            .as_ref()
            .map(|slot| slot.state.record.controlling)
        else {
            return;
        };
        // A request repeated on a delayed link must not reset the desktop
        // generation, the decoder or an active lease.
        if enabled && allowed && currently_controlling {
            return;
        }
        if !enabled && !currently_controlling {
            self.release_slot_inputs(idx);
            return;
        }
        // Granting control requires a new presentation. Preserve the
        // previous foreground marker across this specific generation
        // change so the refresh cannot silently retarget a pending click.
        let focus = self.slots[idx]
            .as_ref()
            .filter(|_| enabled && allowed && !currently_controlling)
            .and_then(|slot| slot.still_focus);
        self.release_slot_control(idx);
        if let Some(slot) = &mut self.slots[idx] {
            slot.still_focus = focus;
            slot.control_note = None;
        }
        if !enabled {
            return;
        }
        if !allowed {
            if let Some(slot) = &mut self.slots[idx] {
                slot.control_note = Some((
                    StateReason::ControlDenied,
                    "control is not authorized at the host".into(),
                ));
            }
            return;
        }
        let legacy_seat = match self.reserve_operator(idx) {
            Ok(seat) => seat,
            Err(error) => {
                if let Some(slot) = &mut self.slots[idx] {
                    slot.control_note = Some((StateReason::ControlDenied, error.to_string()));
                }
                return;
            }
        };
        if self.lease.is_none()
            && let Some(admission) = &self.admission
        {
            match admission.acquire() {
                Ok(lease) => self.lease = Some(lease),
                Err(failure) => {
                    if let Some(slot) = &mut self.slots[idx] {
                        slot.control_note = Some((StateReason::ControlDenied, failure.to_string()));
                    }
                    return;
                }
            }
        }
        if let Some(slot) = &mut self.slots[idx] {
            slot.legacy_seat = legacy_seat;
            slot.state.record.controlling = true;
        }
    }

    /// Count `event` as taken off the lane, applied or not. A cursor report
    /// carries the last sequence taken, which tells the viewer what the report
    /// already reflects. False for a sequence already taken.
    pub(super) fn slot_taken(&mut self, idx: usize, event: &InputEvent) -> bool {
        let Some(slot) = &mut self.slots[idx] else {
            return false;
        };
        if event.sequence <= slot.sequence {
            return false;
        }
        slot.sequence = event.sequence;
        if matches!(event.input, Input::Move { .. }) {
            slot.cursor.took_move();
        }
        true
    }

    /// Drop every held command, none of which was injected; held input
    /// counts as taken.
    pub(super) fn drop_slot_held(&mut self, idx: usize) {
        let Some(slot) = &mut self.slots[idx] else {
            return;
        };
        let released = slot.hold.release();
        for command in released {
            if let LaneCommand::Input(event) = command {
                self.slot_taken(idx, &event);
            }
        }
    }

    fn slot_input(&mut self, idx: usize, event: InputEvent, now: Instant) {
        if !self.slot_taken(idx, &event) {
            return;
        }
        // The injection boundary checks the desktop for every input; this
        // checks it only when a check is due.
        if (self.check_due(now) && !self.geometry(now))
            || !self.slot_allowed(idx)
            || !self.slots[idx]
                .as_ref()
                .is_some_and(|slot| slot.state.record.controlling)
        {
            return;
        }
        let admitted = self.slot_live(idx)
            && self.slots[idx].as_ref().is_some_and(|slot| {
                slot.shared
                    .auth
                    .lock()
                    .admits(event.generation, event.frame_id, now)
            });
        if !admitted {
            // The screen changed or the presented frame is stale: wait for a
            // fresh frame, and hold nothing for this viewer meanwhile.
            self.release_slot_inputs(idx);
            return;
        }
        if let Some(slot) = &self.slots[idx]
            && slot.shared.stills
        {
            use pb_mapper_desktop_access::PauseReason;
            let interruption = match (self.context.as_ref(), slot.still_focus) {
                (Some(context), Some((since, focus))) if event.frame_id >= since => {
                    match self.backend.focus_marker(context) {
                        Ok(current) if current == focus => None,
                        Ok(_) => Some(PauseReason::Focus),
                        Err(f)
                            if crate::failure_kind(&f)
                                == Some(crate::FailureKind::SecureDesktop) =>
                        {
                            Some(PauseReason::SecureDesktop)
                        }
                        Err(_) => Some(PauseReason::Display),
                    }
                }
                _ => Some(PauseReason::Focus),
            };
            if let Some(reason) = interruption {
                slot.shared.interrupt(reason);
                self.release_slot_control(idx);
                return;
            }
        }
        let lock = matches!(event.input, Input::Lock {});
        let injected = self.inject_slot_input(idx, &event.input);
        if injected.is_ok() {
            self.input_injected(now);
        }
        match injected {
            Ok(()) if lock => self.notice_all(
                NoticeCode::Locked,
                "The remote computer is locked".into(),
                now,
            ),
            Ok(()) => {
                if let Some(slot) = &mut self.slots[idx] {
                    if matches!(
                        event.input,
                        Input::Button {
                            button: Button::Left,
                            down: true,
                            ..
                        }
                    ) {
                        self.last_left_press = slot
                            .pointer
                            .or_else(|| self.last_pointer_owner.map(|(_, x, y)| (x, y)))
                            .map(|position| LeftPress { at: now, position });
                    }
                    if let Input::Move { x, y } = event.input {
                        slot.pointer = Some((x, y));
                        slot.cursor.injected(x, y);
                        self.last_pointer_owner = Some((slot.slot, x, y));
                        self.mover_moved_since_sample = true;
                        // The shape the move gives the pointer goes to this
                        // controller soon after the app sets it, not at the
                        // next sample.
                        if slot.cursor_shapes && self.cursor_shapes {
                            self.shape_due = Some(ShapeLook::after_move(self.shape_due, now));
                        }
                    }
                }
                self.note_input(idx, &event.input);
                if let Input::Move { x, y } = event.input {
                    self.publish_peer_cursor(
                        idx,
                        i32::try_from(x).unwrap_or(i32::MAX),
                        i32::try_from(y).unwrap_or(i32::MAX),
                    );
                }
            }
            Err(failure) => {
                if link_lost(&failure) {
                    self.fatal = Some(failure);
                    return;
                }
                // A desktop change invalidates the event while control stays granted.
                let Some(generation) = self.slots[idx]
                    .as_ref()
                    .map(|slot| slot.state.record.generation)
                else {
                    return;
                };
                if !self.geometry(now)
                    || self.slots[idx]
                        .as_ref()
                        .is_none_or(|slot| slot.state.record.generation != generation)
                {
                    return;
                }
                if lock {
                    // Nothing was held down, so control stays.
                    self.notice_slot(idx, NoticeCode::LockFailed, failure.to_string(), now);
                    return;
                }
                // A live picture is not proof of working control. End the
                // grant and keep the failure until the viewer asks for control
                // again; queued presses are never replayed.
                self.release_slot_control(idx);
                if let Some(slot) = &mut self.slots[idx] {
                    slot.control_note =
                        Some((StateReason::InputFailed, format!("input_failed: {failure}")));
                }
            }
        }
    }

    /// Publish successful input under its own host-assigned number.
    fn note_input(&mut self, idx: usize, input: &Input) {
        use crate::input::ExhaustiveInput;
        use pb_mapper_desktop_proto::activity::{Kind, Position, Source};
        let Some(slot) = &mut self.slots[idx] else {
            return;
        };
        let Some(context) = self
            .context
            .as_ref()
            .filter(|c| c.desktop == crate::DesktopKind::Ordinary)
        else {
            return;
        };
        let kind = match input.exhaustive() {
            ExhaustiveInput::Move { .. } if slot.held.contains(Pressed::Button(Button::Left)) => {
                Kind::Drag
            }
            ExhaustiveInput::Move { .. } => Kind::Move,
            ExhaustiveInput::Button {
                drag_start: true, ..
            } => Kind::Drag,
            ExhaustiveInput::Button { down: true, .. } => Kind::Click,
            ExhaustiveInput::Wheel { .. } | ExhaustiveInput::Scroll { .. } => Kind::Scroll,
            ExhaustiveInput::Text { .. } => Kind::Typing,
            ExhaustiveInput::Key { down: true, .. }
            | ExhaustiveInput::PhysicalKey { down: true, .. } => Kind::Keys,
            ExhaustiveInput::Button { .. }
            | ExhaustiveInput::Key { .. }
            | ExhaustiveInput::PhysicalKey { .. }
            | ExhaustiveInput::Lock {} => return,
        };
        let display = &context.display;
        let point = slot.pointer.map(|(x, y)| Position {
            display: display.id,
            width: display.width,
            height: display.height,
            x,
            y,
        });
        if let Some(participant) = slot.participant() {
            self.room
                .policy
                .operators
                .observe(participant, Source::Desktop, kind, point);
        }
        if !slot.shared.stills {
            return;
        }
        let scope = slot
            .state
            .record
            .access
            .map(|a| (a.participant, a.revision));
        slot.activity_seq = self
            .room
            .policy
            .activity
            .publish(Source::Desktop, kind, point, scope)
            .seq;
    }

    fn inject_slot_input(&mut self, idx: usize, input: &Input) -> crate::Result<()> {
        let shared_hold = match *input {
            Input::Button {
                button,
                down: false,
                ..
            } => self.other_slots_hold(idx, Pressed::Button(button)),
            Input::Key { key, down: false } => self.other_slots_hold(idx, Pressed::Key(key)),
            Input::PhysicalKey { usage, down: false } => {
                self.other_slots_hold(idx, Pressed::Physical(usage))
            }
            _ => false,
        };
        let (Some(context), Some(slot)) = (&self.context, &mut self.slots[idx]) else {
            return Ok(());
        };
        if self.room.policy.operators.take_native_motion() {
            self.last_pointer_owner = None;
            self.mover_moved_since_sample = false;
        }
        if !slot.shared.can_write() || slot.writing.as_ref().is_some_and(|w| !w.current()) {
            return Err(crate::error("control withdrawn"));
        }
        if matches!(
            input,
            Input::Button { down: true, .. } | Input::Wheel { .. } | Input::Scroll { .. }
        ) && let Some(id) = slot.participant()
        {
            let (point, other) = self.room.policy.operators.pointer(id);
            if let Some(p) = point {
                let display = &context.display;
                if !p.on_display(display.id, display.width, display.height) {
                    return Err(crate::error("point at the active display before clicking"));
                }
                slot.pointer = Some((p.x, p.y));
            } else if other && slot.pointer.is_none() {
                return Err(crate::error("move your own pointer before clicking"));
            }
        }
        // When another controller moved the OS cursor in the meantime, return
        // the pointer to this viewer's last position before clicking/scrolling.
        if matches!(
            input,
            Input::Button { .. } | Input::Wheel { .. } | Input::Scroll { .. }
        ) && let Some((x, y)) = slot.pointer
            && self.last_pointer_owner != Some((slot.slot, x, y))
        {
            let reposition = Input::Move { x, y };
            self.backend.input_in_context(context, &reposition)?;
            self.last_pointer_owner = Some((slot.slot, x, y));
            self.mover_moved_since_sample = true;
            slot.cursor.injected(x, y);
        }
        if !slot.shared.can_write() || slot.writing.as_ref().is_some_and(|w| !w.current()) {
            return Err(crate::error("control withdrawn"));
        }
        if matches!(input, Input::Scroll { .. })
            && let Some(previous) = self.last_scroll_slot.replace(slot.slot)
            && previous != slot.slot
        {
            self.backend.forget_scroll();
        }
        let inject = |_| {
            if shared_hold {
                Ok(())
            } else {
                self.backend.input_in_context(context, input)
            }
        };
        use crate::input::ExhaustiveInput;
        match input.exhaustive() {
            ExhaustiveInput::Button { button, down, .. } => slot.held.button(button, down, inject),
            ExhaustiveInput::Key { key, down } => slot.held.key(key, down, inject),
            ExhaustiveInput::PhysicalKey { usage, down } => slot.held.physical(usage, down, inject),
            ExhaustiveInput::Move { .. }
            | ExhaustiveInput::Wheel { .. }
            | ExhaustiveInput::Scroll { .. }
            | ExhaustiveInput::Text { .. }
            | ExhaustiveInput::Lock {} => self.backend.input_in_context(context, input),
        }
    }

    /// Release held input once when the presented frame goes stale. Nothing
    /// is admitted again until a fresh presentation, so one release suffices.
    pub(super) fn release_slot_if_stale(&mut self, idx: usize, now: Instant) {
        let Some((controlling, fresh, already_released)) = self.slots[idx].as_ref().map(|slot| {
            (
                slot.state.record.controlling,
                slot.shared.auth.lock().fresh(now),
                slot.stale_released,
            )
        }) else {
            return;
        };
        if controlling && !fresh {
            self.drop_slot_held(idx);
            if !already_released {
                self.release_slot_inputs(idx);
                if let Some(slot) = &mut self.slots[idx] {
                    slot.stale_released = true;
                }
            }
        } else if let Some(slot) = &mut self.slots[idx] {
            slot.stale_released = false;
        }
    }

    pub(super) fn renew_leases(&mut self, now: Instant) {
        let mut should_present = false;
        for slot in self.slots.iter_mut().flatten() {
            if !slot.state.record.controlling
                || slot
                    .last_lease
                    .is_some_and(|at| now.saturating_duration_since(at) < LEASE_RENEW_MIN)
                || !slot.shared.auth.lock().take_lease_due()
            {
                continue;
            }
            slot.last_lease = Some(now);
            should_present = true;
        }
        if should_present
            && let Some(context) = &self.context
            && let Err(failure) = self.backend.presented(context)
            && link_lost(&failure)
        {
            self.fatal = Some(failure);
        }
    }

    pub(super) fn release_slot_control(&mut self, idx: usize) {
        self.invalidate_slot(idx);
        if let Some(slot) = &mut self.slots[idx] {
            slot.state.record.controlling = false;
            slot.legacy_seat = None;
        }
        self.sync_lease();
    }

    pub(super) fn release_all_control(&mut self) {
        self.invalidate_all();
        for slot in self.slots.iter_mut().flatten() {
            slot.state.record.controlling = false;
            slot.legacy_seat = None;
        }
        self.lease = None;
    }

    pub(super) fn clear_operator(&self, idx: usize) {
        if let Some(id) = self.slots[idx].as_ref().and_then(|slot| slot.participant()) {
            self.room.policy.operators.clear(
                Some(id),
                Some(pb_mapper_desktop_proto::activity::Source::Desktop),
            );
        }
    }

    /// Invalidate one viewer's generation without disturbing other viewers.
    pub(super) fn invalidate_slot(&mut self, idx: usize) {
        self.release_slot_inputs(idx);
        self.drop_slot_held(idx);
        if let Some(slot) = &self.slots[idx]
            && self
                .last_pointer_owner
                .is_some_and(|(owner, _, _)| owner == slot.slot)
        {
            self.last_pointer_owner = None;
        }
        self.hide_peer_cursor(idx);
        self.clear_operator(idx);
        let Some(slot) = &mut self.slots[idx] else {
            return;
        };
        if slot.shared.stills {
            self.room
                .policy
                .activity
                .clear_source(pb_mapper_desktop_proto::activity::Source::Desktop);
        }
        slot.still_focus = None;
        slot.pointer = None;
        slot.cursor.invalidate();
        slot.state.record.generation += 1;
        let generation = slot.state.record.generation;
        slot.shared.auth.lock().on_invalidate(generation);
        slot.state.dropped_frames += slot.shared.outgoing.retain_generation(generation) as u64;
        if !slot.shared.stills {
            slot.shared.idr.lock().force(IdrReason::Generation);
            self.keyframe = true;
        }
    }

    /// Desktop-wide new generation: nothing produced or presented before it
    /// admits input on any viewer, older units are dropped, and the next unit is an IDR.
    pub(super) fn invalidate_all(&mut self) {
        self.room.policy.activity.clear();
        self.room.policy.operators.clear(None, None);
        self.stills.cancel();
        self.backend.release();
        self.last_pointer_owner = None;
        self.last_scroll_slot = None;
        self.mover_moved_since_sample = false;
        self.last_left_press = None;
        self.hide_all_peer_cursors();
        for idx in 0..MAX_VIEWERS {
            self.drop_slot_held(idx);
            let Some(slot) = &mut self.slots[idx] else {
                continue;
            };
            slot.held.clear();
            slot.input_lease = None;
            slot.still_focus = None;
            slot.pointer = None;
            slot.cursor.invalidate();
            slot.state.record.generation += 1;
            let generation = slot.state.record.generation;
            slot.shared.auth.lock().on_invalidate(generation);
            slot.state.dropped_frames += slot.shared.outgoing.retain_generation(generation) as u64;
            slot.shared.idr.lock().force(IdrReason::Generation);
        }
        self.keyframe = true;
    }
}
