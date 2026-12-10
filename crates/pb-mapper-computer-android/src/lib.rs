//! pb-mapper's computer-use backend for Android, built on the app's
//! accessibility service.
//!
//! ```text
//! GUI thread: AndroidComputer ──DeviceCall──▶ bridge ◀──next / reply── service worker (Kotlin)
//!   plans screenshots, touches,             (pull only)      takeScreenshot · dispatchGesture
//!   keys, trees and actions                                   performGlobalAction · InputMethod
//!                                                             getWindows · node actions
//! ```
//!
//! The planning is here, where it is tested on every OS: what a click, a
//! drag or a scroll is on a touch screen (`input`), which chord is a
//! global action and which a key event (`keys`), and how a window's nodes
//! read as the tree every host serves (`tree`). The service only calls
//! Android and reports what Android said ([`device`]); it pulls each call
//! through `pb-mapper-android-bridge`, so this crate names no OS API and
//! Rust never calls into Java.
//!
//! A screenshot the accessibility service cannot take (it is off, Android
//! refused, or it did not answer) comes from the phone's screen share
//! instead while the owner shares the screen, as a JPEG; a secure window
//! is refused either way.
//!
//! Screen space is the default display's physical pixels at scale 1, in its
//! current rotation; other displays are not served yet. Android gives an
//! accessibility client no pids: windows carry pid 0 and are named by id
//! or app.

pub mod device;

mod input;
mod keys;
mod tree;

use device::{
    ActCall, Acted, DeviceCall, DeviceInfo, DeviceTree, DeviceWindow, DeviceWindows, Done,
    Launched, ScreenshotCall, Shot, TreeCall,
};
use input::{Geometry, Step};
use pb_mapper_android_bridge::calls::{CallError, CallErrorKind, Calls};
use pb_mapper_android_bridge::capture::{Capture, Still};
use pb_mapper_computer_backend::{BackendInfo, ComputerBackend, Picture, plan_capture};
use pb_mapper_computer_proto::{
    CaptureMeta, DisplayInfo, Failure, FailureKind, FocusRequest, ImageFormat, InputRequest,
    LaunchReply, LaunchRequest, Outcome, Permissions, Point, Rect, ScreenshotRequest, UiActReply,
    UiActRequest, UiTree, UiTreeRequest, WindowInfo, WindowsRequest,
};
use serde::de::DeserializeOwned;
use std::sync::Arc;
use std::time::Duration;
use tree::Snapshots;

/// How long a call is waited for beyond what it takes on the phone.
const CALL_WAIT: Duration = Duration::from_secs(10);
/// How long the screen share is waited for when a screenshot falls back to
/// it.
const STILL_WAIT: Duration = Duration::from_secs(5);
/// How long the service walks a tree before it answers, truncated.
const TREE_DEADLINE_MS: u32 = 5000;
const DEFAULT_QUALITY: u8 = 80;
/// The display screen space is.
const DEFAULT_DISPLAY: u32 = 0;

/// The GUI backend of an Android host.
pub struct AndroidComputer {
    calls: Arc<Calls>,
    capture: Arc<Capture>,
    /// Where the last touch left the finger.
    pointer: Option<Point>,
    snapshots: Snapshots,
}

impl AndroidComputer {
    /// The backend over the process's bridge. It starts whether or not the
    /// service is on: until it is, the GUI calls say how to turn it on and
    /// the shell and files still work.
    pub fn new() -> Result<Self, Failure> {
        let bridge = pb_mapper_android_bridge::shared();
        Ok(Self::with(
            Arc::clone(&bridge.calls),
            Arc::clone(&bridge.capture),
        ))
    }

    /// The backend over these queues: the accessibility service's calls,
    /// and the screen share a screenshot falls back to.
    pub fn with(calls: Arc<Calls>, capture: Arc<Capture>) -> Self {
        Self {
            calls,
            capture,
            pointer: None,
            snapshots: Snapshots::default(),
        }
    }

