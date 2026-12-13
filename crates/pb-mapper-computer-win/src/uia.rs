//! UI Automation: a window's control view fetched in one cached round trip
//! (`BuildUpdatedCache` over the subtree), flattened for a model, and the
//! patterns that act on its elements. Elements stay referenced in snapshots,
//! as on macOS, so an action names exactly what the model saw.

use super::apps;
use pb_mapper_computer_proto::{
    DEFAULT_TREE_NODES, Failure, FailureKind, MAX_TREE_NODES, Rect, UiActReply, UiActRequest,
    UiAction, UiNode, UiTree, UiTreeRequest,
};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::{BSTR, Interface};

const KEPT: usize = 4;
const MAX_TEXT: usize = 200;
const DEADLINE: Duration = Duration::from_secs(8);
const DEFAULT_DEPTH: u32 = 40;

fn failure(error: windows::core::Error, what: &str) -> Failure {
    // UIA_E_ELEMENTNOTAVAILABLE and RPC_E_DISCONNECTED: the element is gone.
    let kind = match error.code().0 as u32 {
        0x8004_0201 | 0x8001_0108 => FailureKind::Stale,
        // UIA_E_ELEMENTNOTENABLED: not to be clicked or typed into instead.
        0x8004_0200 => FailureKind::InvalidRequest,
        0x8013_1505 => FailureKind::Timeout, // UIA_E_TIMEOUT
        _ => FailureKind::Failed,
    };
    Failure::new(kind, format!("{what}: {error}"))
}

/// A pattern the element lacks is an action it does not have
/// (`unsupported`, which the agent may click instead); a gone element or a
/// timeout stays what it is.
fn no_pattern(error: windows::core::Error, what: &str) -> Failure {
    let failure = failure(error, what);
    if failure.kind == FailureKind::Failed {
        Failure::unsupported(failure.message)
    } else {
        failure
    }
}

pub(super) struct Uia {
    automation: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    next: u32,
    kept: VecDeque<(u32, Vec<IUIAutomationElement>)>,
}

const PATTERNS: [UIA_PATTERN_ID; 8] = [
    UIA_InvokePatternId,
    UIA_TogglePatternId,
    UIA_SelectionItemPatternId,
    UIA_ExpandCollapsePatternId,
    UIA_ValuePatternId,
    UIA_ScrollItemPatternId,
    UIA_RangeValuePatternId,
    UIA_LegacyIAccessiblePatternId,
];

impl Uia {
    pub(super) fn clear(&mut self) {
        self.kept.clear();
    }

