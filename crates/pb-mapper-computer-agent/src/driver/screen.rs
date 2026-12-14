//! A caller's captures and the transport that owns their coordinates.
use super::*;
use pb_mapper_computer_sessions::{PictureState, Source as PathSource};
use std::sync::atomic::AtomicUsize;

struct Observation {
    at: Instant,
    fresh: bool,
    full_display: Option<u32>,
}

struct Reading<'a>(&'a AtomicUsize);

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Driver {
    fn keep(
        &self,
        source: Source,
        meta: CaptureMeta,
        format: ImageFormat,
        bytes: Bytes,
        fallback: Option<String>,
        observation: Observation,
    ) -> Shot {
        let Observation {
            at: observed,
            fresh,
            full_display,
        } = observation;
        let tier = source.tier();
        let frame_age_ms = observed.elapsed().as_millis() as u64;
        let observed_at = pb_mapper_computer_sessions::unix_ms().saturating_sub(frame_age_ms);
        let (display_generation, access_revision) = match &source {
            Source::Native {
                target, generation, ..
            } => (*generation, target.and_then(|t| t.access_revision)),
            Source::Desktop { shown, .. } => (Some(shown.generation), shown.revision),
        };
        let capture = CAPTURE.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let mut state = self.state();
        let path = match tier {
            Tier::Native => PathSource::AgentNative,
            Tier::Desktop => PathSource::AgentDesktop,
        };
        state.last_picture = Some((path, observed, observed_at));
        state.picture_problem = None;
        state.captures.push_back((
            capture,
            Capture {
                caller: self.caller,
                observed,
                source,
                meta,
                bytes: bytes.clone(),
            },
        ));
        while state.captures.len() > CAPTURES {
            state.captures.pop_front();
        }
        Shot {
            capture,
            fresh,
            frame_age_ms,
            observed_at,
            full_display,
            display_generation,
            access_revision,
            tier,
            format,
            bytes,
            width: meta.width,
            height: meta.height,
            fallback,
        }
    }

    // Select just what the next operation needs before releasing the state
    // lock. Only OCR needs to retain a reference to the image bytes.
    pub(super) fn with_capture<T>(
        &self,
        id: Option<u32>,
        read: impl FnOnce(u32, &Capture) -> T,
    ) -> Result<T, Failure> {
        self.check_grant()?;
        let state = self.state();
        let own = state
            .captures
            .iter()
            .rev()
            .find(|(kept, shot)| shot.caller == self.caller && id.is_none_or(|id| *kept == id));
        match own {
            Some((_, shot)) if shot.observed.elapsed() >= CAPTURE_LIFETIME => Err(stale()),
            Some((id, shot)) => Ok(read(*id, shot)),
            None if id.is_some() || state.needs_picture => Err(stale()),
            None => Err(Failure::invalid(
                "take a screenshot first: x and y are pixels of a screenshot",
            )),
        }
    }

    /// Resolve only a live capture owned by this caller, without reusing
    /// its image bytes or creating a new target for a stale observation.
    pub fn capture_size(&self, id: u32) -> Result<(u32, u32), Failure> {
        self.with_capture(Some(id), |_, shot| (shot.meta.width, shot.meta.height))
    }

    /// Identify the platform on the same connection as a capture. An old
    /// desktop without an OS capability cannot receive platform shortcuts.
    pub async fn capture_os(&self, id: u32) -> Result<Option<String>, Failure> {
        match self.with_capture(Some(id), |_, shot| shot.source.clone())? {
            Source::Desktop { link, .. } => Ok(self
                .live_desktop(&link)?
                .viewer
                .input_state()
                .host_os
                .map(|os| os.capability().trim_start_matches("os_").to_owned())),
            Source::Native { session, .. } => {
                let (info, _, _) = self
                    .native_on::<pb_mapper_computer_proto::HostInfo>(
                        Request::Info,
                        &[],
                        GUI_WAIT,
                        Some(&session),
                    )
                    .await
                    .map_err(|e| self.failure(e))?;
                Ok(Some(info.os))
            }
        }
    }

    /// Keep keyboard input in a sequence on its own capture, even if the
    /// caller has another observation in flight. Never retry on a new link.
    pub async fn keyboard_at(&self, id: u32, action: Action) -> Result<ActionReport, Failure> {
        if !matches!(action, Action::Keys { .. } | Action::Type { .. }) {
            return Err(Failure::invalid("expected keyboard input"));
        }
        action.validate()?;
        match self.with_capture(Some(id), |_, shot| shot.source.clone())? {
            Source::Desktop { shown, link } => {
                let link = self.live_desktop(&link)?;
                match action {
                    Action::Keys { chord } => link.chord(Some(&shown), &chord).await?,
                    Action::Type { text } => link.text(Some(&shown), &text).await?,
                    _ => return Err(Failure::invalid("expected keyboard input")),
                }
                Ok(ActionReport::new(
                    Tier::Desktop,
                    "remote desktop keyboard",
                    None,
                ))
            }
            Source::Native {
                target, session, ..
            } => {
                self.native_on::<InputReply>(
                    input_for(action, target),
                    &[],
                    GUI_WAIT,
                    Some(&session),
                )
                .await
                .map_err(|e| self.failure(e))?;
                Ok(ActionReport::new(Tier::Native, "keyboard", None))
            }
        }
    }

    // ---- screen ----

    /// A new native host retains up to six targets for at most 30 s.
    /// Also refresh before typing if a click changed the foreground.
    pub async fn screenshot(&self, request: ScreenshotRequest, via: Via) -> Result<Shot, Failure> {
        self.take_picture(request, via, false).await
    }

    /// Require a new frame for a post-action observation. A cached
    /// picture of a static legacy stream cannot satisfy this request.
    pub async fn fresh_screenshot(
        &self,
        request: ScreenshotRequest,
        via: Via,
    ) -> Result<Shot, Failure> {
        self.take_picture(request, via, true).await
    }

    async fn take_picture(
        &self,
        request: ScreenshotRequest,
        via: Via,
        fresh: bool,
    ) -> Result<Shot, Failure> {
        self.inner.reading.fetch_add(1, Ordering::Relaxed);
        let _reading = Reading(&self.inner.reading);
        self.read_picture(request, via, fresh)
            .await
            .inspect_err(|failure| {
                let mut state = self.state();
                state.picture_problem = Some(match failure.kind {
                    FailureKind::SecureDesktop => PictureState::SecureDesktop,
                    FailureKind::Revoked => PictureState::Revoked,
                    _ => PictureState::Unavailable,
                });
            })
    }

    async fn read_picture(
        &self,
        request: ScreenshotRequest,
        via: Via,
        fresh: bool,
    ) -> Result<Shot, Failure> {
        let asked = Instant::now();
        let whole = request.window.is_none() && request.region.is_none();
        let reason = match self
            .try_native::<Captured>(via, Request::Screenshot(request), true, GUI_WAIT, None)
            .await?
        {
            Ok((reply, bytes, session)) => {
                self.check_grant()?;
                if self.closed() {
                    return Err(let_go());
                }
                self.inner.sessions.native_control(reply.access);
                return Ok(self.keep(
                    Source::Native {
                        target: reply.target,
                        session,
                        generation: reply.display_generation,
                    },
                    reply.screenshot.meta,
                    reply.screenshot.format,
                    bytes,
                    None,
                    Observation {
                        at: Instant::now(),
                        fresh: true,
                        full_display: reply.screenshot.meta.display.filter(|_| whole),
                    },
                ));
            }
            Err(reason) => reason,
        };
        // Asked for by name, the desktop is no fallback.
        let fallback = (via != Via::Desktop).then(|| reason.clone());
        let link = self
            .desktop()
            .await
            .map_err(|failure| joined(&reason, failure))?;
        let (frame, shown) = link
            .picture(fresh)
            .await
            .map_err(|failure| joined(&reason, failure))?;
        let full_display = shown.display.as_ref().map(|d| d.id);
        let meta = CaptureMeta {
            width: frame.width,
            height: frame.height,
            origin: Point::new(0.0, 0.0),
            scale: 1.0,
            display: None,
        };
        Ok(self.keep(
            Source::Desktop {
                shown,
                link: Arc::downgrade(&link),
            },
            meta,
            ImageFormat::Jpeg,
            frame.bytes,
            fallback,
            Observation {
                at: frame.at,
                fresh: frame.at >= asked,
                full_display,
            },
        ))
    }

    /// A gesture in the pixels of capture `capture`, the latest when unset,
    /// on the path that took it.
    pub async fn gesture(
        &self,
        gesture: Gesture,
        capture: Option<u32>,
    ) -> Result<ActionReport, Failure> {
        // A scroll at the pointer still belongs to an explicit capture.
        // Only a standalone scroll without a capture may use the latest path.
        if capture.is_none()
            && let Gesture::Scroll { at: None, dx, dy } = gesture
        {
            return self
                .unanchored(
                    Action::Scroll { at: None, dx, dy },
                    |link, shown| async move { link.scroll(shown.as_ref(), None, dx, dy).await },
                )
                .await;
        }
        let (id, meta, source) =
            self.with_capture(capture, |id, shot| (id, shot.meta, shot.source.clone()))?;
        let inside = |(x, y): (f64, f64)| {
            if meta.holds(x, y) {
                Ok(())
            } else {
                Err(Failure::invalid(format!(
                    "({x}, {y}) is outside capture {id}, which is {}x{} pixels",
                    meta.width, meta.height
                )))
            }
        };
        match gesture {
            Gesture::Click { x, y, .. } | Gesture::Move { x, y } => inside((x, y))?,
            Gesture::Drag { from, to, .. } => {
                inside(from)?;
                inside(to)?;
            }
            Gesture::Scroll { at, .. } => {
                if let Some(at) = at {
                    inside(at)?;
                }
            }
        }
        match source {
            Source::Native {
                target, session, ..
            } => {
                let screen = |(x, y): (f64, f64)| meta.to_screen(x, y);
                let action = match gesture {
                    Gesture::Click {
                        x,
                        y,
                        button,
                        count,
                    } => Action::Click {
                        at: Some(screen((x, y))),
                        button,
                        count,
                    },
                    Gesture::Move { x, y } => Action::Move { at: screen((x, y)) },
                    Gesture::Drag { from, to, button } => Action::Drag {
                        from: screen(from),
                        to: screen(to),
                        button,
                    },
                    Gesture::Scroll { at, dx, dy } => Action::Scroll {
                        at: at.map(screen),
                        dx,
                        dy,
                    },
                };
                let request = input_for(action, target);
                match self
                    .native_on::<InputReply>(request, &[], GUI_WAIT, Some(&session))
                    .await
                {
                    Ok(_) => Ok(ActionReport::new(Tier::Native, "input", None)),
                    Err(error)
                        if self.has_desktop() && Self::falls_back(&error, false, self.implied) =>
                    {
                        let failure = self.failure(error);
                        Err(Failure::new(
                            failure.kind,
                            format!(
                                "{}; capture {id} came from the computer service, so take a new screenshot: it will come through the remote desktop",
                                failure.message
                            ),
                        ))
                    }
                    Err(error) => Err(self.failure(error)),
                }
            }
            Source::Desktop { shown, link } => {
                let link = self.live_desktop(&link)?;
                match gesture {
                    Gesture::Click {
                        x,
                        y,
                        button,
                        count,
                    } => link.click(&shown, x, y, button, count).await?,
                    Gesture::Move { x, y } => link.moved(&shown, x, y).await?,
                    Gesture::Drag { from, to, button } => {
                        link.drag(&shown, from, to, button).await?
                    }
                    Gesture::Scroll { at, dx, dy } => link.scroll(Some(&shown), at, dx, dy).await?,
                }
                Ok(ActionReport::new(
                    Tier::Desktop,
                    "remote desktop input",
                    None,
                ))
            }
        }
    }

    /// Resolve a frame without opening or switching sessions.
    fn live_desktop(&self, expected: &Weak<DesktopLink>) -> Result<Arc<DesktopLink>, Failure> {
        let mut state = self.state();
        let link = state
            .link
            .as_ref()
            .filter(|link| Weak::ptr_eq(expected, &Arc::downgrade(link)) && link.alive())
            .cloned()
            .ok_or_else(stale)?;
        state.link_used = Some(Instant::now());
        Ok(link)
    }

    /// An action without coordinates: native, else the remote desktop.
    pub(super) async fn unanchored<F, Fut>(
        &self,
        action: Action,
        desktop: F,
    ) -> Result<ActionReport, Failure>
    where
        F: FnOnce(Arc<DesktopLink>, Option<Shown>) -> Fut,
        Fut: Future<Output = Result<(), Failure>>,
    {
        self.check_grant()?;
        let previous = {
            let state = self.state();
            let recent = state
                .captures
                .iter()
                .rev()
                .find(|(_, c)| c.caller == self.caller);
            if (state.needs_picture || !state.captures.is_empty()) && recent.is_none()
                || recent.is_some_and(|(_, c)| c.observed.elapsed() >= CAPTURE_LIFETIME)
            {
                return Err(stale());
            }
            recent.map(|(_, c)| c.source.clone())
        };
        if let Some(Source::Desktop { shown, link }) = previous {
            desktop(self.live_desktop(&link)?, Some(shown)).await?;
            return Ok(ActionReport::new(
                Tier::Desktop,
                "remote desktop input",
                Some("using the desktop shown by the last capture".into()),
            ));
        }
        let (target, session) = match &previous {
            Some(Source::Native {
                target, session, ..
            }) => (*target, Some(session)),
            _ => (None, None),
        };
        let request = input_for(action, target);
        match self
            .try_native::<InputReply>(Via::Auto, request, false, GUI_WAIT, session)
            .await?
        {
            Ok(_) => Ok(ActionReport::new(Tier::Native, "input", None)),
            Err(reason) => {
                if session.is_some() {
                    return Err(stale());
                }
                let link = self
                    .desktop()
                    .await
                    .map_err(|failure| joined(&reason, failure))?;
                desktop(link, None)
                    .await
                    .map_err(|failure| joined(&reason, failure))?;
                Ok(ActionReport::new(
                    Tier::Desktop,
                    "remote desktop input",
                    Some(reason),
                ))
            }
        }
    }
}
