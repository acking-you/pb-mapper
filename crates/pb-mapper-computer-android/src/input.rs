//! Mouse and keyboard actions planned as touches, global actions, text and
//! key events. Every action is planned before any is performed, so one the
//! phone cannot do fails the request before it changes anything.
//!
//! - A click is a 50 ms tap; two or three are taps 100 ms apart in one
//!   gesture, inside the double-tap window.
//! - A right click is a long press, held past the phone's own long-press
//!   timeout.
//! - A drag moves, then rests before it lifts, so the view sees no fling; a
//!   right-button drag first rests for a long press (moving an icon).
//! - A scroll is a swipe the other way that rests before it lifts, by a fixed
//!   distance per notch, kept away from the screen's edges, where a swipe
//!   would open the notification shade or go back or home.
//! - Keys are global actions or key events (`keys`); text goes to the
//!   focused field.
//!
//! `dispatchGesture` cancels a gesture in progress, so the service awaits
//! each one before the next.

use crate::device::{DeviceCall, GestureCall, Segment, Stroke, TouchCall};
use crate::keys::{self, KeyPress};
use pb_mapper_computer_proto::{Action, Failure, MouseButton, Point};

const TAP_MS: u32 = 50;
const TAP_GAP_MS: u32 = 100;
/// Held past the phone's long-press timeout by this much.
const LONG_PRESS_MARGIN_MS: u32 = 300;
/// When the phone has not said its timeouts: Android's defaults are 100 ms
/// and 400 ms.
const DEFAULT_LONG_PRESS_MS: u32 = 500;
const DRAG_MS: u32 = 600;
/// The rest before a drag or a scroll lifts: the view's velocity tracker
/// then reads nothing to fling with.
const REST_MS: u32 = 150;
/// One scroll notch, in density-independent pixels.
const NOTCH_DP: f64 = 60.0;
/// How fast a scroll swipe moves, in pixels a millisecond.
const SWIPE_SPEED: f64 = 1.5;
const MIN_SWIPE_MS: u32 = 250;
/// The share of the screen kept clear at each edge for scroll swipes.
const EDGE: f64 = 0.1;
/// The most swipes one scroll action becomes.
const MAX_SWIPES: usize = 16;

/// What the plan needs of the display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub display: u32,
    pub width: f64,
    pub height: f64,
    /// Pixels per density-independent pixel.
    pub density: f64,
    pub long_press_ms: u32,
}

impl Geometry {
    fn long_press_ms(&self) -> u32 {
        let timeout = if self.long_press_ms > 0 {
            self.long_press_ms
        } else {
            DEFAULT_LONG_PRESS_MS
        };
        timeout.saturating_add(LONG_PRESS_MARGIN_MS)
    }

    /// `point`, on the display: Android refuses a stroke off it.
    fn clamp(&self, point: Point) -> [f32; 2] {
        let x = point.x.clamp(0.0, (self.width - 1.0).max(0.0));
        let y = point.y.clamp(0.0, (self.height - 1.0).max(0.0));
        [x as f32, y as f32]
    }

    fn center(&self) -> Point {
        Point::new(self.width / 2.0, self.height / 2.0)
    }
}

/// One thing the service does, or one pause.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Call(DeviceCall),
    Wait(u32),
}

impl Step {
    /// How long the step itself takes on the phone, beyond the call.
    pub fn duration_ms(&self) -> u64 {
        match self {
            Self::Call(DeviceCall::Gesture(GestureCall { strokes, .. })) => strokes
                .iter()
                .map(|stroke| u64::from(stroke.start_ms) + u64::from(stroke.duration_ms))
                .max()
                .unwrap_or(0),
            Self::Call(DeviceCall::Touch(TouchCall { segments, .. })) => segments
                .iter()
                .map(|segment| u64::from(segment.duration_ms))
                .sum(),
            Self::Call(_) => 0,
            Self::Wait(ms) => u64::from(*ms),
        }
    }
}

/// The steps of one action: none for a move, several for a long scroll.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Planned {
    pub steps: Vec<Step>,
}