    pub fn new() -> Result<Self, Failure> {
        let unavailable = |e| failure(e, "UI Automation is unavailable");
        // SAFETY: COM was initialised on this thread by `enter_gui_thread`;
        // every object made here stays on it.
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                    .map_err(unavailable)?;
            // A hung app costs seconds, not the default minutes.
            if let Ok(timed) = automation.cast::<IUIAutomation2>() {
                let _ = timed.SetConnectionTimeout(2_000);
                let _ = timed.SetTransactionTimeout(6_000);
            }
            let cache = automation.CreateCacheRequest().map_err(unavailable)?;
            for property in [
                UIA_ControlTypePropertyId,
                UIA_NamePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_HasKeyboardFocusPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_ValueValuePropertyId,
                UIA_LocalizedControlTypePropertyId,
            ] {
                cache.AddProperty(property).map_err(unavailable)?;
            }
            for pattern in PATTERNS {
                cache.AddPattern(pattern).map_err(unavailable)?;
            }
            cache.SetTreeScope(TreeScope_Subtree).map_err(unavailable)?;
            cache
                .SetTreeFilter(&automation.ControlViewCondition().map_err(unavailable)?)
                .map_err(unavailable)?;
            Ok(Self {
                automation,
                cache,
                next: 0,
                kept: VecDeque::new(),
            })
        }
    }

    pub fn tree(&mut self, request: &UiTreeRequest) -> Result<UiTree, Failure> {
        let windows = apps::windows(None).unwrap_or_default();
        let target = match (request.window, request.pid, request.app.as_deref()) {
            (Some(id), _, _) => windows.iter().find(|window| window.id == id).cloned(),
            (None, Some(pid), _) => windows.iter().find(|window| window.pid == pid).cloned(),
            (None, None, Some(app)) => {
                let lowered = app.to_lowercase();
                windows
                    .iter()
                    .find(|window| {
                        window.is_app(app) || window.title.to_lowercase().contains(&lowered)
                    })
                    .cloned()
            }
            (None, None, None) => windows.iter().find(|window| window.focused).cloned(),
        };
        let handle = match (&target, request.window) {
            (Some(window), _) => apps::handle(window.id),
            (None, Some(id)) => apps::handle(id),
            // SAFETY: a plain read.
            (None, None) if request.pid.is_none() && request.app.is_none() => unsafe {
                GetForegroundWindow()
            },
            (None, None) => return Err(Failure::not_found("no such window")),
        };
        // SAFETY: COM calls on this thread's objects with a window handle.
        let root = unsafe {
            self.automation
                .ElementFromHandle(handle)
                .and_then(|element| element.BuildUpdatedCache(&self.cache))
        }
        .map_err(|e| failure(e, "reading the window's tree"))?;

        self.next = self.next.wrapping_add(1);
        let snapshot = self.next;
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
        let started = Instant::now();
        let mut nodes = Vec::new();
        let mut elements = Vec::new();
        let mut truncated = false;
        let mut stack = vec![(root, 0usize)];
        while let Some((element, depth)) = stack.pop() {
            if started.elapsed() > DEADLINE {
                truncated = true;
                break;
            }
            let read = read(&element);
            let wrapper = matches!(read.control, 50025 | 50026 | 50033)
                && read.name.is_empty()
                && read.actions.is_empty();
            let interesting = !wrapper
                && (!read.name.is_empty() || read.value.is_some() || !read.actions.is_empty());
            let child_depth = if wrapper { depth } else { depth + 1 };
            if child_depth <= max_depth {
                // SAFETY: the cached children of a cached element.
                if let Ok(children) = unsafe { element.GetCachedChildren() } {
                    // SAFETY: reads of a cached array.
                    let count = unsafe { children.Length() }.unwrap_or(0);
                    for index in (0..count).rev() {
                        // SAFETY: as above, within its length.
                        if let Ok(child) = unsafe { children.GetElement(index) } {
                            stack.push((child, child_depth));
                        }
                    }
                }
            }
            if !interesting || read.offscreen {
                continue;
            }
            let role = role(read.control, &read.localized);
            if let Some(query) = &query {
                let hay = format!(
                    "{role} {} {}",
                    read.name,
                    read.value.as_deref().unwrap_or_default()
                )
                .to_lowercase();
                if !hay.contains(query.as_str()) {
                    continue;
                }
            }
            if nodes.len() == max_nodes {
                truncated = true;
                break;
            }
            nodes.push(UiNode {
                id: format!("s{snapshot}:{}", elements.len()),
                depth: depth.min(u16::MAX as usize) as u16,
                role,
                name: read.name,
                value: read.value,
                bounds: read.bounds,
                enabled: read.enabled,
                focused: read.focused,
                actions: read.actions,
            });
            elements.push(element);
        }
        self.kept.push_back((snapshot, elements));
        while self.kept.len() > KEPT {
            self.kept.pop_front();
        }
        Ok(UiTree {
            snapshot,
            window: target,
            nodes,
            truncated,
        })
    }

    fn resolve(&self, id: &str) -> Result<&IUIAutomationElement, Failure> {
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
        self.kept
            .iter()
            .find(|(kept, _)| *kept == snapshot)
            .and_then(|(_, elements)| elements.get(index))
            .ok_or_else(|| {
                Failure::new(
                    FailureKind::Stale,
                    format!("{id} is from a tree that is gone; read the tree again"),
                )
            })
    }

    pub fn act(&mut self, request: &UiActRequest) -> Result<UiActReply, Failure> {
        let element = self.resolve(&request.element)?;
        let done = |route: &str| {
            Ok(UiActReply {
                route: route.into(),
                value: None,
            })
        };
        // SAFETY: COM calls on an element this thread holds.
        unsafe {
            let pattern = |id| element.GetCurrentPattern(id).is_ok();
            match request.action {
                UiAction::Press => {
                    if let Ok(invoke) = element
                        .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    {
                        invoke.Invoke().map_err(|e| failure(e, "invoking"))?;
                        return done("invoke");
                    }
                    if let Ok(toggle) = element
                        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    {
                        toggle.Toggle().map_err(|e| failure(e, "toggling"))?;
                        return done("toggle");
                    }
                    if let Ok(item) = element
                        .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                            UIA_SelectionItemPatternId,
                        )
                    {
                        item.Select().map_err(|e| failure(e, "selecting"))?;
                        return done("select");
                    }
                    if let Ok(expand) = element
                        .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                            UIA_ExpandCollapsePatternId,
                        )
                    {
                        let state = expand
                            .CurrentExpandCollapseState()
                            .map_err(|e| failure(e, "expanding"))?;
                        if state == ExpandCollapseState_Expanded {
                            expand.Collapse().map_err(|e| failure(e, "collapsing"))?;
                        } else {
                            expand.Expand().map_err(|e| failure(e, "expanding"))?;
                        }
                        return done("expand_collapse");
                    }
                    if let Ok(legacy) = element
                        .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                            UIA_LegacyIAccessiblePatternId,
                        )
                    {
                        legacy
                            .DoDefaultAction()
                            .map_err(|e| failure(e, "the default action"))?;
                        return done("default_action");
                    }
                    Err(Failure::unsupported(
                        "the element has no pattern that presses it; click its bounds",
                    ))
                }
                UiAction::Toggle => {
                    let toggle = element
                        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        .map_err(|e| no_pattern(e, "the element does not toggle"))?;
                    toggle.Toggle().map_err(|e| failure(e, "toggling"))?;
                    done("toggle")
                }
                UiAction::Select => {
                    let item = element
                        .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                            UIA_SelectionItemPatternId,
                        )
                        .map_err(|e| no_pattern(e, "the element is not selectable"))?;
                    item.Select().map_err(|e| failure(e, "selecting"))?;
                    done("select")
                }
                UiAction::Expand | UiAction::Collapse => {
                    let expand = element
                        .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                            UIA_ExpandCollapsePatternId,
                        )
                        .map_err(|e| no_pattern(e, "the element does not expand"))?;
                    if request.action == UiAction::Expand {
                        expand.Expand()
                    } else {
                        expand.Collapse()
                    }
                    .map_err(|e| failure(e, "expanding"))?;
                    done("expand_collapse")
                }
                UiAction::ScrollIntoView => {
                    let item = element
                        .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(
                            UIA_ScrollItemPatternId,
                        )
                        .map_err(|e| no_pattern(e, "the element does not scroll into view"))?;
                    item.ScrollIntoView().map_err(|e| failure(e, "scrolling"))?;
                    done("scroll_item")
                }
                UiAction::Focus | UiAction::Raise => {
                    element.SetFocus().map_err(|e| failure(e, "focusing"))?;
                    done("set_focus")
                }
                UiAction::SetValue => {
                    let text = request
                        .value
                        .as_deref()
                        .ok_or_else(|| Failure::invalid("set_value needs a value"))?;
                    let value = element
                        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        .map_err(|e| no_pattern(e, "the element takes no value"))?;
                    value
                        .SetValue(&BSTR::from(text))
                        .map_err(|e| failure(e, "setting the value"))?;
                    let read = value.CurrentValue().ok().map(|value| value.to_string());
                    Ok(UiActReply {
                        route: "value".into(),
                        value: read,
                    })
                }
                UiAction::Increment | UiAction::Decrement => {
                    let range = element
                        .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(
                            UIA_RangeValuePatternId,
                        )
                        .map_err(|e| no_pattern(e, "the element has no range"))?;
                    let step = range.CurrentSmallChange().unwrap_or(1.0);
                    let now = range
                        .CurrentValue()
                        .map_err(|e| failure(e, "reading the value"))?;
                    let next = if request.action == UiAction::Increment {
                        now + step
                    } else {
                        now - step
                    };
                    range
                        .SetValue(next)
                        .map_err(|e| failure(e, "setting the value"))?;
                    Ok(UiActReply {
                        route: "range_value".into(),
                        value: Some(next.to_string()),
                    })
                }
                UiAction::ShowMenu | UiAction::Confirm | UiAction::Cancel | UiAction::Unknown => {
                    let _ = pattern;
                    Err(Failure::unsupported(
                        "UI Automation has no such action; right-click or press a key instead",
                    ))
                }
            }
        }
    }
}