    /// Android shows no prompt a host could raise: the owner turns the
    /// service on in Settings, and the app shows the way there.
    pub fn request_permissions() -> Permissions {
        permissions(service_on())
    }

    /// Ask the service, waiting `extra` beyond [`CALL_WAIT`]; the answer and
    /// its binary data.
    fn ask<T: DeserializeOwned>(
        &self,
        call: &DeviceCall,
        extra: Duration,
    ) -> Result<(T, Vec<u8>), Failure> {
        let answer = self.calls.call(call, CALL_WAIT + extra).map_err(failure)?;
        let outcome: Outcome<T> = serde_json::from_slice(&answer.json).map_err(|e| {
            Failure::failed(format!("the accessibility service answered badly: {e}"))
        })?;
        match outcome {
            Outcome::Ok(value) => Ok((value, answer.binary)),
            Outcome::Error(failure) => Err(failure),
        }
    }

    fn device(&self) -> Result<DeviceInfo, Failure> {
        self.ask(&DeviceCall::Info, Duration::ZERO)
            .map(|(info, _)| info)
    }

    /// The displays screen space covers: as the service reports them, or,
    /// while it cannot say and the owner shares the screen, as the screen
    /// share does.
    fn displays(&self) -> Result<Vec<DisplayInfo>, Failure> {
        match self.device() {
            Ok(device) => Ok(displays(&device)),
            Err(failure) => self
                .capture
                .display()
                .map(|display| {
                    vec![display_info(
                        DEFAULT_DISPLAY,
                        "",
                        display.width,
                        display.height,
                    )]
                })
                .ok_or(failure),
        }
    }

    fn device_windows(&self) -> Result<Vec<DeviceWindow>, Failure> {
        self.ask::<DeviceWindows>(&DeviceCall::Windows, Duration::ZERO)
            .map(|(reply, _)| reply.windows)
    }

    /// The window `request` names: by id, else the app's (its active window
    /// first), else none for the active one.
    fn find_window(
        &self,
        window: Option<u64>,
        pid: Option<u32>,
        app: Option<&str>,
    ) -> Result<Option<DeviceWindow>, Failure> {
        if window.is_none() && app.is_none() {
            return match pid {
                Some(_) => Err(no_pids()),
                None => Ok(None),
            };
        }
        let windows = self.device_windows()?;
        let found = match (window, app) {
            (Some(id), _) => windows
                .into_iter()
                .find(|candidate| u64::try_from(candidate.id).ok() == Some(id)),
            (None, Some(app)) => {
                let mut matching: Vec<_> = windows
                    .into_iter()
                    .filter(|candidate| {
                        tree::window_info(candidate).is_some_and(|info| info.is_app(app))
                    })
                    .collect();
                matching.sort_by_key(|candidate| !candidate.active);
                matching.into_iter().next()
            }
            (None, None) => None,
        };
        let what = match (window, app) {
            (Some(id), _) => format!("window {id}"),
            (None, Some(app)) => format!("a window of {app:?}"),
            (None, None) => "the window".into(),
        };
        found
            .map(Some)
            .ok_or_else(|| Failure::not_found(format!("no {what} on screen")))
    }

    fn launch_target(&self, target: &str) -> Result<LaunchReply, Failure> {
        self.ask::<Launched>(
            &DeviceCall::Launch {
                target: target.into(),
            },
            Duration::ZERO,
        )?;
        Ok(LaunchReply { pid: None })
    }
}

/// Whether the process's accessibility service is attached now.
pub fn service_on() -> bool {
    pb_mapper_android_bridge::shared().calls.attached()
}

/// Why a GUI call fails while no service is attached, with what turns it on.
pub fn service_off() -> Failure {
    Failure::new(
        FailureKind::PermissionDenied,
        "the pb-mapper accessibility service is off: turn it on in Settings > Accessibility > pb-mapper (on Android 13 and later, first allow restricted settings in the app's App info)",
    )
}