/// Plan `actions` from `pointer`, where the last one left the finger (none
/// before the first touch); it moves as the actions do.
pub fn plan(
    actions: &[Action],
    pointer: &mut Option<Point>,
    geometry: &Geometry,
) -> Result<Vec<Planned>, Failure> {
    actions
        .iter()
        .map(|action| plan_one(action, pointer, geometry))
        .collect()
}

fn plan_one(
    action: &Action,
    pointer: &mut Option<Point>,
    geometry: &Geometry,
) -> Result<Planned, Failure> {
    let display = geometry.display;
    let steps = match action {
        // A finger has no hover: moving only says where the next touch goes.
        Action::Move { at } => {
            *pointer = Some(*at);
            Vec::new()
        }
        Action::Click { at, button, count } => {
            let at = at.or(*pointer).ok_or_else(|| {
                Failure::invalid("click where? the finger has not touched yet: give `at`")
            })?;
            *pointer = Some(at);
            let point = geometry.clamp(at);
            let strokes = match button {
                MouseButton::Left => (0..u32::from(*count))
                    .map(|n| Stroke {
                        points: vec![point],
                        start_ms: n * (TAP_MS + TAP_GAP_MS),
                        duration_ms: TAP_MS,
                    })
                    .collect(),
                MouseButton::Right => vec![Stroke {
                    points: vec![point],
                    start_ms: 0,
                    duration_ms: geometry.long_press_ms(),
                }],
                MouseButton::Middle => {
                    return Err(Failure::unsupported(
                        "a touch screen has no middle button; press the key \"home\" to go home",
                    ));
                }
            };
            vec![Step::Call(DeviceCall::Gesture(GestureCall {
                display,
                strokes,
            }))]
        }
        Action::Button { .. } => {
            return Err(Failure::unsupported(
                "a touch screen cannot hold a button between requests: click, or drag from one point to another",
            ));
        }
        Action::Drag { from, to, button } => {
            *pointer = Some(*to);
            let (from, to) = (geometry.clamp(*from), geometry.clamp(*to));
            let mut segments = Vec::with_capacity(3);
            match button {
                MouseButton::Left => {}
                MouseButton::Right => segments.push(Segment {
                    points: vec![from],
                    duration_ms: geometry.long_press_ms(),
                }),
                MouseButton::Middle => {
                    return Err(Failure::unsupported("a touch screen has no middle button"));
                }
            }
            segments.push(Segment {
                points: vec![from, to],
                duration_ms: DRAG_MS,
            });
            segments.push(Segment {
                points: vec![to],
                duration_ms: REST_MS,
            });
            vec![Step::Call(DeviceCall::Touch(TouchCall {
                display,
                segments,
            }))]
        }
        Action::Scroll { at, dx, dy } => {
            let at = at.or(*pointer).unwrap_or_else(|| geometry.center());
            *pointer = Some(at);
            scroll(geometry, at, *dx, *dy)?
        }
        Action::Type { text } if text.is_empty() => Vec::new(),
        Action::Type { text } => vec![Step::Call(DeviceCall::Text { text: text.clone() })],
        Action::Keys { chord } => vec![Step::Call(match keys::parse(chord)? {
            KeyPress::Global(global) => DeviceCall::Global {
                action: global.code(),
            },
            KeyPress::Key { code, meta } => DeviceCall::Key { code, meta },
        })],
        Action::Wait { ms } => vec![Step::Wait(*ms)],
    };
    Ok(Planned { steps })
}

/// Scroll by notches at `at`: `dy` > 0 shows what is further down, so the
/// finger moves up; then `dx` the same way across.
fn scroll(geometry: &Geometry, at: Point, dx: i32, dy: i32) -> Result<Vec<Step>, Failure> {
    let notch = NOTCH_DP * geometry.density.max(0.5);
    let box_x = (geometry.width * EDGE, geometry.width * (1.0 - EDGE));
    let box_y = (geometry.height * EDGE, geometry.height * (1.0 - EDGE));
    let x = at.x.clamp(box_x.0, box_x.1);
    let y = at.y.clamp(box_y.0, box_y.1);
    let mut steps = Vec::new();
    for (from, to) in swipes(y, -f64::from(dy) * notch, box_y) {
        steps.push(swipe(geometry, Point::new(x, from), Point::new(x, to)));
    }
    for (from, to) in swipes(x, -f64::from(dx) * notch, box_x) {
        steps.push(swipe(geometry, Point::new(from, y), Point::new(to, y)));
    }
    if steps.len() > MAX_SWIPES {
        return Err(Failure::invalid("scroll fewer notches at once"));
    }
    Ok(steps)
}

