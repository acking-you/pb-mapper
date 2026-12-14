//! A short, non-recursive sequence of inputs on one observed display.
//! Decision points belong between sequences. No step runs a shell, changes
//! grants or can switch the connection behind a previous observation.
use pb_mapper_computer_agent::actions::StepProgress;
use pb_mapper_computer_agent::{ActionReport, Driver, Gesture, Via};
use pb_mapper_computer_proto::{
    Action, Chord, Failure, FailureKind, ImageFormat, MAX_TEXT, MouseButton, ScreenshotRequest,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const MAX_STEPS: usize = 32;
pub const MAX_WAIT_MS: u32 = 10_000;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Navigation {
    Back,
    Home,
    Recents,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shortcut {
    Copy,
    Cut,
    Paste,
    SelectAll,
    Undo,
    Redo,
    Find,
    Save,
    SwitchWindow,
    NewTab,
    CloseTab,
}

impl Shortcut {
    fn chord(self, mac: bool) -> &'static str {
        match self {
            Self::Copy => "primary+c",
            Self::Cut => "primary+x",
            Self::Paste => "primary+v",
            Self::SelectAll => "primary+a",
            Self::Undo => "primary+z",
            Self::Redo if mac => "primary+shift+z",
            Self::Redo => "ctrl+y",
            Self::Find => "primary+f",
            Self::Save => "primary+s",
            Self::SwitchWindow if mac => "cmd+tab",
            Self::SwitchWindow => "alt+tab",
            Self::NewTab => "primary+t",
            Self::CloseTab => "primary+w",
        }
    }
}

fn one() -> u8 {
    1
}

/// Coordinates and distances are fractions of the observed width and height.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Tap {
        x: f64,
        y: f64,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u8,
    },
    Move {
        x: f64,
        y: f64,
    },
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        #[serde(default)]
        button: MouseButton,
    },
    Swipe {
        direction: Direction,
        x: Option<f64>,
        y: Option<f64>,
        distance: Option<f64>,
    },
    Scroll {
        x: Option<f64>,
        y: Option<f64>,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    Nav {
        key: Navigation,
    },
    Shortcut {
        key: Shortcut,
    },
    Keys {
        chord: String,
    },
    Type {
        text: String,
    },
    Wait {
        ms: u32,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Script {
    pub steps: Vec<Step>,
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub completed: usize,
    #[serde(flatten)]
    pub last: ActionReport,
}

enum Input {
    Pointer(Gesture),
    Keyboard(Action),
    Wait(Duration),
}

fn position((x, y): (f64, f64)) -> Result<(f64, f64), Failure> {
    if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
        Ok((x, y))
    } else {
        Err(Failure::invalid(
            "use positions within the screen, from 0 to 1",
        ))
    }
}

fn swipe(
    direction: Direction,
    x: Option<f64>,
    y: Option<f64>,
    distance: Option<f64>,
) -> Result<Gesture, Failure> {
    let (dx, dy) = match direction {
        Direction::Up => (0., -1.),
        Direction::Down => (0., 1.),
        Direction::Left => (-1., 0.),
        Direction::Right => (1., 0.),
    };
    let d = distance.unwrap_or(0.5);
    if !(0.0 < d && d <= 1.) {
        return Err(Failure::invalid(
            "swipe distance must be positive and at most 1",
        ));
    }
    let (x, y) = position((
        x.unwrap_or(0.5 - dx * d / 2.),
        y.unwrap_or(0.5 - dy * d / 2.),
    ))?;
    // Starting near an edge is useful, for example inside a narrow list.
    let to = ((x + dx * d).clamp(0., 1.), (y + dy * d).clamp(0., 1.));
    if (x, y) == to {
        return Err(Failure::invalid("swipe starts at the outward edge"));
    }
    Ok(Gesture::Drag {
        from: (x, y),
        to,
        button: MouseButton::Left,
    })
}

impl Step {
    fn prepare(self, os: Option<&str>) -> Result<Input, Failure> {
        let keyboard = |chord: &str| {
            Input::Keyboard(Action::Keys {
                chord: chord.into(),
            })
        };
        let mac = os == Some("macos");
        Ok(match self {
            Self::Tap {
                x,
                y,
                count,
                button,
            } => {
                position((x, y))?;
                if !(1..=3).contains(&count) {
                    return Err(Failure::invalid("tap count must be 1 to 3"));
                }
                Input::Pointer(Gesture::Click {
                    x,
                    y,
                    button,
                    count,
                })
            }
            Self::Move { x, y } => {
                position((x, y))?;
                Input::Pointer(Gesture::Move { x, y })
            }
            Self::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
            } => Input::Pointer(Gesture::Drag {
                from: position((from_x, from_y))?,
                to: position((to_x, to_y))?,
                button,
            }),
            Self::Swipe {
                direction,
                x,
                y,
                distance,
            } => Input::Pointer(swipe(direction, x, y, distance)?),
            Self::Scroll { x, y, dx, dy } => {
                let at = match (x, y) {
                    (Some(x), Some(y)) => Some(position((x, y))?),
                    (None, None) => None,
                    _ => return Err(Failure::invalid("scroll takes both x and y or neither")),
                };
                if (dx, dy) == (0, 0) {
                    return Err(Failure::invalid("scroll needs dx or dy"));
                }
                Action::Scroll { at: None, dx, dy }.validate()?;
                Input::Pointer(Gesture::Scroll { at, dx, dy })
            }
            Self::Nav { key } => {
                if os != Some("android") {
                    return Err(Failure::unsupported("nav requires an Android host"));
                }
                keyboard(match key {
                    Navigation::Back => "back",
                    Navigation::Home => "home",
                    Navigation::Recents => "recents",
                })
            }
            Self::Shortcut { key } => {
                if !matches!(os, Some("macos" | "windows" | "linux")) {
                    return Err(Failure::unsupported("shortcut requires a desktop host"));
                }
                keyboard(key.chord(mac))
            }
            Self::Keys { chord } => {
                Chord::parse(&chord, mac).map_err(|e| Failure::invalid(e.to_string()))?;
                keyboard(&chord)
            }
            Self::Type { text } => {
                let action = Action::Type { text };
                action.validate()?;
                Input::Keyboard(action)
            }
            Self::Wait { ms } => Input::Wait(Duration::from_millis(ms.into())),
        })
    }
}