/// A call that got no answer, as the agent hears it.
fn failure(error: CallError) -> Failure {
    let kind = match error.kind {
        CallErrorKind::Off => return service_off(),
        CallErrorKind::Busy => FailureKind::Busy,
        CallErrorKind::Timeout => FailureKind::Timeout,
        CallErrorKind::Restarted | CallErrorKind::TooLarge | CallErrorKind::Invalid => {
            FailureKind::Failed
        }
    };
    Failure::new(kind, error.to_string())
}

/// Whether a screenshot the service did not take may come from the screen
/// share instead. Not what a secure window or a display that is not there
/// refused: the screen share has no more right to those.
fn falls_back(kind: FailureKind) -> bool {
    matches!(
        kind,
        FailureKind::PermissionDenied
            | FailureKind::Unsupported
            | FailureKind::Timeout
            | FailureKind::Busy
            | FailureKind::Failed
    )
}

fn permissions(attached: bool) -> Permissions {
    Permissions {
        accessibility: Some(attached),
        // Screenshots come through the same service: there is no separate
        // permission to grant.
        screen_recording: None,
    }
}

fn no_pids() -> Failure {
    Failure::unsupported("Android gives no process ids; name the window or the app")
}

fn display_info(id: u32, name: &str, width: u32, height: u32) -> DisplayInfo {
    DisplayInfo {
        id,
        name: name.into(),
        bounds: Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
        scale: 1.0,
        primary: true,
    }
}

/// The displays screen space covers: the default one, at its origin.
fn displays(info: &DeviceInfo) -> Vec<DisplayInfo> {
    info.displays
        .iter()
        .filter(|display| display.id == DEFAULT_DISPLAY)
        .map(|display| display_info(display.id, &display.name, display.width, display.height))
        .collect()
}

fn geometry(info: &DeviceInfo) -> Result<Geometry, Failure> {
    let display = info
        .displays
        .iter()
        .find(|display| display.id == DEFAULT_DISPLAY)
        .ok_or_else(|| Failure::failed("the phone reported no default display"))?;
    Ok(Geometry {
        display: display.id,
        width: f64::from(display.width),
        height: f64::from(display.height),
        density: match display.density_dpi {
            0 => 1.0,
            dpi => f64::from(dpi) / 160.0,
        },
        long_press_ms: info.long_press_ms,
    })
}

fn rect([left, top, right, bottom]: [i32; 4]) -> Rect {
    Rect::new(
        f64::from(left),
        f64::from(top),
        f64::from(right.saturating_sub(left)),
        f64::from(bottom.saturating_sub(top)),
    )
}

impl ComputerBackend for AndroidComputer {
    fn info(&mut self) -> BackendInfo {
        let attached = self.calls.attached();
        let device = if attached { self.device().ok() } else { None };
        let Some(device) = device else {
            return BackendInfo {
                os_version: "Android".into(),
                // What the screen share knows, while it runs: a screenshot
                // may still come from it.
                displays: self.displays().unwrap_or_default(),
                permissions: permissions(attached),
                accessibility: false,
            };
        };
        BackendInfo {
            os_version: format!(
                "Android {} (API {}), {} {}",
                device.release, device.sdk, device.manufacturer, device.model
            ),
            displays: displays(&device),
            permissions: permissions(true),
            accessibility: true,
        }
    }