/// Swipes along one axis that move the finger `travel` in all, each
/// centred on `anchor` where it fits and inside `(low, high)`.
fn swipes(anchor: f64, travel: f64, (low, high): (f64, f64)) -> Vec<(f64, f64)> {
    let span = (high - low).max(1.0);
    let mut left = travel;
    let mut out = Vec::new();
    while left.abs() >= 1.0 && out.len() <= MAX_SWIPES {
        let step = left.clamp(-span, span);
        let mut from = anchor - step / 2.0;
        let mut to = from + step;
        let shift = if from.min(to) < low {
            low - from.min(to)
        } else if from.max(to) > high {
            high - from.max(to)
        } else {
            0.0
        };
        from += shift;
        to += shift;
        out.push((from, to));
        left -= step;
    }
    out
}

fn swipe(geometry: &Geometry, from: Point, to: Point) -> Step {
    let distance = (to.x - from.x).hypot(to.y - from.y);
    let duration_ms = ((distance / SWIPE_SPEED) as u32).max(MIN_SWIPE_MS);
    let (from, to) = (geometry.clamp(from), geometry.clamp(to));
    Step::Call(DeviceCall::Touch(TouchCall {
        display: geometry.display,
        segments: vec![
            Segment {
                points: vec![from, to],
                duration_ms,
            },
            Segment {
                points: vec![to],
                duration_ms: REST_MS,
            },
        ],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_mapper_computer_proto::FailureKind;

    /// A 1080 x 2400 phone at 420 dpi.
    fn phone() -> Geometry {
        Geometry {
            display: 0,
            width: 1080.0,
            height: 2400.0,
            density: 420.0 / 160.0,
            long_press_ms: 500,
        }
    }

    fn calls(planned: &[Planned]) -> Vec<&DeviceCall> {
        planned
            .iter()
            .flat_map(|planned| &planned.steps)
            .filter_map(|step| match step {
                Step::Call(call) => Some(call),
                Step::Wait(_) => None,
            })
            .collect()
    }

    fn touch(call: &DeviceCall) -> &[Segment] {
        match call {
            DeviceCall::Touch(TouchCall { segments, .. }) => segments,
            other => panic!("not a touch: {other:?}"),
        }
    }

    #[test]
    fn clicks_are_taps_and_a_right_click_a_long_press() {
        let mut pointer = None;
        let actions = [
            Action::Move {
                at: Point::new(100.0, 200.0),
            },
            Action::Click {
                at: None,
                button: MouseButton::Left,
                count: 2,
            },
            Action::Click {
                at: Some(Point::new(5000.0, -3.0)),
                button: MouseButton::Right,
                count: 1,
            },
        ];
        let planned = plan(&actions, &mut pointer, &phone()).unwrap();
        assert!(planned[0].steps.is_empty());
        let DeviceCall::Gesture(GestureCall { strokes, .. }) = calls(&planned)[0] else {
            panic!("not a gesture");
        };
        // Two taps at the moved-to point, inside the double-tap window.
        assert_eq!(strokes.len(), 2);
        assert_eq!(strokes[0].points, vec![[100.0, 200.0]]);
        assert_eq!((strokes[1].start_ms, strokes[1].duration_ms), (150, 50));
        let DeviceCall::Gesture(GestureCall { strokes, .. }) = calls(&planned)[1] else {
            panic!("not a gesture");
        };
        // Clamped onto the display, held past the long-press timeout.
        assert_eq!(strokes[0].points, vec![[1079.0, 0.0]]);
        assert_eq!(strokes[0].duration_ms, 800);
        assert_eq!(pointer, Some(Point::new(5000.0, -3.0)));
    }

    #[test]
    fn what_a_touch_screen_cannot_do_fails_before_anything_is_done() {
        let mut pointer = None;
        let click = |button| Action::Click {
            at: Some(Point::new(1.0, 1.0)),
            button,
            count: 1,
        };
        let failed = plan(
            &[click(MouseButton::Left), click(MouseButton::Middle)],
            &mut pointer,
            &phone(),
        )
        .unwrap_err();
        assert_eq!(failed.kind, FailureKind::Unsupported);
        let held = Action::Button {
            button: MouseButton::Left,
            down: true,
        };
        assert!(plan(&[held], &mut pointer, &phone()).is_err());
        // No pointer yet: a click needs a place.
        let nowhere = Action::Click {
            at: None,
            button: MouseButton::Left,
            count: 1,
        };
        assert_eq!(
            plan(&[nowhere], &mut None, &phone()).unwrap_err().kind,
            FailureKind::InvalidRequest
        );
    }

    #[test]
    fn drags_rest_before_lifting_and_a_right_drag_long_presses_first() {
        let drag = |button| Action::Drag {
            from: Point::new(100.0, 100.0),
            to: Point::new(900.0, 100.0),
            button,
        };
        let planned = plan(&[drag(MouseButton::Left)], &mut None, &phone()).unwrap();
        let segments = touch(calls(&planned)[0]);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].points, vec![[100.0, 100.0], [900.0, 100.0]]);
        assert_eq!(segments[1].points, vec![[900.0, 100.0]]);
        let planned = plan(&[drag(MouseButton::Right)], &mut None, &phone()).unwrap();
        let segments = touch(calls(&planned)[0]);
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].points, vec![[100.0, 100.0]]);
        assert_eq!(segments[0].duration_ms, 800);
        // Each segment starts where the last ended.
        assert_eq!(segments[1].points[0], *segments[0].points.last().unwrap());
    }

    #[test]
    fn scrolling_swipes_the_other_way_away_from_the_edges() {
        let geometry = phone();
        let notch = NOTCH_DP * geometry.density;
        let down = Action::Scroll {
            at: Some(Point::new(540.0, 1200.0)),
            dx: 0,
            dy: 3,
        };
        let planned = plan(&[down], &mut None, &geometry).unwrap();
        let segments = touch(calls(&planned)[0]);
        let [from, to] = segments[0].points[..] else {
            panic!("a swipe is two points");
        };
        // Down the page is the finger going up, by three notches.
        assert!(from[1] > to[1]);
        assert!((f64::from(from[1] - to[1]) - 3.0 * notch).abs() < 1.0);
        assert_eq!(segments[1].duration_ms, REST_MS);

        // Far more than the screen holds: several swipes, none near an
        // edge, together the whole distance.
        let far = Action::Scroll {
            at: Some(Point::new(1070.0, 2390.0)),
            dx: 0,
            dy: -20,
        };
        let planned = plan(&[far], &mut None, &geometry).unwrap();
        let swipes = calls(&planned);
        assert!(swipes.len() > 1);
        let mut moved = 0.0;
        for swipe in swipes {
            let [from, to] = touch(swipe)[0].points[..] else {
                panic!("a swipe is two points");
            };
            for point in [from, to] {
                assert!(f64::from(point[1]) >= geometry.height * EDGE - 0.5);
                assert!(f64::from(point[1]) <= geometry.height * (1.0 - EDGE) + 0.5);
                assert!(f64::from(point[0]) <= geometry.width * (1.0 - EDGE) + 0.5);
            }
            moved += f64::from(to[1] - from[1]);
        }
        assert!((moved - 20.0 * notch).abs() < 2.0, "{moved}");
    }

    #[test]
    fn keys_and_text_become_their_calls() {
        let actions = [
            Action::Type {
                text: "héllo".into(),
            },
            Action::Type {
                text: String::new(),
            },
            Action::Keys {
                chord: "back".into(),
            },
            Action::Keys {
                chord: "ctrl+a".into(),
            },
            Action::Wait { ms: 20 },
        ];
        let planned = plan(&actions, &mut None, &phone()).unwrap();
        assert_eq!(planned.len(), 5);
        assert!(planned[1].steps.is_empty());
        assert_eq!(
            calls(&planned),
            vec![
                &DeviceCall::Text {
                    text: "héllo".into()
                },
                &DeviceCall::Global { action: 1 },
                &DeviceCall::Key {
                    code: 29,
                    meta: 0x3000
                },
            ]
        );
        assert_eq!(planned[4].steps, vec![Step::Wait(20)]);
    }
}