fn pixel(value: f64, size: u32) -> f64 {
    (value * f64::from(size))
        .floor()
        .min(f64::from(size.saturating_sub(1)))
}

fn pixels(gesture: Gesture, (width, height): (u32, u32)) -> Gesture {
    let point = |(x, y)| (pixel(x, width), pixel(y, height));
    match gesture {
        Gesture::Click {
            x,
            y,
            button,
            count,
        } => {
            let (x, y) = point((x, y));
            Gesture::Click {
                x,
                y,
                button,
                count,
            }
        }
        Gesture::Move { x, y } => {
            let (x, y) = point((x, y));
            Gesture::Move { x, y }
        }
        Gesture::Drag { from, to, button } => Gesture::Drag {
            from: point(from),
            to: point(to),
            button,
        },
        Gesture::Scroll { at, dx, dy } => Gesture::Scroll {
            at: at.map(point),
            dx,
            dy,
        },
    }
}

impl Script {
    /// Validate the complete sequence before any write. A failure never
    /// triggers a second attempt, even if another route is available.
    pub async fn run(self, driver: &Driver) -> Result<Outcome, Failure> {
        self.run_on(driver, None).await
    }

    /// A user composing steps on a screenshot may require that exact
    /// observation. Otherwise take a new one inside the call.
    pub async fn run_on(self, driver: &Driver, capture: Option<u32>) -> Result<Outcome, Failure> {
        self.run_reporting(driver, capture, |_| {}).await
    }

