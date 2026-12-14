//! What an app asks of a running viewer: the per-vsync view and the cursor
//! shapes, control and input, quality and display changes, unlock, pause and
//! resume, keyframes and stop.
use super::*;

impl Viewer {
    /// Read the same control and presentation state as [`Self::status`]
    /// without polling the metrics or allocating.
    pub fn input_state(&self) -> ViewerInputState {
        let now = Instant::now();
        let presented = self.sink.presented();
        self.shared.state.lock().input_state(presented, now)
    }

    /// Compare all parts of an observed input target under one lock.
    /// Callers must check the frame generation separately.
    pub fn matches_target(
        &self,
        display: Option<&Display>,
        desktop: DesktopKind,
        revision: Option<u64>,
    ) -> bool {
        let state = self.shared.state.lock();
        let host = state.host.as_ref();
        host.and_then(|h| h.display.as_ref()) == display
            && host.map_or(DesktopKind::Ordinary, |h| h.desktop) == desktop
            && host.and_then(|h| h.access).map(|a| a.revision) == revision
    }

    /// Most recent host control state, with the local time it arrived.
    /// Reading this opens no session and sends no probe.
    pub fn access_snapshot(&self) -> Option<(pb_mapper_desktop_proto::access::Access, Instant)> {
        let state = self.shared.state.lock();
        if state.stopped.is_some() {
            return None;
        }
        Some((state.host.as_ref()?.access?, state.host_at?))
    }

    /// All participant numbers and their last accepted cursor positions.
    /// Passive and local. None for older hosts and paused views.
    pub fn operators(&self) -> Option<pb_mapper_desktop_proto::access::OperatorView> {
        self.shared.state.lock().operators(Instant::now())
    }

    /// Resolve an exact per-frame view. A newer delivery or another
    /// display generation leaves the caller to read the next view.
    pub fn operators_at(
        &self,
        generation: u64,
        seq: u64,
    ) -> Option<pb_mapper_desktop_proto::access::OperatorView> {
        let state = self.shared.state.lock();
        if generation != state.generation() || seq != state.operator_seq {
            return None;
        }
        state.operators(Instant::now())
    }

    /// Roster and local delivery time. Does not extend a session.
    pub fn operator_snapshot(
        &self,
    ) -> Option<(pb_mapper_desktop_proto::access::OperatorView, Instant)> {
        let state = self.shared.state.lock();
        let at = state.operator_snapshot()?.0;
        Some((state.operators(Instant::now())?, at))
    }

    /// The per-vsync view: no allocation, no waiting.
    pub fn view(&self) -> DesktopView {
        let now = Instant::now();
        let presented = self.sink.presented();
        let cursor = *self.shared.cursor.lock();
        let peer_cursors = *self.shared.peer_cursors.lock();
        let state = self.shared.state.lock();
        let generation = state.generation();
        let host = state.host.as_ref();
        let display = host.and_then(|host| host.display.as_ref());
        let video = state.video_size();
        let fresh =
            presented.is_some_and(|presented| presented.fresh(state.streaming(), generation, now));
        let cursor_visible = cursor.visible && cursor.generation == generation;
        let flag = |set: bool, bit: u8| if set { bit } else { 0 };
        let current = presented.filter(|presented| presented.generation == generation);
        let mut peer_x = [0i32; MAX_PEER_CURSORS];
        let mut peer_y = [0i32; MAX_PEER_CURSORS];
        let mut peer_color = [0u8; MAX_PEER_CURSORS];
        let mut peer_count = 0usize;
        if !state.paused {
            for entry in peer_cursors.peers {
                if entry.visible && entry.generation == generation && peer_count < MAX_PEER_CURSORS
                {
                    peer_x[peer_count] = entry.x;
                    peer_y[peer_count] = entry.y;
                    peer_color[peer_count] = entry.color;
                    peer_count += 1;
                }
            }
        }
        DesktopView {
            operator_seq: state.operator_snapshot().map(|_| state.operator_seq),
            agent_activity: state.activity(now),
            generation,
            presented_frame_id: current.map_or(0, |presented| presented.frame_id),
            cursor_seq: cursor.seq,
            presented_age_ms: current.map_or(u32::MAX, |presented| {
                u32::try_from(saturating_millis(
                    now.saturating_duration_since(presented.presented_at),
                ))
                .unwrap_or(u32::MAX - 1)
            }),
            display_width: display.map_or(0, |display| display.width),
            display_height: display.map_or(0, |display| display.height),
            video_width: video.map_or(0, |video| video.width),
            video_height: video.map_or(0, |video| video.height),
            cursor_x: if cursor_visible { cursor.x } else { 0 },
            cursor_y: if cursor_visible { cursor.y } else { 0 },
            cursor_shape: cursor.shape,
            state: DesktopView::state_code(state.viewer_state()),
            flags: flag(cursor_visible, DesktopView::FLAG_CURSOR_VISIBLE)
                | flag(state.controlling(), DesktopView::FLAG_CONTROLLING)
                | flag(state.control_allowed(), DesktopView::FLAG_CONTROL_ALLOWED)
                | flag(
                    host.is_some_and(|host| {
                        host.desktop == DesktopKind::Secure
                            || host.reason == Some(crate::StateReason::SecureDesktop)
                    }),
                    DesktopView::FLAG_SECURE_DESKTOP,
                )
                | flag(fresh, DesktopView::FLAG_FRESH)
                | flag(state.paused, DesktopView::FLAG_PAUSED),
            peer_cursor_seq: peer_cursors.seq,
            peer_x,
            peer_y,
            peer_count: peer_count as u8,
            peer_color,
        }
    }

