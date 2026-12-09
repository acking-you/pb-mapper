//! A window's accessibility nodes flattened for a model, as the Mac and
//! Windows trees are: roles every OS shares where one fits, the name a
//! person reads, unnamed wrappers that cost no depth, nodes off screen left
//! out, and a node budget. The service keeps the nodes of each snapshot, so
//! `s<snapshot>:<index>` names exactly the node the model saw until four
//! newer snapshots evict it; this side keeps what each node can do.

use crate::device::{DeviceNode, DeviceTree, DeviceWindow, NodeAction};
use pb_mapper_computer_proto::{
    DEFAULT_TREE_NODES, Failure, FailureKind, MAX_TREE_NODES, Rect, UiAction, UiNode,
    UiTreeRequest, WindowInfo,
};
use std::collections::VecDeque;

/// Snapshots kept, here and by the service.
pub const KEPT: usize = 4;
/// Nodes the service walks before it stops, truncated.
pub const MAX_VISITED: u32 = 5000;
/// Levels below the root the service walks.
pub const MAX_WALK_DEPTH: u32 = 64;
const DEFAULT_DEPTH: u32 = 40;
const MAX_TEXT: usize = 200;

#[derive(Default)]
pub struct Snapshots {
    next: u32,
    kept: VecDeque<(u32, Vec<Vec<NodeAction>>)>,
}

impl Snapshots {
    /// The number of the next snapshot.
    pub fn begin(&mut self) -> u32 {
        self.next = self.next.wrapping_add(1);
        self.next
    }

    /// What each node of `snapshot` can do, by its position.
    pub fn keep(&mut self, snapshot: u32, tree: &DeviceTree) {
        let actions = tree.nodes.iter().map(|node| node.actions.clone()).collect();
        self.kept.push_back((snapshot, actions));
        while self.kept.len() > KEPT {
            self.kept.pop_front();
        }
    }

    /// The node `id` names, and what it can do.
    pub fn resolve(&self, id: &str) -> Result<(u32, u32, &[NodeAction]), Failure> {
        let (snapshot, index) = parse_id(id)?;
        let actions = self
            .kept
            .iter()
            .find(|(kept, _)| *kept == snapshot)
            .and_then(|(_, nodes)| nodes.get(usize::try_from(index).ok()?))
            .ok_or_else(|| {
                Failure::new(
                    FailureKind::Stale,
                    format!("{id} is from a tree that is gone; read the tree again"),
                )
            })?;
        Ok((snapshot, index, actions))
    }
}

fn parse_id(id: &str) -> Result<(u32, u32), Failure> {
    id.strip_prefix('s')
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(snapshot, index)| Some((snapshot.parse().ok()?, index.parse().ok()?)))
        .ok_or_else(|| {
            Failure::invalid(format!("{id:?} is not an element id (s<snapshot>:<index>)"))
        })
}

fn rect([left, top, right, bottom]: [i32; 4]) -> Option<Rect> {
    let (width, height) = (right.saturating_sub(left), bottom.saturating_sub(top));
    (width > 0 && height > 0).then(|| {
        Rect::new(
            f64::from(left),
            f64::from(top),
            f64::from(width),
            f64::from(height),
        )
    })
}

/// A window as the protocol lists it; none for the overlays nobody works.
pub fn window_info(window: &DeviceWindow) -> Option<WindowInfo> {
    use crate::device::{TYPE_ACCESSIBILITY_OVERLAY, TYPE_MAGNIFICATION_OVERLAY};
    if matches!(
        window.kind,
        TYPE_ACCESSIBILITY_OVERLAY | TYPE_MAGNIFICATION_OVERLAY
    ) {
        return None;
    }
    let app = if window.label.is_empty() {
        window.package.clone()
    } else {
        window.label.clone()
    };
    Some(WindowInfo {
        id: u64::try_from(window.id).ok()?,
        // Android does not give an accessibility client the window's pid.
        pid: 0,
        title: if window.title.is_empty() {
            app.clone()
        } else {
            window.title.clone()
        },
        app,
        process: window.package.clone(),
        bounds: rect(window.bounds).unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0)),
        focused: window.active,
    })
}