    pub async fn run_reporting(
        self,
        driver: &Driver,
        capture: Option<u32>,
        mut report: impl FnMut(StepProgress),
    ) -> Result<Outcome, Failure> {
        if self.steps.is_empty() || self.steps.len() > MAX_STEPS {
            return Err(Failure::invalid("give 1 to 32 steps"));
        }
        let mut progress = StepProgress {
            total: self.steps.len() as u8,
            completed: 0,
            failed_step: None,
            cause: None,
        };
        report(progress);
        let mut waits = 0u32;
        let mut typed = 0usize;
        let mut platform = false;
        let mut acts = false;
        for step in &self.steps {
            match step {
                Step::Wait { ms } => waits = waits.saturating_add(*ms),
                Step::Type { text } => typed = typed.saturating_add(text.len()),
                Step::Nav { .. } | Step::Shortcut { .. } => platform = true,
                _ => {}
            }
            acts |= !matches!(step, Step::Wait { .. });
        }
        if !acts || waits > MAX_WAIT_MS || typed > MAX_TEXT {
            return Err(Failure::invalid(
                "include input, wait at most 10 s and type at most 8 KiB per sequence",
            ));
        }
        let (_sequence, mut stop) = driver.sequence()?;
        let (capture, size, fallback) = if let Some(id) = capture {
            (id, driver.capture_size(id)?, None)
        } else {
            // Navigation only makes sense on Android. Its screen
            // invitation cannot open the native host, so do not spend a
            // connection timeout looking for one. Verify the OS from the
            // resulting capture before dispatching *any* step.
            let via = if driver.screen_invitation_only()
                && self.steps.iter().any(|s| matches!(s, Step::Nav { .. }))
            {
                Via::Desktop
            } else {
                Via::Auto
            };
            let shot = driver
                .screenshot(
                    ScreenshotRequest {
                        max_size: Some(1568),
                        format: ImageFormat::Jpeg,
                        ..Default::default()
                    },
                    via,
                )
                .await?;
            (shot.capture, (shot.width, shot.height), shot.fallback)
        };
        let os = if platform {
            driver.capture_os(capture).await?
        } else {
            None
        };
        let inputs = self
            .steps
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                s.prepare(os.as_deref()).map_err(|e| {
                    report(StepProgress {
                        failed_step: Some((i + 1) as u8),
                        cause: Some(e.kind),
                        ..progress
                    });
                    Failure::new(
                        e.kind,
                        format!(
                            "step {} rejected before execution (0 completed): {}",
                            i + 1,
                            e.message
                        ),
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let completed = inputs.len();
        let mut last = None;
        for (i, input) in inputs.into_iter().enumerate() {
            let stopped =
                || Failure::new(FailureKind::ControlDenied, "stopped by the local operator");
            let result = if stop.has_changed().unwrap_or(true) {
                Err(stopped())
            } else {
                match input {
                    Input::Wait(duration) => {
                        tokio::select! {
                            biased;
                            _ = stop.changed() => Err(stopped()),
                            () = tokio::time::sleep(duration) => {
                                progress.completed = (i + 1) as u8;
                                report(progress);
                                continue;
                            },
                        }
                    }
                    Input::Pointer(gesture) => {
                        driver.gesture(pixels(gesture, size), Some(capture)).await
                    }
                    Input::Keyboard(action) => driver.keyboard_at(capture, action).await,
                }
            };
            match result {
                Ok(result) => {
                    last = Some(result);
                    progress.completed = (i + 1) as u8;
                    report(progress);
                }
                Err(e) => {
                    report(StepProgress {
                        failed_step: Some((i + 1) as u8),
                        cause: Some(e.kind),
                        ..progress
                    });
                    let kind = if last.is_some() && e.kind != FailureKind::OutcomeUnknown {
                        FailureKind::Partial
                    } else {
                        e.kind
                    };
                    return Err(Failure::new(
                        kind,
                        format!(
                            "stopped at step {} ({i} completed, {}): {}. Observe before continuing. Do not replay.",
                            i + 1,
                            e.kind.as_str(),
                            e.message
                        ),
                    ));
                }
            }
        }
        let mut last = last.ok_or_else(|| Failure::invalid("include at least one input"))?;
        last.fallback = fallback.or(last.fallback);
        Ok(Outcome { completed, last })
    }
}