    /// The pointer shape `DesktopView::cursor_shape` names, while this
    /// viewer holds that definition: fetch it when the number changes. Until
    /// the next call, no new definition takes the number asked for, so a
    /// view naming it names that definition still. A number can name another
    /// definition once the counter has gone round, so keep anything else by
    /// content. `None` for 0, and for a definition the host has since
    /// replaced, whose successor a later view names.
    pub fn cursor_shape(&self, shape: u16) -> Option<CursorShape> {
        if shape == 0 {
            return None;
        }
        self.shared.shapes.lock().shape(shape)
    }

    /// The session's single video sink, for its one native consumer.
    pub fn video_sink(&self) -> Arc<VideoSink> {
        self.sink.clone()
    }

    /// Ask for control, or give it up. A revoke always reaches the host
    /// before a later grant, and either discards queued input.
    pub fn request_control(&self, enabled: bool) -> Result<()> {
        let mut state = self.shared.state.lock();
        if self.cancel.is_cancelled() || state.stopped.is_some() {
            // Teardown already ends control; an idempotent revoke must not
            // replace the original failure.
            return if enabled {
                Err(error("desktop session is disconnected"))
            } else {
                Ok(())
            };
        }
        self.set_control(&mut state, enabled);
        Ok(())
    }

    /// The supervisor's request for control, decided under the state lock:
    /// made only while the app's choice is still `seen`, the one the
    /// supervisor read, and control is not held, so that whatever the app
    /// asked since stands. Fails once the session stopped.
    pub(crate) fn ask_control(&self, seen: Option<bool>) -> Result<()> {
        let mut state = self.shared.state.lock();
        if self.cancel.is_cancelled() || state.stopped.is_some() {
            return Err(error("desktop session is disconnected"));
        }
        if state.control_wanted == seen && !state.controlling() {
            self.set_control(&mut state, true);
        }
        Ok(())
    }

    /// Take `enabled` as the app's choice and push its barrier.
    pub(super) fn set_control(&self, state: &mut ViewerStateSlot, enabled: bool) {
        state.control_requested = enabled;
        state.control_wanted = Some(enabled);
        if enabled {
            state.local_reason = None;
        }
        // Under the state lock, as everything that ends control pushes its
        // revoke: of two racing changes, the one whose state stays is the
        // one whose barrier the host hears last.
        self.shared.outbound.barrier(if enabled {
            Barrier::Grant
        } else {
            Barrier::Revoke
        });
    }

    /// Release every held key and button on the host. Repeated releases
    /// coalesce; queued input is discarded.
    pub fn release_input(&self) -> Result<()> {
        if !self.cancel.is_cancelled() {
            self.shared.outbound.barrier(Barrier::Release);
        }
        Ok(())
    }

