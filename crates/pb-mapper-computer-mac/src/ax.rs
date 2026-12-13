//! The accessibility tree of a window, flattened for a model, and actions on
//! its elements. A tree is a snapshot: its elements stay retained, named
//! `s<snapshot>:<index>`, until four newer snapshots evict it, so an action
//! names exactly the element the model saw. Each element's attributes come
//! in one round trip; unnamed wrappers are skipped without costing depth,
//! and the walk stops at a node budget and a deadline.

use super::cf;
use objc2_application_services::{AXError, AXIsProcessTrusted, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString, CFType, CGPoint, CGSize};
use pb_mapper_computer_proto::{
    DEFAULT_TREE_NODES, Failure, FailureKind, MAX_TREE_NODES, Rect, UiActReply, UiActRequest,
    UiAction, UiNode, UiTree, UiTreeRequest, WindowInfo,
};
use std::collections::VecDeque;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

const KEPT: usize = 4;
const MAX_VISITED: usize = 20_000;
const DEADLINE: Duration = Duration::from_secs(5);
const MAX_TEXT: usize = 200;
const DEFAULT_DEPTH: u32 = 40;
/// How long one app may take to answer one request.
const APP_TIMEOUT: f32 = 1.5;

unsafe extern "C" {
    /// The window server id of a window element. Private but stable since
    /// macOS 10.5; every window manager uses it.
    fn _AXUIElementGetWindow(element: &AXUIElement, id: *mut u32) -> AXError;
}

pub(super) fn trusted() -> bool {
    // SAFETY: no arguments; reads the process's trust.
    unsafe { AXIsProcessTrusted() }
}

/// Ask macOS to prompt for Accessibility; whether it is granted now.
pub(super) fn prompt_trust() -> bool {
    // SAFETY: a static key, and a dictionary of it.
    unsafe {
        let options = cf::dictionary(&[(
            objc2_application_services::kAXTrustedCheckOptionPrompt,
            CFBoolean::new(true),
        )]);
        objc2_application_services::AXIsProcessTrustedWithOptions(Some(&options))
    }
}

#[derive(Default)]
pub(super) struct Snapshots {
    next: u32,
    kept: VecDeque<(u32, Vec<CFRetained<AXUIElement>>)>,
}

impl Snapshots {
    pub(super) fn clear(&mut self) {
        self.kept.clear();
    }
}

fn ax_failure(error: AXError, what: &str) -> Failure {
    let kind = match error.0 {
        -25211 => FailureKind::PermissionDenied, // APIDisabled
        -25202 => FailureKind::Stale,            // InvalidUIElement
        -25205 | -25206 | -25208 => FailureKind::Unsupported, // attribute/action unsupported, not implemented
        -25204 => FailureKind::Timeout,                       // CannotComplete
        _ => FailureKind::Failed,
    };
    Failure::new(kind, format!("{what} failed (AXError {})", error.0))
}

fn attribute(
    element: &AXUIElement,
    name: &CFString,
) -> Result<Option<CFRetained<CFType>>, AXError> {
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: an element, an attribute name and where to put the value.
    let error = unsafe { element.copy_attribute_value(name, NonNull::from(&mut value)) };
    match error.0 {
        0 => Ok(NonNull::new(value.cast_mut()).map(|value| {
            // SAFETY: a "Copy" function's result, owned by the caller.
            unsafe { CFRetained::from_raw(value) }
        })),
        // No value, unsupported.
        -25212 | -25205 => Ok(None),
        _ => Err(error),
    }
}

fn named(name: &'static str) -> CFRetained<CFString> {
    CFString::from_static_str(name)
}

fn element_attribute(element: &AXUIElement, name: &'static str) -> Option<CFRetained<AXUIElement>> {
    attribute(element, &named(name))
        .ok()??
        .downcast::<AXUIElement>()
        .ok()
}