fn clipped(text: Option<&str>) -> Option<String> {
    let text = text?.trim();
    if text.is_empty() {
        return None;
    }
    Some(match text.char_indices().nth(MAX_TEXT) {
        Some((at, _)) => format!("{}…", text.get(..at).unwrap_or(text)),
        None => text.to_string(),
    })
}

/// The class's own name: `android.widget.Button` is `Button`, and
/// `…TabLayout$TabView` is `TabView`.
fn short(class: &str) -> &str {
    class.rsplit(['.', '$']).next().unwrap_or(class)
}

/// A role every OS shares, where one fits.
fn role(node: &DeviceNode) -> String {
    let class = short(&node.class);
    let shared = match class {
        "Button"
        | "ImageButton"
        | "MaterialButton"
        | "AppCompatButton"
        | "AppCompatImageButton"
        | "FloatingActionButton"
        | "ExtendedFloatingActionButton"
        | "Chip" => "button",
        "EditText"
        | "AutoCompleteTextView"
        | "MultiAutoCompleteTextView"
        | "TextInputEditText"
        | "AppCompatEditText"
        | "SearchAutoComplete" => "text_field",
        "CheckBox" | "AppCompatCheckBox" | "MaterialCheckBox" | "CheckedTextView" => "checkbox",
        "Switch" | "SwitchCompat" | "SwitchMaterial" | "MaterialSwitch" | "ToggleButton" => {
            "switch"
        }
        "RadioButton" | "AppCompatRadioButton" | "MaterialRadioButton" => "radio",
        "TextView" | "AppCompatTextView" | "MaterialTextView" => "text",
        "ImageView" | "AppCompatImageView" | "ShapeableImageView" => "image",
        "SeekBar" | "AppCompatSeekBar" | "Slider" | "RangeSlider" | "RatingBar" => "slider",
        "ProgressBar" | "LinearProgressIndicator" | "CircularProgressIndicator" => "progress",
        "Spinner" | "AppCompatSpinner" => "combobox",
        "RecyclerView" | "ListView" | "GridView" | "ExpandableListView" => "list",
        "ScrollView" | "NestedScrollView" | "HorizontalScrollView" | "ViewPager" | "ViewPager2" => {
            "scroll_area"
        }
        "TabWidget" | "TabLayout" => "tab_list",
        "TabView" | "Tab" => "tab",
        "WebView" => "web_area",
        "Toolbar" | "MaterialToolbar" | "ActionBar" => "toolbar",
        _ => "",
    };
    let role = match shared {
        "text_field" if node.password => "password_field",
        "" if node.editable => "text_field",
        "" if node.checkable => "checkbox",
        "" if node.clickable => "button",
        "" if node.scrollable => "scroll_area",
        "" => {
            return match class {
                // Layouts and Compose's plain nodes.
                "View" | "ViewGroup" | "FrameLayout" | "LinearLayout" | "RelativeLayout"
                | "ConstraintLayout" | "CoordinatorLayout" | "CardView" | "MaterialCardView"
                | "ComposeView" | "AndroidComposeView" | "" => "group".into(),
                other => other.to_lowercase(),
            };
        }
        shared => shared,
    };
    role.into()
}