struct Read {
    control: i32,
    localized: String,
    name: String,
    value: Option<String>,
    bounds: Option<Rect>,
    enabled: bool,
    focused: bool,
    offscreen: bool,
    actions: Vec<UiAction>,
}

fn clipped(text: String) -> String {
    let text = text.trim();
    match text.char_indices().nth(MAX_TEXT) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

fn read(element: &IUIAutomationElement) -> Read {
    // SAFETY: cached reads of an element this thread holds.
    unsafe {
        let control = element.CachedControlType().map(|id| id.0).unwrap_or(0);
        let name = element
            .CachedName()
            .map(|name| clipped(name.to_string()))
            .unwrap_or_default();
        let has = |id| element.GetCachedPattern(id).is_ok();
        let value = element
            .GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .and_then(|value| value.CachedValue())
            .ok()
            .map(|value| clipped(value.to_string()))
            .filter(|value| !value.is_empty() && *value != name);
        let bounds = element.CachedBoundingRectangle().ok().and_then(|rect| {
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            (width > 0 && height > 0).then(|| {
                Rect::new(
                    f64::from(rect.left),
                    f64::from(rect.top),
                    f64::from(width),
                    f64::from(height),
                )
            })
        });
        let mut actions = Vec::new();
        if has(UIA_InvokePatternId) {
            actions.push(UiAction::Press);
        }
        if has(UIA_TogglePatternId) {
            actions.push(UiAction::Toggle);
        }
        if has(UIA_SelectionItemPatternId) {
            actions.push(UiAction::Select);
        }
        if has(UIA_ExpandCollapsePatternId) {
            actions.extend([UiAction::Expand, UiAction::Collapse]);
        }
        if has(UIA_ValuePatternId) && matches!(control, 50003 | 50004) {
            actions.push(UiAction::SetValue);
        }
        if has(UIA_RangeValuePatternId) {
            actions.extend([UiAction::Increment, UiAction::Decrement]);
        }
        if actions.is_empty()
            && has(UIA_LegacyIAccessiblePatternId)
            && matches!(
                control,
                50000 | 50005 | 50007 | 50011 | 50019 | 50024 | 50031
            )
        {
            actions.push(UiAction::Press);
        }
        Read {
            control,
            localized: element
                .CachedLocalizedControlType()
                .map(|t| t.to_string())
                .unwrap_or_default(),
            name,
            value,
            bounds,
            enabled: element
                .CachedIsEnabled()
                .map(|b| b.as_bool())
                .unwrap_or(true),
            focused: element
                .CachedHasKeyboardFocus()
                .map(|b| b.as_bool())
                .unwrap_or(false),
            offscreen: element
                .CachedIsOffscreen()
                .map(|b| b.as_bool())
                .unwrap_or(false),
            actions,
        }
    }
}

/// A role every OS shares, where one fits.
fn role(control: i32, localized: &str) -> String {
    match control {
        50000 => "button",
        50001 => "calendar",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "text_field",
        50005 => "link",
        50006 => "image",
        50007 => "list_item",
        50008 => "list",
        50009 => "menu",
        50010 => "menu_bar",
        50011 => "menu_item",
        50012 => "progress",
        50013 => "radio",
        50014 => "scroll_bar",
        50015 => "slider",
        50016 => "stepper",
        50017 => "status_bar",
        50018 => "tab_list",
        50019 => "tab",
        50020 => "text",
        50021 => "toolbar",
        50022 => "tooltip",
        50023 => "tree",
        50024 => "tree_item",
        50026 => "group",
        50028 => "table",
        50029 => "row",
        50030 => "document",
        50031 => "split_button",
        50032 => "window",
        50033 => "pane",
        50034 => "header",
        50035 => "header_item",
        50036 => "table",
        50037 => "title_bar",
        50038 => "separator",
        _ if !localized.is_empty() => return localized.to_lowercase().replace(' ', "_"),
        _ => "custom",
    }
    .into()
}