fn children(value: Option<&CFType>) -> Vec<CFRetained<AXUIElement>> {
    let Some(array) = value.and_then(|value| value.downcast_ref::<CFArray>()) else {
        return Vec::new();
    };
    // SAFETY: only read through; each item is checked below.
    let array: &CFArray<CFType> = unsafe { array.cast_unchecked() };
    (0..array.len())
        .filter_map(|index| array.get(index)?.downcast::<AXUIElement>().ok())
        .collect()
}

fn point(value: Option<&CFType>) -> Option<CGPoint> {
    let value = value?.downcast_ref::<AXValue>()?;
    let mut point = CGPoint::default();
    // SAFETY: a CGPoint for an AXValue of that type.
    unsafe { value.value(AXValueType::CGPoint, NonNull::from(&mut point).cast()) }.then_some(point)
}

fn size(value: Option<&CFType>) -> Option<CGSize> {
    let value = value?.downcast_ref::<AXValue>()?;
    let mut size = CGSize::default();
    // SAFETY: a CGSize for an AXValue of that type.
    unsafe { value.value(AXValueType::CGSize, NonNull::from(&mut size).cast()) }.then_some(size)
}

fn boolean(value: Option<&CFType>) -> Option<bool> {
    Some(value?.downcast_ref::<CFBoolean>()?.as_bool())
}

fn clipped(text: String) -> String {
    let text = text.trim();
    match text.char_indices().nth(MAX_TEXT) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// The attributes one round trip fetches, in this order.
const ATTRIBUTES: [&str; 11] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXPosition",
    "AXSize",
    "AXEnabled",
    "AXFocused",
    "AXChildren",
    "AXPlaceholderValue",
];

struct Fetched {
    values: Vec<Option<CFRetained<CFType>>>,
}

impl Fetched {
    fn get(&self, index: usize) -> Option<&CFType> {
        self.values.get(index)?.as_deref()
    }
    fn text(&self, index: usize) -> Option<String> {
        cf::text(self.get(index)?)
            .map(clipped)
            .filter(|text| !text.is_empty())
    }
}