/// What the protocol offers of a node's actions, in its terms.
fn ui_actions(node: &DeviceNode) -> Vec<UiAction> {
    let ranged = node.range.is_some();
    let mut out: Vec<UiAction> = Vec::new();
    for action in &node.actions {
        let offered: &[UiAction] = match action {
            NodeAction::Click if node.checkable => &[UiAction::Press, UiAction::Toggle],
            NodeAction::Click => &[UiAction::Press],
            NodeAction::LongClick | NodeAction::ContextClick => &[UiAction::ShowMenu],
            NodeAction::Focus => &[UiAction::Focus],
            NodeAction::Select => &[UiAction::Select],
            NodeAction::SetText | NodeAction::SetProgress => &[UiAction::SetValue],
            NodeAction::Expand => &[UiAction::Expand],
            NodeAction::Collapse => &[UiAction::Collapse],
            NodeAction::Dismiss => &[UiAction::Cancel],
            NodeAction::ScrollForward if ranged => &[UiAction::Increment],
            NodeAction::ScrollBackward if ranged => &[UiAction::Decrement],
            NodeAction::ShowOnScreen => &[UiAction::ScrollIntoView],
            NodeAction::ImeEnter => &[UiAction::Confirm],
            NodeAction::ScrollForward | NodeAction::ScrollBackward | NodeAction::Unknown => &[],
        };
        for action in offered {
            if !out.contains(action) {
                out.push(*action);
            }
        }
    }
    out
}

/// The name a person reads, and the value beside it.
fn name_and_value(node: &DeviceNode) -> (String, Option<String>) {
    let text = clipped(node.text.as_deref());
    let desc = clipped(node.desc.as_deref());
    let hint = clipped(node.hint.as_deref());
    let state = clipped(node.state.as_deref());
    let (name, value) = if node.editable {
        (desc.or(hint), text)
    } else {
        let value = if let Some([_, _, current]) = node.range {
            state.or_else(|| Some(format!("{current}")))
        } else if node.checkable {
            state.or_else(|| Some(if node.checked { "on" } else { "off" }.into()))
        } else {
            state
        };
        (text.or(desc).or(hint), value)
    };
    let name = name.unwrap_or_default();
    let value = value.filter(|value| *value != name);
    (name, value)
}

/// The nodes of `tree` that a model reads, as snapshot `snapshot` names
/// them; whether some were left out for the budget.
pub fn flatten(snapshot: u32, tree: &DeviceTree, request: &UiTreeRequest) -> (Vec<UiNode>, bool) {
    let max_nodes = request
        .max_nodes
        .unwrap_or(DEFAULT_TREE_NODES)
        .clamp(1, MAX_TREE_NODES) as usize;
    let max_depth = request.max_depth.unwrap_or(DEFAULT_DEPTH) as usize;
    let query = request
        .query
        .as_deref()
        .map(str::to_lowercase)
        .filter(|query| !query.is_empty());
    // The depth each node's children start at: a wrapper's children take
    // its own.
    let mut child_depth: Vec<usize> = Vec::with_capacity(tree.nodes.len());
    let mut nodes = Vec::new();
    let mut truncated = tree.truncated;
    for (index, node) in tree.nodes.iter().enumerate() {
        let depth = usize::try_from(node.parent)
            .ok()
            .filter(|parent| *parent < index)
            .and_then(|parent| child_depth.get(parent).copied())
            .unwrap_or(0);
        let (name, value) = name_and_value(node);
        let actions = ui_actions(node);
        let interesting =
            !name.is_empty() || value.is_some() || !actions.is_empty() || node.editable;
        child_depth.push(if interesting { depth + 1 } else { depth });
        if !interesting || node.hidden || depth > max_depth {
            continue;
        }
        let role = role(node);
        if let Some(query) = &query {
            let hay =
                format!("{role} {name} {}", value.as_deref().unwrap_or_default()).to_lowercase();
            if !hay.contains(query.as_str()) {
                continue;
            }
        }
        if nodes.len() == max_nodes {
            truncated = true;
            break;
        }
        nodes.push(UiNode {
            id: format!("s{snapshot}:{index}"),
            depth: u16::try_from(depth).unwrap_or(u16::MAX),
            role,
            name,
            value,
            bounds: rect(node.bounds),
            enabled: !node.disabled,
            focused: node.focused,
            actions,
        });
    }
    (nodes, truncated)
}