    fn screenshot(&mut self, request: &ScreenshotRequest) -> Result<Picture, Failure> {
        let window = match request.window {
            Some(id) => self
                .find_window(Some(id), None, None)?
                .map(|window| rect(window.bounds)),
            None => None,
        };
        let plan = plan_capture(&self.displays()?, request, window)?;
        let source = plan.source;
        let crop = [
            source.x.round() as i32,
            source.y.round() as i32,
            source.width.round() as i32,
            source.height.round() as i32,
        ];
        let quality = request.quality.unwrap_or(DEFAULT_QUALITY).clamp(1, 100);
        let call = DeviceCall::Screenshot(ScreenshotCall {
            display: plan.display.id,
            crop,
            width: plan.width,
            height: plan.height,
            format: request.format,
            quality,
        });
        // The service may wait out Android's limit on how often a
        // screenshot is taken.
        let refused = match self.ask::<Shot>(&call, Duration::from_secs(2)) {
            Ok((shot, bytes)) => {
                let [x, y, width, _] = shot.source;
                return Ok(Picture {
                    meta: CaptureMeta {
                        width: shot.width,
                        height: shot.height,
                        origin: Point::new(f64::from(x), f64::from(y)),
                        scale: f64::from(shot.width) / f64::from(width.max(1)),
                        display: Some(plan.display.id),
                    },
                    format: request.format,
                    bytes,
                });
            }
            Err(refused) if falls_back(refused.kind) && self.capture.attached() => refused,
            Err(refused) => return Err(refused),
        };
        // The owner shares the screen: the picture comes from that capture.
        // Why the service took none says more than why this then failed.
        let [x, y, width, height] = crop.map(|side| u32::try_from(side).unwrap_or(0));
        let still = Still {
            crop: [x, y, width.max(1), height.max(1)],
            width: plan.width,
            height: plan.height,
            quality,
        };
        let bytes = self.capture.still(still, STILL_WAIT).map_err(|_| refused)?;
        Ok(Picture {
            meta: CaptureMeta {
                width: plan.width,
                height: plan.height,
                origin: Point::new(f64::from(x), f64::from(y)),
                scale: f64::from(plan.width) / f64::from(width.max(1)),
                display: Some(plan.display.id),
            },
            format: ImageFormat::Jpeg,
            bytes,
        })
    }

    fn input(&mut self, request: &InputRequest) -> Result<u32, Failure> {
        let geometry = geometry(&self.device()?)?;
        // Plan every action before performing any: one the phone cannot do
        // changes nothing.
        let planned = input::plan(&request.actions, self.pointer, &geometry)?;
        let mut performed = 0;
        for action in planned {
            for step in &action.steps {
                match step {
                    Step::Call(call) => {
                        let extra = Duration::from_millis(step.duration_ms());
                        self.ask::<Done>(call, extra)?;
                    }
                    Step::Wait(ms) => std::thread::sleep(Duration::from_millis(u64::from(*ms))),
                }
            }
            // Only now: an action that failed left the finger where the one
            // before it did.
            self.pointer = action.pointer;
            performed += 1;
        }
        Ok(performed)
    }

    fn windows(&mut self, request: &WindowsRequest) -> Result<Vec<WindowInfo>, Failure> {
        Ok(self
            .device_windows()?
            .iter()
            .filter_map(tree::window_info)
            .filter(|window| request.app.as_deref().is_none_or(|app| window.is_app(app)))
            .collect())
    }

    fn focus(&mut self, request: &FocusRequest) -> Result<(), Failure> {
        if request.window.is_none() && request.app.is_none() {
            return Err(match request.pid {
                Some(_) => no_pids(),
                None => Failure::invalid("name the window or the app to focus"),
            });
        }
        // An app comes forward as a launch brings its task forward. One on
        // screen is found first, so its package is started, not a guess.
        let target = match self.find_window(request.window, None, request.app.as_deref()) {
            Ok(Some(window)) => window.package,
            // Not on screen: the service finds the app by its name.
            Err(failure) if failure.kind == FailureKind::NotFound && request.window.is_none() => {
                request.app.clone().unwrap_or_default()
            }
            Err(failure) => return Err(failure),
            Ok(None) => return Err(Failure::invalid("name the window or the app to focus")),
        };
        self.launch_target(&target).map(|_| ())
    }

    fn launch(&mut self, request: &LaunchRequest) -> Result<LaunchReply, Failure> {
        if !request.args.is_empty() {
            return Err(Failure::unsupported(
                "an Android app takes no arguments; launch a URL or the app",
            ));
        }
        self.launch_target(&request.target)
    }