fn fetch(element: &AXUIElement, names: &CFArray<CFString>) -> Result<Fetched, AXError> {
    let mut values: *const CFArray = std::ptr::null();
    // SAFETY: an element, an array of attribute names and where to put the
    // array of values.
    let error = unsafe {
        element.copy_multiple_attribute_values(
            names.as_opaque(),
            objc2_application_services::AXCopyMultipleAttributeOptions(0),
            NonNull::from(&mut values),
        )
    };
    if error.0 != 0 {
        return Err(error);
    }
    let Some(values) = NonNull::new(values.cast_mut()) else {
        return Err(AXError(-25212));
    };
    // SAFETY: a "Copy" function's result, owned by the caller; an array of
    // CF values, one per name, an AXValue of the error type where missing.
    let values: CFRetained<CFArray<CFType>> =
        unsafe { CFRetained::cast_unchecked(CFRetained::from_raw(values)) };
    let values = (0..ATTRIBUTES.len())
        .map(|index| {
            let value = values.get(index)?;
            let missing = value
                .downcast_ref::<AXValue>()
                // SAFETY: reads the value's type.
                .is_some_and(|value| unsafe { value.r#type() } == AXValueType::AXError);
            (!missing).then_some(value)
        })
        .collect();
    Ok(Fetched { values })
}

fn actions(element: &AXUIElement) -> Vec<String> {
    let mut names: *const CFArray = std::ptr::null();
    // SAFETY: an element and where to put its action names.
    if unsafe { element.copy_action_names(NonNull::from(&mut names)) }.0 != 0 {
        return Vec::new();
    }
    let Some(names) = NonNull::new(names.cast_mut()) else {
        return Vec::new();
    };
    // SAFETY: a "Copy" function's result: an array of strings.
    let names: CFRetained<CFArray<CFString>> =
        unsafe { CFRetained::cast_unchecked(CFRetained::from_raw(names)) };
    (0..names.len())
        .filter_map(|index| names.get(index).map(|name| name.to_string()))
        .collect()
}

/// A role every OS shares, where one fits.
fn role(role: &str, subrole: Option<&str>) -> String {
    match (role, subrole) {
        (_, Some("AXSearchField")) => "search_field",
        (_, Some("AXTabButton")) => "tab",
        (_, Some("AXCloseButton")) => "close_button",
        (_, Some("AXMinimizeButton")) => "minimize_button",
        (_, Some("AXFullScreenButton" | "AXZoomButton")) => "zoom_button",
        (_, Some("AXSecureTextField")) => "password_field",
        ("AXButton", _) => "button",
        ("AXTextField", _) => "text_field",
        ("AXTextArea", _) => "text_area",
        ("AXStaticText", _) => "text",
        ("AXCheckBox", _) => "checkbox",
        ("AXRadioButton", _) => "radio",
        ("AXPopUpButton", _) => "popup",
        ("AXComboBox", _) => "combobox",
        ("AXSlider", _) => "slider",
        ("AXMenuItem", _) => "menu_item",
        ("AXMenuButton", _) => "menu_button",
        ("AXMenu", _) => "menu",
        ("AXLink", _) => "link",
        ("AXImage", _) => "image",
        ("AXTabGroup", _) => "tab_list",
        ("AXTable", _) => "table",
        ("AXRow", _) => "row",
        ("AXCell", _) => "cell",
        ("AXList", _) => "list",
        ("AXOutline", _) => "tree",
        ("AXWindow", _) => "window",
        ("AXSheet", _) => "sheet",
        ("AXToolbar", _) => "toolbar",
        ("AXGroup", _) => "group",
        ("AXScrollArea", _) => "scroll_area",
        ("AXWebArea", _) => "web_area",
        ("AXHeading", _) => "heading",
        ("AXDisclosureTriangle", _) => "disclosure",
        ("AXIncrementor", _) => "stepper",
        ("AXProgressIndicator", _) => "progress",
        ("AXSplitter", _) => "splitter",
        ("AXColorWell", _) => "color_well",
        ("AXSegmentedControl", _) => "segmented",
        _ => return role.trim_start_matches("AX").to_lowercase(),
    }
    .into()
}

fn action(name: &str) -> Option<UiAction> {
    Some(match name {
        "AXPress" => UiAction::Press,
        "AXShowMenu" => UiAction::ShowMenu,
        "AXIncrement" => UiAction::Increment,
        "AXDecrement" => UiAction::Decrement,
        "AXConfirm" => UiAction::Confirm,
        "AXCancel" => UiAction::Cancel,
        "AXRaise" => UiAction::Raise,
        "AXPick" => UiAction::Select,
        "AXScrollToVisible" => UiAction::ScrollIntoView,
        _ => return None,
    })
}

const EDITABLE: [&str; 4] = ["AXTextField", "AXTextArea", "AXComboBox", "AXSearchField"];
const WRAPPERS: [&str; 6] = [
    "AXGroup",
    "AXScrollArea",
    "AXSplitGroup",
    "AXLayoutArea",
    "AXUnknown",
    "AXLayoutItem",
];

/// The pid of the app that has the keyboard, when accessibility says.
pub(super) fn frontmost_pid() -> Option<u32> {
    if !trusted() {
        return None;
    }
    // SAFETY: the system-wide element.
    let system = unsafe { AXUIElement::new_system_wide() };
    let app = element_attribute(&system, "AXFocusedApplication")?;
    pid(&app)
}

fn pid(element: &AXUIElement) -> Option<u32> {
    let mut pid: libc::pid_t = 0;
    // SAFETY: an element and where to put its pid.
    (unsafe { element.pid(NonNull::from(&mut pid)) }.0 == 0).then_some(pid as u32)
}

fn window_id(element: &AXUIElement) -> Option<u64> {
    let mut id = 0u32;
    // SAFETY: an element and where to put its window id.
    (unsafe { _AXUIElementGetWindow(element, &mut id) }.0 == 0 && id != 0).then_some(u64::from(id))
}

fn application(pid: u32) -> CFRetained<AXUIElement> {
    // SAFETY: an application element for a pid; failures surface on use.
    let app = unsafe { AXUIElement::new_application(pid as libc::pid_t) };
    // SAFETY: a timeout for every request to this app.
    unsafe { app.set_messaging_timeout(APP_TIMEOUT) };
    // Chromium and Electron build their tree only for an assistive client
    // that asks; a native app ignores the attribute.
    // SAFETY: a boolean attribute of the application element.
    let _ =
        unsafe { app.set_attribute_value(&named("AXManualAccessibility"), CFBoolean::new(true)) };
    app
}

/// The window element of `window` in app `pid`, else its focused or main
/// window.
fn window_of(app: &AXUIElement, window: Option<u64>) -> Result<CFRetained<AXUIElement>, Failure> {
    if let Some(id) = window {
        let windows = attribute(app, &named("AXWindows"))
            .map_err(|e| ax_failure(e, "reading the app's windows"))?;
        return children(windows.as_deref())
            .into_iter()
            .find(|element| window_id(element) == Some(id))
            .ok_or_else(|| Failure::not_found(format!("accessibility does not show window {id}")));
    }
    element_attribute(app, "AXFocusedWindow")
        .or_else(|| element_attribute(app, "AXMainWindow"))
        .or_else(|| {
            let windows = attribute(app, &named("AXWindows")).ok()?;
            children(windows.as_deref()).into_iter().next()
        })
        .ok_or_else(|| Failure::not_found("the app shows no window to accessibility"))
}

pub(super) fn raise(pid: u32, window: Option<u64>) -> Result<(), Failure> {
    let app = application(pid);
    // SAFETY: a boolean attribute of the application element.
    let error = unsafe { app.set_attribute_value(&named("AXFrontmost"), CFBoolean::new(true)) };
    if error.0 != 0 {
        return Err(ax_failure(error, "bringing the app forward"));
    }
    if let Ok(element) = window_of(&app, window) {
        // SAFETY: an action and a boolean attribute of a window element.
        unsafe {
            element.perform_action(&named("AXRaise"));
            element.set_attribute_value(&named("AXMain"), CFBoolean::new(true));
        }
    }
    Ok(())
}

pub(super) fn tree(snapshots: &mut Snapshots, request: &UiTreeRequest) -> Result<UiTree, Failure> {
    let windows = super::apps::windows(None).unwrap_or_default();
    let target: Option<&WindowInfo> = match (request.window, request.pid, request.app.as_deref()) {
        (Some(id), _, _) => Some(
            windows
                .iter()
                .find(|window| window.id == id)
                .ok_or_else(|| Failure::not_found(format!("no on-screen window {id}")))?,
        ),
        (None, Some(pid), _) => windows.iter().find(|window| window.pid == pid),
        (None, None, Some(app)) => Some(
            windows
                .iter()
                .find(|window| window.is_app(app))
                .ok_or_else(|| Failure::not_found(format!("no window of {app:?} on screen")))?,
        ),
        (None, None, None) => windows.iter().find(|window| window.focused),
    };
    let pid = match (target, request.pid) {
        (Some(window), _) => window.pid,
        (None, Some(pid)) => pid,
        (None, None) => {
            frontmost_pid().ok_or_else(|| Failure::not_found("no app has the focus"))?
        }
    };
    let app = application(pid);
    let root = window_of(&app, request.window)?;
    let window = target.cloned().or_else(|| {
        let id = window_id(&root)?;
        windows.iter().find(|window| window.id == id).cloned()
    });

    snapshots.next = snapshots.next.wrapping_add(1);
    let snapshot = snapshots.next;
    let max_nodes = request
        .max_nodes
        .unwrap_or(DEFAULT_TREE_NODES)
        .clamp(1, MAX_TREE_NODES) as usize;
    let max_depth = request.max_depth.unwrap_or(DEFAULT_DEPTH) as usize;
    let query = request
        .query
        .as_deref()
        .map(str::to_lowercase)
        .filter(|q| !q.is_empty());
    let names: Vec<CFRetained<CFString>> = ATTRIBUTES.iter().map(|name| named(name)).collect();
    let names = CFArray::from_retained_objects(&names);

    let started = Instant::now();
    let mut nodes = Vec::new();
    let mut elements = Vec::new();
    let mut truncated = false;
    let mut visited = 0usize;
    // Depth-first, children in order: a stack of (element, depth) pushed in
    // reverse.
    let mut stack = vec![(root, 0usize)];
    while let Some((element, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_VISITED || started.elapsed() > DEADLINE {
            truncated = true;
            break;
        }
        let Ok(fetched) = fetch(&element, &names) else {
            continue;
        };
        let raw_role = fetched.text(0).unwrap_or_default();
        let subrole = fetched.text(1);
        let name = fetched
            .text(2)
            .or_else(|| fetched.text(3))
            .or_else(|| fetched.text(10))
            .unwrap_or_default();
        let value = fetched.text(4).filter(|value| *value != name);
        let available: Vec<UiAction> = actions(&element)
            .iter()
            .filter_map(|name| action(name))
            .collect();
        let editable = EDITABLE.contains(&raw_role.as_str());
        let wrapper =
            WRAPPERS.contains(&raw_role.as_str()) && name.is_empty() && available.is_empty();
        let interesting =
            !wrapper && (!name.is_empty() || value.is_some() || !available.is_empty() || editable);
        let child_depth = if wrapper { depth } else { depth + 1 };
        if child_depth <= max_depth {
            let kids = children(fetched.get(9));
            stack.extend(kids.into_iter().rev().map(|kid| (kid, child_depth)));
        }
        if !interesting {
            continue;
        }
        let role = role(&raw_role, subrole.as_deref());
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
        let bounds = match (point(fetched.get(5)), size(fetched.get(6))) {
            (Some(p), Some(s)) if s.width > 0.0 && s.height > 0.0 => {
                Some(Rect::new(p.x, p.y, s.width, s.height))
            }
            _ => None,
        };
        let mut actions = available;
        if editable {
            actions.push(UiAction::SetValue);
        }
        nodes.push(UiNode {
            id: format!("s{snapshot}:{}", elements.len()),
            depth: depth.min(u16::MAX as usize) as u16,
            role,
            name,
            value,
            bounds,
            enabled: boolean(fetched.get(7)).unwrap_or(true),
            focused: boolean(fetched.get(8)).unwrap_or(false),
            actions,
        });
        elements.push(element);
    }
    snapshots.kept.push_back((snapshot, elements));
    while snapshots.kept.len() > KEPT {
        snapshots.kept.pop_front();
    }
    Ok(UiTree {
        snapshot,
        window,
        nodes,
        truncated,
    })
}

fn resolve<'a>(snapshots: &'a Snapshots, id: &str) -> Result<&'a AXUIElement, Failure> {
    let parsed = id
        .strip_prefix('s')
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(snapshot, index)| {
            Some((snapshot.parse::<u32>().ok()?, index.parse::<usize>().ok()?))
        });
    let Some((snapshot, index)) = parsed else {
        return Err(Failure::invalid(format!(
            "{id:?} is not an element id (s<snapshot>:<index>)"
        )));
    };
    snapshots
        .kept
        .iter()
        .find(|(kept, _)| *kept == snapshot)
        .and_then(|(_, elements)| elements.get(index))
        .map(|element| &**element)
        .ok_or_else(|| {
            Failure::new(
                FailureKind::Stale,
                format!("{id} is from a tree that is gone; read the tree again"),
            )
        })
}