    /// Queue one atomic batch of 1..=16 inputs. It needs a fresh presented
    /// frame of `generation` and control; Rust stamps the presented frame and
    /// consecutive sequences. A single move replaces a queued move; a full
    /// queue revokes control and fails with `Congestion`. A single scroll
    /// adds itself to a queued scroll of the same continuity. A physical key
    /// goes only to a host that listed `physical_keys`, and a scroll
    /// (`Input::Scroll`) only to one that listed `wheel_hires`: else the
    /// batch fails with `NotOffered` and nothing is sent.
    pub fn input(&self, generation: u64, inputs: &[Input]) -> std::result::Result<(), InputError> {
        {
            let state = self.shared.state.lock();
            if self.cancel.is_cancelled() || state.stopped.is_some() {
                return Err(InputError::Closed);
            }
            use crate::input::ExhaustiveInput;
            let offered = |input: &Input| match input.exhaustive() {
                ExhaustiveInput::PhysicalKey { .. } => state.listed(CAPABILITY_PHYSICAL_KEYS),
                ExhaustiveInput::Scroll { .. } => state.listed(CAPABILITY_WHEEL_HIRES),
                ExhaustiveInput::Move { .. }
                | ExhaustiveInput::Button { .. }
                | ExhaustiveInput::Wheel { .. }
                | ExhaustiveInput::Key { .. }
                | ExhaustiveInput::Text { .. }
                | ExhaustiveInput::Lock {} => true,
            };
            if !inputs.iter().all(offered) {
                return Err(InputError::NotOffered);
            }
            if let Some(display) = state.host.as_ref().and_then(|host| host.display.as_ref()) {
                for input in inputs {
                    input
                        .validate(display)
                        .map_err(|failure| InputError::Invalid(failure.to_string()))?;
                }
            }
        }
        self.shared.outbound.submit(
            inputs,
            || {
                let presented = self.sink.presented_for_input()?;
                if !self.shared.state.lock().controlling() {
                    return Err(InputError::NotControlling);
                }
                if presented.0 != generation {
                    return Err(InputError::NotFresh);
                }
                Ok(presented)
            },
            || {
                let mut state = self.shared.state.lock();
                state.control_requested = false;
                state.local_reason = Some(ViewerReason::InputCongestion);
                // Again under the state lock, so that a racing request lands
                // wholly before or after this end of control.
                self.shared.outbound.barrier(Barrier::Revoke);
            },
        )
    }

    /// Change the preset live: never a reconnect, never an encoder rebuild.
    pub fn set_quality(&self, preset: QualityPreset) {
        self.shared.state.lock().quality = preset;
        self.shared.outbound.quality(preset);
    }

    /// The refresh rate of the display the viewer's window is on, whenever
    /// it changes: the window moved to another display, or the display's
    /// mode changed. From the next viewer tick the host is asked for no more
    /// frames a second than that display shows, within `limits.max_fps`,
    /// with the existing `FpsCap`; a frame rate the user chose
    /// (`fps_override`) ignores it. Rounded and clamped as
    /// [`VideoLimits::choose`](crate::VideoLimits::choose) takes the rate at
    /// connect, so 59.94 Hz asks 60; a rate that is not finite and positive
    /// is ignored, and so is every rate on Android, where `choose` asks 60
    /// whatever the display reports.
    pub fn set_display_refresh(&self, hz: f64) {
        if cfg!(target_os = "android") {
            return;
        }
        if let Some(fps) = crate::video::refresh_fps(hz) {
            self.sink.set_display_fps(fps);
        }
    }

    /// Change the host display's real mode, live: never a reconnect. The
    /// picture comes back at the new size in a new generation, from an IDR.
    /// `FitLocal` takes the mode that best fits this viewer's display
    /// (`ModeList::fit_local`); `Original` puts back the mode the host found.
    /// Needs a host that offers modes and control of it. The request is
    /// queued like `set_quality`, the newest replacing one not yet sent, and
    /// never awaits: the host answers with the new `State`, or a
    /// `DisplayModeFailed` notice when it refuses. Returns the mode asked
    /// for; nothing is sent when the display already shows it.
    pub fn set_display_mode(
        &self,
        target: ModeTarget,
    ) -> std::result::Result<Mode, DisplayModeError> {
        let (mode, request) = {
            let state = self.shared.state.lock();
            if self.cancel.is_cancelled() || state.stopped.is_some() {
                return Err(DisplayModeError::Closed);
            }
            let modes = state.modes().ok_or(DisplayModeError::NotOffered)?;
            if !state.controlling() {
                return Err(DisplayModeError::NotControlling);
            }
            let mode = match target {
                ModeTarget::Original => modes.original,
                ModeTarget::FitLocal(local) => {
                    modes.fit_local(local).ok_or(DisplayModeError::NoFit)?
                }
                ModeTarget::Size(mode) if modes.supported.contains(&mode) => mode,
                ModeTarget::Size(_) => return Err(DisplayModeError::NotListed),
            };
            let request = (mode != modes.current).then_some(if target == ModeTarget::Original {
                ModeRequest::Restore
            } else {
                ModeRequest::Set(mode)
            });
            (mode, request)
        };
        if let Some(request) = request {
            self.shared.outbound.display_mode(request);
        }
        Ok(mode)
    }