/// The Android action that does `action` on a node that can do
/// `available`, with the value it takes.
pub fn native(
    action: UiAction,
    available: &[NodeAction],
    value: Option<&str>,
) -> Result<(NodeAction, Option<String>), Failure> {
    let has = |wanted: NodeAction| available.contains(&wanted);
    let first = |wanted: &[NodeAction]| wanted.iter().copied().find(|action| has(*action));
    let chosen = match action {
        UiAction::Press | UiAction::Toggle => first(&[NodeAction::Click]),
        UiAction::ShowMenu => first(&[NodeAction::LongClick, NodeAction::ContextClick]),
        UiAction::Focus => first(&[NodeAction::Focus]),
        UiAction::Select => first(&[NodeAction::Select, NodeAction::Click]),
        UiAction::Expand => first(&[NodeAction::Expand]),
        UiAction::Collapse => first(&[NodeAction::Collapse]),
        UiAction::Cancel => first(&[NodeAction::Dismiss]),
        UiAction::Increment => first(&[NodeAction::ScrollForward]),
        UiAction::Decrement => first(&[NodeAction::ScrollBackward]),
        UiAction::ScrollIntoView => first(&[NodeAction::ShowOnScreen]),
        UiAction::Confirm => first(&[NodeAction::ImeEnter, NodeAction::Click]),
        UiAction::SetValue => {
            let value = value.ok_or_else(|| Failure::invalid("set_value needs a value"))?;
            if has(NodeAction::SetProgress) {
                let number: f32 = value.trim().parse().map_err(|_| {
                    Failure::invalid(format!("{value:?} is not a number for this slider"))
                })?;
                return Ok((NodeAction::SetProgress, Some(number.to_string())));
            }
            return match has(NodeAction::SetText) {
                true => Ok((NodeAction::SetText, Some(value.to_string()))),
                false => Err(Failure::unsupported("this element takes no value")),
            };
        }
        UiAction::Raise | UiAction::Unknown => None,
    };
    chosen
        .map(|action| (action, None))
        .ok_or_else(|| Failure::unsupported(format!("the element offers no {action:?} action")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(parent: i32, class: &str) -> DeviceNode {
        DeviceNode {
            parent,
            class: class.into(),
            bounds: [0, 0, 100, 50],
            ..DeviceNode::default()
        }
    }

    /// A settings screen: a layout, a list, a row with a switch, a field and
    /// a row scrolled away.
    fn screen() -> DeviceTree {
        let mut nodes = vec![
            node(-1, "android.widget.FrameLayout"),
            node(0, "androidx.recyclerview.widget.RecyclerView"),
            node(1, "android.widget.LinearLayout"),
            node(2, "android.widget.TextView"),
            node(2, "android.widget.Switch"),
            node(1, "android.widget.EditText"),
            node(1, "android.widget.TextView"),
        ];
        nodes[1].scrollable = true;
        nodes[1].actions = vec![NodeAction::ScrollForward];
        nodes[2].clickable = true;
        nodes[2].actions = vec![NodeAction::Click];
        nodes[3].text = Some("Wi-Fi".into());
        nodes[4].checkable = true;
        nodes[4].checked = true;
        nodes[4].actions = vec![NodeAction::Click, NodeAction::Focus];
        nodes[5].editable = true;
        nodes[5].hint = Some("Search".into());
        nodes[5].text = Some("print".into());
        nodes[5].actions = vec![NodeAction::SetText, NodeAction::Click];
        nodes[6].text = Some("Scrolled away".into());
        nodes[6].hidden = true;
        DeviceTree {
            window: None,
            nodes,
            truncated: false,
        }
    }

    #[test]
    fn a_tree_is_flattened_for_a_model() {
        let (nodes, truncated) = flatten(7, &screen(), &UiTreeRequest::default());
        assert!(!truncated);
        let summary: Vec<_> = nodes
            .iter()
            .map(|n| {
                (
                    n.id.as_str(),
                    n.depth,
                    n.role.as_str(),
                    n.name.as_str(),
                    n.value.as_deref(),
                )
            })
            .collect();
        // The layout and the unnamed list cost no depth, the row is a
        // button, the field's text is its value and its hint its name, and
        // the hidden row is left out.
        assert_eq!(
            summary,
            vec![
                ("s7:2", 0, "button", "", None),
                ("s7:3", 1, "text", "Wi-Fi", None),
                ("s7:4", 1, "switch", "", Some("on")),
                ("s7:5", 0, "text_field", "Search", Some("print")),
            ]
        );
        assert_eq!(
            nodes[2].actions,
            vec![UiAction::Press, UiAction::Toggle, UiAction::Focus]
        );
        // A query keeps matches only; a budget truncates.
        let wifi = UiTreeRequest {
            query: Some("wi-fi".into()),
            ..Default::default()
        };
        assert_eq!(flatten(7, &screen(), &wifi).0.len(), 1);
        let one = UiTreeRequest {
            max_nodes: Some(1),
            ..Default::default()
        };
        let (nodes, truncated) = flatten(7, &screen(), &one);
        assert!(nodes.len() == 1 && truncated);
    }

    #[test]
    fn snapshots_resolve_until_evicted() {
        let mut snapshots = Snapshots::default();
        let first = snapshots.begin();
        snapshots.keep(first, &screen());
        let (snapshot, index, actions) = snapshots.resolve(&format!("s{first}:4")).unwrap();
        assert_eq!((snapshot, index), (first, 4));
        assert!(actions.contains(&NodeAction::Click));
        assert_eq!(
            snapshots.resolve("s1:99").unwrap_err().kind,
            FailureKind::Stale
        );
        assert_eq!(
            snapshots.resolve("button").unwrap_err().kind,
            FailureKind::InvalidRequest
        );
        for _ in 0..KEPT {
            let next = snapshots.begin();
            snapshots.keep(next, &screen());
        }
        assert_eq!(
            snapshots.resolve(&format!("s{first}:4")).unwrap_err().kind,
            FailureKind::Stale
        );
    }

    #[test]
    fn protocol_actions_map_to_what_the_node_offers() {
        let slider = [NodeAction::SetProgress, NodeAction::ScrollForward];
        assert_eq!(
            native(UiAction::SetValue, &slider, Some(" 40 ")).unwrap(),
            (NodeAction::SetProgress, Some("40".into()))
        );
        assert!(native(UiAction::SetValue, &slider, Some("lots")).is_err());
        assert_eq!(
            native(UiAction::Increment, &slider, None).unwrap().0,
            NodeAction::ScrollForward
        );
        let field = [NodeAction::SetText];
        assert_eq!(
            native(UiAction::SetValue, &field, Some("hi")).unwrap(),
            (NodeAction::SetText, Some("hi".into()))
        );
        // No click: unsupported, so the agent clicks the element's centre.
        assert_eq!(
            native(UiAction::Press, &field, None).unwrap_err().kind,
            FailureKind::Unsupported
        );
        assert_eq!(
            native(UiAction::ShowMenu, &[NodeAction::ContextClick], None)
                .unwrap()
                .0,
            NodeAction::ContextClick
        );
    }

    #[test]
    fn overlays_are_not_windows_to_work() {
        let app = DeviceWindow {
            id: 3,
            kind: 1,
            package: "com.android.settings".into(),
            label: "Settings".into(),
            bounds: [0, 0, 1080, 2400],
            active: true,
            ..Default::default()
        };
        let info = window_info(&app).unwrap();
        assert_eq!(
            (info.app.as_str(), info.process.as_str()),
            ("Settings", "com.android.settings")
        );
        assert!(info.focused && info.is_app("settings"));
        assert_eq!(info.bounds, Rect::new(0.0, 0.0, 1080.0, 2400.0));
        let overlay = DeviceWindow { kind: 4, ..app };
        assert!(window_info(&overlay).is_none());
    }
}