fn perform(element: &AXUIElement, name: &'static str) -> Result<(), AXError> {
    // SAFETY: an action name on a retained element.
    let error = unsafe { element.perform_action(&named(name)) };
    if error.0 == 0 { Ok(()) } else { Err(error) }
}

fn settable(element: &AXUIElement, name: &'static str) -> bool {
    let mut settable: u8 = 0;
    // SAFETY: an attribute name on a retained element, and where to put
    // the answer.
    let error =
        unsafe { element.is_attribute_settable(&named(name), NonNull::from(&mut settable)) };
    error.0 == 0 && settable != 0
}

fn set(element: &AXUIElement, name: &'static str, value: &CFType) -> Result<(), Failure> {
    // SAFETY: an attribute name and a CF value on a retained element.
    let error = unsafe { element.set_attribute_value(&named(name), value) };
    if error.0 == 0 {
        Ok(())
    } else {
        Err(ax_failure(error, &format!("setting {name}")))
    }
}

pub(super) fn act(snapshots: &Snapshots, request: &UiActRequest) -> Result<UiActReply, Failure> {
    let element = resolve(snapshots, &request.element)?;
    // A disabled element takes nothing: say so, rather than let the agent
    // click or type at it instead.
    let enabled = attribute(element, &named("AXEnabled")).ok().flatten();
    if boolean(enabled.as_deref()) == Some(false) {
        return Err(Failure::invalid(format!("{} is disabled", request.element)));
    }
    let done = |route: &str| {
        Ok(UiActReply {
            route: route.into(),
            value: None,
        })
    };
    // The next action is tried only when the element says it has no such
    // action: one that failed or timed out may have happened, and must not
    // be followed by another, nor become a click.
    let first = |names: &[&'static str]| -> Result<UiActReply, Failure> {
        let mut last = AXError(-25206);
        for name in names {
            match perform(element, name) {
                Ok(()) => return done(name),
                // ActionUnsupported, NotImplemented: nothing was done.
                Err(error) if matches!(error.0, -25206 | -25208) => last = error,
                Err(error) => return Err(ax_failure(error, "the action")),
            }
        }
        Err(ax_failure(last, "the action"))
    };
    match request.action {
        UiAction::Press | UiAction::Toggle => first(&["AXPress", "AXConfirm", "AXPick"]),
        UiAction::ShowMenu => first(&["AXShowMenu"]),
        UiAction::Increment => first(&["AXIncrement"]),
        UiAction::Decrement => first(&["AXDecrement"]),
        UiAction::Confirm => first(&["AXConfirm", "AXPress"]),
        UiAction::Cancel => first(&["AXCancel"]),
        UiAction::Raise => first(&["AXRaise"]),
        UiAction::ScrollIntoView => first(&["AXScrollToVisible"]),
        // Selected by its attribute where it has a settable one, else by
        // an action; never both.
        UiAction::Select if settable(element, "AXSelected") => {
            set(element, "AXSelected", CFBoolean::new(true)).and_then(|()| done("AXSelected"))
        }
        UiAction::Select => first(&["AXPick", "AXPress"]),
        UiAction::Expand => {
            set(element, "AXExpanded", CFBoolean::new(true)).and_then(|()| done("AXExpanded"))
        }
        UiAction::Collapse => {
            set(element, "AXExpanded", CFBoolean::new(false)).and_then(|()| done("AXExpanded"))
        }
        UiAction::Focus => {
            set(element, "AXFocused", CFBoolean::new(true)).and_then(|()| done("AXFocused"))
        }
        UiAction::SetValue => {
            let value = request
                .value
                .as_deref()
                .ok_or_else(|| Failure::invalid("set_value needs a value"))?;
            set(element, "AXValue", &CFString::from_str(value))?;
            let value = attribute(element, &named("AXValue"))
                .ok()
                .flatten()
                .and_then(|value| cf::text(&value));
            Ok(UiActReply {
                route: "AXValue".into(),
                value,
            })
        }
        UiAction::Unknown => Err(Failure::unsupported("this host does not know that action")),
    }
}