    /// Share another of the host's displays, live: never a reconnect. `id`
    /// names one of `ViewerStatus::displays`; the picture comes back from
    /// it in a new generation, from an IDR, for every viewer of the host,
    /// and a resolution changed on the display shared now goes back first.
    /// Needs a host that lists its displays, and control of it. The request
    /// is queued like `set_display_mode`, the newest replacing one not yet
    /// sent, and never awaits: the host answers with the new `State`, or a
    /// `DisplaySwitchFailed` notice when it refuses. The display shared now
    /// is asked for too, which the host takes as nothing to do: so the
    /// newest choice wins over a switch still queued or already on its way.
    pub fn select_display(&self, id: u32) -> std::result::Result<(), DisplaySwitchError> {
        {
            let state = self.shared.state.lock();
            if self.cancel.is_cancelled() || state.stopped.is_some() {
                return Err(DisplaySwitchError::Closed);
            }
            let displays = state.displays().ok_or(DisplaySwitchError::NotOffered)?;
            if !state.controlling() {
                return Err(DisplaySwitchError::NotControlling);
            }
            if displays.get(id).is_none() {
                return Err(DisplaySwitchError::NotListed);
            }
        }
        self.shared.outbound.select_display(id);
        Ok(())
    }

    /// Wake a locked host display and submit its login password without
    /// requiring a fresh video frame (macOS hides the lock screen from
    /// ScreenCaptureKit). Needs a host that listed `unlock` and allows
    /// remote control; the host answers with the unlocked `State`, or a
    /// `NoticeCode::UnlockFailed` notice when it refuses or stays locked.
    pub fn unlock(&self, password: String) -> std::result::Result<(), UnlockError> {
        let secret = UnlockSecret::new(password).map_err(UnlockError::Invalid)?;
        {
            let state = self.shared.state.lock();
            if self.cancel.is_cancelled() || state.stopped.is_some() {
                return Err(UnlockError::Closed);
            }
            if !state.listed(CAPABILITY_UNLOCK) {
                return Err(UnlockError::NotOffered);
            }
            if !state.control_allowed() {
                return Err(UnlockError::ControlNotAllowed);
            }
        }
        self.shared.outbound.unlock(secret);
        Ok(())
    }

    /// The viewer is hidden: control ends, the host stops capturing, and the
    /// sink drops what it holds. Probes and pings continue.
    pub fn pause(&self) {
        {
            let mut state = self.shared.state.lock();
            if state.paused || state.stopped.is_some() {
                return;
            }
            state.paused = true;
            state.activity = None;
            state.operators = None;
            state.control_requested = false;
            self.shared.outbound.barrier(Barrier::Revoke);
        }
        self.shared.outbound.lifecycle(Lifecycle::Pause);
        self.sink.pause();
    }

    /// The host resumes with an IDR.
    pub fn resume(&self) {
        {
            let mut state = self.shared.state.lock();
            if !state.paused || state.stopped.is_some() {
                return;
            }
            state.update(Instant::now(), |slot| slot.paused = false);
        }
        self.shared.outbound.lifecycle(Lifecycle::Resume);
        self.sink.resume();
    }

    /// Queue one on-demand JPEG, returning the frame id to wait for.
    /// Multiple unsent requests share the newest answer. A video session
    /// (including a JPEG stream on an older host) returns `None`.
    pub fn request_still(&self) -> Option<u64> {
        let state = self.shared.state.lock();
        (state.listed(crate::protocol::CAPABILITY_STILLS)
            && state.stopped.is_none()
            && !state.paused)
            .then(|| self.shared.outbound.still())
    }

    /// Ask for an IDR through the sink's limiter; false means it was held back.
    pub fn request_keyframe(&self, reason: KeyframeReason) -> bool {
        self.sink.request_keyframe(reason)
    }

    /// End the session and its tunnel. Safe to call more than once.
    pub async fn stop(&self) -> Result<()> {
        self.cancel.cancel();
        if let Some(peer) = self.exchange.get() {
            peer.close();
        }
        let mut join = self.join.lock().await;
        if let Some(task) = join.as_mut() {
            let _ = task.await;
        }
        join.take();
        match self.tunnel() {
            Some(connection) => connection.stop().await.map_err(io::Error::other),
            None => Ok(()),
        }
    }
}