    fn ui_tree(&mut self, request: &UiTreeRequest) -> Result<UiTree, Failure> {
        let window = self.find_window(request.window, request.pid, request.app.as_deref())?;
        let snapshot = self.snapshots.begin();
        let call = DeviceCall::Tree(TreeCall {
            snapshot,
            window: window.map(|window| window.id),
            max_visited: tree::MAX_VISITED,
            max_depth: tree::MAX_WALK_DEPTH,
            deadline_ms: TREE_DEADLINE_MS,
        });
        let extra = Duration::from_millis(u64::from(TREE_DEADLINE_MS));
        let (device, _): (DeviceTree, _) = self.ask(&call, extra)?;
        let (nodes, truncated) = tree::flatten(snapshot, &device, request);
        self.snapshots.keep(snapshot, &device);
        Ok(UiTree {
            snapshot,
            window: device.window.as_ref().and_then(tree::window_info),
            nodes,
            truncated,
        })
    }

    fn ui_act(&mut self, request: &UiActRequest) -> Result<UiActReply, Failure> {
        let (snapshot, index, available) = self.snapshots.resolve(&request.element)?;
        let (action, value) = tree::native(request.action, available, request.value.as_deref())?;
        let call = DeviceCall::Act(ActCall {
            snapshot,
            index,
            action,
            value,
        });
        let (acted, _): (Acted, _) = self.ask(&call, Duration::ZERO)?;
        Ok(UiActReply {
            route: action.android_name().into(),
            value: acted.value,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_mapper_android_bridge::calls::{Answer, Pulled};
    use pb_mapper_android_bridge::capture::{CaptureInfo, Command, DisplayGeometry};
    use pb_mapper_computer_proto::{Action, FailureKind, MouseButton, UiAction};
    use serde_json::{Value, json};
    use std::sync::Mutex;
    use std::thread::JoinHandle;

    /// A service that answers as a phone would and records each call; a
    /// call whose `op` is in `refusing` fails as Android failing it.
    fn phone(
        calls: &Arc<Calls>,
        seen: Arc<Mutex<Vec<Value>>>,
        refusing: &'static [&'static str],
    ) -> JoinHandle<()> {
        let session = calls.attach();
        let calls = Arc::clone(calls);
        std::thread::spawn(move || {
            loop {
                let call = match calls.next(session, Duration::from_secs(5)) {
                    Pulled::Call(call) => call,
                    Pulled::Idle => continue,
                    Pulled::Detached => return,
                };
                let call: Value = serde_json::from_str(&call).unwrap();
                let id = call["id"].as_u64().unwrap();
                let op = call["op"].as_str().unwrap().to_string();
                let (ok, binary) = match op.as_str() {
                    "info" => (
                        json!({"sdk": 34, "release": "14", "manufacturer": "Google",
                               "model": "Pixel 8", "long_press_ms": 500,
                               "displays": [{"id": 0, "name": "Built-in", "width": 1080,
                                             "height": 2400, "density_dpi": 420}]}),
                        Vec::new(),
                    ),
                    "screenshot" => (
                        json!({"width": call["width"], "height": call["height"],
                               "source": call["crop"]}),
                        b"png".to_vec(),
                    ),
                    "windows" => (
                        json!({"windows": [
                            {"id": 7, "type": 1, "package": "com.android.settings",
                             "label": "Settings", "bounds": [0, 0, 1080, 2400],
                             "active": true},
                            {"id": 9, "type": 4, "package": "com.pb_mapper.ui",
                             "bounds": [0, 0, 10, 10]}]}),
                        Vec::new(),
                    ),
                    "tree" => (
                        json!({"window": {"id": 7, "type": 1, "package": "com.android.settings",
                                          "label": "Settings", "bounds": [0, 0, 1080, 2400]},
                               "nodes": [
                                   {"class": "android.widget.FrameLayout", "bounds": [0, 0, 1080, 2400]},
                                   {"parent": 0, "class": "android.widget.Button", "text": "OK",
                                    "clickable": true, "actions": ["click", "focus"],
                                    "bounds": [10, 10, 210, 110]}]}),
                        Vec::new(),
                    ),
                    _ => (json!({}), Vec::new()),
                };
                seen.lock().unwrap().push(call);
                let reply = if refusing.contains(&op.as_str()) {
                    json!({"error": {"kind": "failed", "message": "Android refused"}})
                } else {
                    json!({ "ok": ok })
                };
                let json = serde_json::to_vec(&reply).unwrap();
                calls.reply(session, id, Answer { json, binary });
            }
        })
    }

    fn ops(seen: &Mutex<Vec<Value>>) -> Vec<String> {
        seen.lock()
            .unwrap()
            .iter()
            .map(|call| call["op"].as_str().unwrap().to_string())
            .collect()
    }

    fn click(x: f64, y: f64) -> Action {
        Action::Click {
            at: Some(Point::new(x, y)),
            button: MouseButton::Left,
            count: 1,
        }
    }

    /// A phone whose service is attached and fails the calls in `refusing`.
    struct Attached {
        computer: AndroidComputer,
        calls: Arc<Calls>,
        capture: Arc<Capture>,
        /// The calls the service saw.
        seen: Arc<Mutex<Vec<Value>>>,
    }

    fn attached(refusing: &'static [&'static str]) -> Attached {
        let (calls, capture) = (Arc::new(Calls::default()), Arc::new(Capture::default()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        phone(&calls, Arc::clone(&seen), refusing);
        Attached {
            computer: AndroidComputer::with(Arc::clone(&calls), Arc::clone(&capture)),
            calls,
            capture,
            seen,
        }
    }

    #[test]
    fn a_phone_is_worked_through_its_service() {
        let (calls, capture) = (Arc::new(Calls::default()), Arc::new(Capture::default()));
        let mut computer = AndroidComputer::with(Arc::clone(&calls), capture);
        // Off: the shell still works, and each GUI call says how to turn it on.
        assert_eq!(computer.info().permissions.accessibility, Some(false));
        let off = computer.input(&InputRequest { actions: vec![] });
        assert_eq!(off.unwrap_err().kind, FailureKind::PermissionDenied);

        let seen = Arc::new(Mutex::new(Vec::new()));
        let service = phone(&calls, Arc::clone(&seen), &[]);
        let info = computer.info();
        assert!(info.accessibility && info.os_version.contains("Pixel 8"));
        assert_eq!(info.displays[0].bounds, Rect::new(0.0, 0.0, 1080.0, 2400.0));

        // A window's screenshot is its area of the display.
        let picture = computer
            .screenshot(&ScreenshotRequest {
                window: Some(7),
                max_size: Some(0),
                ..Default::default()
            })
            .unwrap();
        assert_eq!((picture.meta.width, picture.meta.height), (1080, 2400));
        assert_eq!(picture.bytes, b"png");

        // The overlay is no window to work.
        let windows = computer.windows(&WindowsRequest::default()).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].app, "Settings");

        seen.lock().unwrap().clear();
        let performed = computer
            .input(&InputRequest {
                actions: vec![
                    click(100.0, 200.0),
                    Action::Keys {
                        chord: "back".into(),
                    },
                ],
            })
            .unwrap();
        assert_eq!(performed, 2);
        assert_eq!(ops(&seen), ["info", "gesture", "global"]);

        // A tree's ids reach its nodes' actions; a press is a click.
        let tree = computer
            .ui_tree(&UiTreeRequest {
                app: Some("settings".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(tree.window.as_ref().map(|w| w.id), Some(7));
        let ok = &tree.nodes[0];
        assert_eq!((ok.role.as_str(), ok.name.as_str()), ("button", "OK"));
        let acted = computer
            .ui_act(&UiActRequest {
                element: ok.id.clone(),
                action: UiAction::Press,
                value: None,
            })
            .unwrap();
        assert_eq!(acted.route, "ACTION_CLICK");
        let act = seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            (&act["snapshot"], &act["index"], &act["action"]),
            (&json!(tree.snapshot), &json!(1), &json!("click"))
        );
        // Pids mean nothing here.
        let by_pid = computer.ui_tree(&UiTreeRequest {
            pid: Some(42),
            ..Default::default()
        });
        assert_eq!(by_pid.unwrap_err().kind, FailureKind::Unsupported);

        // A newer session replaces the service's, whose worker then stops.
        let newer = calls.attach();
        service.join().unwrap();
        calls.detach(newer);
        assert!(!calls.attached());
    }

    /// The finger is remembered where the last action performed left it:
    /// one that Android failed, and those planned after it, move nothing.
    #[test]
    fn a_failed_action_leaves_the_finger_where_the_one_before_left_it() {
        let Attached {
            mut computer,
            calls,
            seen,
            ..
        } = attached(&["text"]);
        let failed = computer.input(&InputRequest {
            actions: vec![
                click(100.0, 200.0),
                Action::Type { text: "hi".into() },
                Action::Move {
                    at: Point::new(900.0, 900.0),
                },
            ],
        });
        assert_eq!(failed.unwrap_err().kind, FailureKind::Failed);
        seen.lock().unwrap().clear();
        // A click without a place goes where the finger was left.
        let again = Action::Click {
            at: None,
            button: MouseButton::Left,
            count: 1,
        };
        computer
            .input(&InputRequest {
                actions: vec![again],
            })
            .unwrap();
        let tap = seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(tap["strokes"][0]["points"], json!([[100.0, 200.0]]));
        calls.detach(1);
    }

    /// The service takes no screenshot while the owner shares the screen:
    /// the picture is the shared screen's, cropped and sized as planned, as
    /// a JPEG. Without a screen share the service's refusal stands.
    #[test]
    fn a_screenshot_the_service_cannot_take_comes_from_the_screen_share() {
        let Attached {
            mut computer,
            calls,
            capture,
            ..
        } = attached(&["screenshot"]);
        let request = ScreenshotRequest {
            region: Some(Rect::new(100.0, 200.0, 540.0, 1200.0)),
            max_size: Some(0),
            ..Default::default()
        };
        assert_eq!(
            computer.screenshot(&request).unwrap_err().kind,
            FailureKind::Failed
        );

        let session = capture.attach(CaptureInfo {
            display: DisplayGeometry {
                width: 1080,
                height: 2400,
                ..Default::default()
            },
            ..Default::default()
        });
        let share = std::thread::spawn({
            let capture = Arc::clone(&capture);
            move || {
                let Command::Still(asked) = capture.next(session, Duration::from_secs(5)) else {
                    panic!("no still was asked for");
                };
                capture.still_done(session, asked.id, Ok(b"jpeg".to_vec()));
                asked.still
            }
        });
        let picture = computer.screenshot(&request).unwrap();
        let still = share.join().unwrap();
        assert_eq!(still.crop, [100, 200, 540, 1200]);
        assert_eq!((still.width, still.height), (540, 1200));
        assert_eq!(
            (picture.format, &picture.bytes[..]),
            (ImageFormat::Jpeg, &b"jpeg"[..])
        );
        assert_eq!(picture.meta.origin, Point::new(100.0, 200.0));
        assert_eq!((picture.meta.width, picture.meta.scale), (540, 1.0));

        // With the service off the screen share still shows the screen.
        calls.detach(1);
        let share = std::thread::spawn({
            let capture = Arc::clone(&capture);
            move || {
                let Command::Still(asked) = capture.next(session, Duration::from_secs(5)) else {
                    panic!("no still was asked for");
                };
                capture.still_done(session, asked.id, Ok(b"jpeg".to_vec()));
            }
        });
        assert_eq!(computer.info().displays.len(), 1);
        assert!(computer.screenshot(&ScreenshotRequest::default()).is_ok());
        share.join().unwrap();
    }
}
