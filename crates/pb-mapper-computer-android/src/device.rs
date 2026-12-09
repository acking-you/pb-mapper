//! What the accessibility service is asked to do, and what it answers: the
//! JSON the Kotlin side (`ComputerDevice`) reads and writes. A call is one
//! object tagged by `op` with the bridge's `id` beside its fields; an answer
//! is an `Outcome` (`{"ok": …}` or `{"error": {"kind", "message"}}`), with
//! a screenshot's bytes as its binary data.
//!
//! The service stays thin: it calls Android and reports what Android said.
//! Coordinates are the display's physical pixels; rectangles from Android
//! are `[left, top, right, bottom]`, rectangles to it `[x, y, width,
//! height]`. Both sides change together; nothing else speaks this.

use pb_mapper_computer_proto::ImageFormat;
use serde::{Deserialize, Serialize};

/// A call, as the bridge hands it to the service.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DeviceCall {
    /// [`DeviceInfo`].
    Info,
    /// `takeScreenshot`, cropped and scaled: [`Shot`] and the encoded image.
    Screenshot(ScreenshotCall),
    /// One `GestureDescription` whose strokes may overlap: [`Done`].
    Gesture(GestureCall),
    /// One finger, each segment continuing the last (`continueStroke`), so
    /// that it can rest before it moves or before it lifts: [`Done`].
    Touch(TouchCall),
    /// `performGlobalAction`: [`Done`].
    Global { action: i32 },
    /// Text into the focused field: [`Done`] with the route taken.
    Text { text: String },
    /// A key press into the focused field, with its meta state: [`Done`].
    Key { code: i32, meta: i32 },
    /// `getWindows()`: [`DeviceWindows`].
    Windows,
    /// Start or bring forward an app by package or label, or open a URL:
    /// [`Launched`].
    Launch { target: String },
    /// The nodes of a window, kept by the service as snapshot `snapshot`:
    /// [`DeviceTree`].
    Tree(TreeCall),
    /// An action on a node of a kept snapshot: [`Acted`].
    Act(ActCall),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScreenshotCall {
    pub display: u32,
    /// `[x, y, width, height]` of the display to keep.
    pub crop: [i32; 4],
    /// The picture's size.
    pub width: u32,
    pub height: u32,
    pub format: ImageFormat,
    /// JPEG quality, 1..=100.
    pub quality: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stroke {
    /// Where the finger goes, in order: one point stays put.
    pub points: Vec<[f32; 2]>,
    /// From the start of the gesture.
    pub start_ms: u32,
    pub duration_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GestureCall {
    pub display: u32,
    pub strokes: Vec<Stroke>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Segment {
    /// Starts where the previous segment ended; one point rests there.
    pub points: Vec<[f32; 2]>,
    pub duration_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TouchCall {
    pub display: u32,
    pub segments: Vec<Segment>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TreeCall {
    pub snapshot: u32,
    /// A window id from [`DeviceWindows`]; the active window when unset.
    pub window: Option<i32>,
    /// Nodes walked before the walk stops, truncated.
    pub max_visited: u32,
    /// Levels below the root walked.
    pub max_depth: u32,
    pub deadline_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActCall {
    pub snapshot: u32,
    /// The node's position in the snapshot's `nodes`.
    pub index: u32,
    pub action: NodeAction,
    /// `set_text`'s text, `set_progress`'s number.
    pub value: Option<String>,
}

/// The `AccessibilityAction`s this backend uses, by name; the service maps
/// each to Android's own and lists a node's in its terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeAction {
    Click,
    LongClick,
    ContextClick,
    Focus,
    Select,
    SetText,
    SetProgress,
    Expand,
    Collapse,
    Dismiss,
    ScrollForward,
    ScrollBackward,
    ShowOnScreen,
    ImeEnter,
    /// An action of a newer service.
    #[serde(other)]
    Unknown,
}

impl NodeAction {
    /// The Android constant, for a reply's `route`.
    pub fn android_name(self) -> &'static str {
        match self {
            Self::Click => "ACTION_CLICK",
            Self::LongClick => "ACTION_LONG_CLICK",
            Self::ContextClick => "ACTION_CONTEXT_CLICK",
            Self::Focus => "ACTION_FOCUS",
            Self::Select => "ACTION_SELECT",
            Self::SetText => "ACTION_SET_TEXT",
            Self::SetProgress => "ACTION_SET_PROGRESS",
            Self::Expand => "ACTION_EXPAND",
            Self::Collapse => "ACTION_COLLAPSE",
            Self::Dismiss => "ACTION_DISMISS",
            Self::ScrollForward => "ACTION_SCROLL_FORWARD",
            Self::ScrollBackward => "ACTION_SCROLL_BACKWARD",
            Self::ShowOnScreen => "ACTION_SHOW_ON_SCREEN",
            Self::ImeEnter => "ACTION_IME_ENTER",
            Self::Unknown => "unknown",
        }
    }
}

// ---- answers ----

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct DeviceInfo {
    /// `Build.VERSION.SDK_INT`.
    pub sdk: u32,
    pub release: String,
    pub manufacturer: String,
    pub model: String,
    pub displays: Vec<DeviceDisplay>,
    /// `ViewConfiguration`'s tap and long-press timeouts together: how long
    /// a touch is held before a long press is seen.
    pub long_press_ms: u32,
    /// The keyguard shows: the phone is locked.
    pub locked: bool,
    /// The screen is on.
    pub interactive: bool,
    /// The service's input method is there (Android 13 and later): text and
    /// keys reach the focused field as a keyboard's would.
    pub input_method: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct DeviceDisplay {
    pub id: u32,
    pub name: String,
    /// Physical pixels in the current rotation.
    pub width: u32,
    pub height: u32,
    pub density_dpi: u32,
    /// `Surface.ROTATION_*`, 0 to 3.
    pub rotation: u32,
}

/// A screenshot taken: the picture's size, and the part of the display it
/// shows (`[x, y, width, height]`), which the service clamps to the display
/// it found.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub source: [i32; 4],
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Done {
    /// How it was done, where there was a choice (`input_method`,
    /// `set_text`).
    pub route: Option<String>,
}

/// `AccessibilityWindowInfo.TYPE_ACCESSIBILITY_OVERLAY`.
pub const TYPE_ACCESSIBILITY_OVERLAY: i32 = 4;
/// `AccessibilityWindowInfo.TYPE_MAGNIFICATION_OVERLAY`.
pub const TYPE_MAGNIFICATION_OVERLAY: i32 = 6;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct DeviceWindow {
    pub id: i32,
    /// `AccessibilityWindowInfo.TYPE_*`.
    #[serde(rename = "type")]
    pub kind: i32,
    pub layer: i32,
    pub title: String,
    /// Its root node's package.
    pub package: String,
    /// That package's app label, localized.
    pub label: String,
    /// `[left, top, right, bottom]`.
    pub bounds: [i32; 4],
    pub active: bool,
    pub focused: bool,
    pub display: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct DeviceWindows {
    pub windows: Vec<DeviceWindow>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Launched {
    pub package: Option<String>,
}

/// A window's nodes in depth-first order, each naming its parent's
/// position; the service keeps them as the call's snapshot.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct DeviceTree {
    pub window: Option<DeviceWindow>,
    pub nodes: Vec<DeviceNode>,
    /// The walk stopped at its budget or deadline.
    pub truncated: bool,
}

/// One `AccessibilityNodeInfo`. Flags are sent only when set.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct DeviceNode {
    /// The parent's position in `nodes`, -1 for the root.
    pub parent: i32,
    pub class: String,
    /// None while the field shows its hint.
    pub text: Option<String>,
    pub desc: Option<String>,
    pub hint: Option<String>,
    /// `stateDescription`: "On", "50 percent".
    pub state: Option<String>,
    pub view_id: Option<String>,
    /// `[left, top, right, bottom]` on screen.
    pub bounds: [i32; 4],
    /// `RangeInfo`: `[min, max, current]`.
    pub range: Option<[f32; 3]>,
    pub actions: Vec<NodeAction>,
    pub clickable: bool,
    pub long_clickable: bool,
    pub editable: bool,
    pub checkable: bool,
    pub checked: bool,
    pub disabled: bool,
    pub focused: bool,
    pub scrollable: bool,
    pub selected: bool,
    /// Not visible to the user: scrolled away or covered.
    pub hidden: bool,
    pub password: bool,
}

impl Default for DeviceNode {
    fn default() -> Self {
        Self {
            parent: -1,
            class: String::new(),
            text: None,
            desc: None,
            hint: None,
            state: None,
            view_id: None,
            bounds: [0; 4],
            range: None,
            actions: Vec::new(),
            clickable: false,
            long_clickable: false,
            editable: false,
            checkable: false,
            checked: false,
            disabled: false,
            focused: false,
            scrollable: false,
            selected: false,
            hidden: false,
            password: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Acted {
    /// The node's text read back after `set_text`.
    pub value: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_tagged_by_op_and_answers_tolerate_what_they_omit() {
        let call = DeviceCall::Touch(TouchCall {
            display: 0,
            segments: vec![Segment {
                points: vec![[1.0, 2.0]],
                duration_ms: 50,
            }],
        });
        assert_eq!(
            serde_json::to_string(&call).unwrap(),
            r#"{"op":"touch","display":0,"segments":[{"points":[[1.0,2.0]],"duration_ms":50}]}"#
        );
        assert_eq!(
            serde_json::to_string(&DeviceCall::Global { action: 1 }).unwrap(),
            r#"{"op":"global","action":1}"#
        );
        let node: DeviceNode = serde_json::from_str(
            r#"{"class":"android.widget.Button","text":"OK","bounds":[0,0,10,10],"actions":["click","teleport"],"clickable":true}"#,
        )
        .unwrap();
        assert_eq!(node.parent, -1);
        assert_eq!(node.actions, vec![NodeAction::Click, NodeAction::Unknown]);
        assert!(node.clickable && !node.disabled && !node.hidden);
        let window: DeviceWindow =
            serde_json::from_str(r#"{"id":7,"type":1,"package":"com.android.settings"}"#).unwrap();
        assert_eq!((window.id, window.kind), (7, 1));
    }
}
