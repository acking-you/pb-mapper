//! Windows from the window server's list, front to back; focusing through
//! accessibility; launching through `open`, as Finder does.

use super::{ax, cf};
use objc2_core_foundation::{CFArray, CFDictionary, CFRetained, CGRect};
use objc2_core_graphics::{
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
    kCGWindowBounds, kCGWindowLayer, kCGWindowName, kCGWindowNumber, kCGWindowOwnerName,
    kCGWindowOwnerPID,
};
use pb_mapper_computer_proto::{
    Failure, FocusRequest, LaunchReply, LaunchRequest, Rect, WindowInfo,
};
use std::process::Command;

/// `kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements`.
const ON_SCREEN: u32 = (1 << 0) | (1 << 4);

/// The on-screen windows of the normal layer, front to back; the first is
/// the focused one.
pub(super) fn windows(app: Option<&str>) -> Result<Vec<WindowInfo>, Failure> {
    let list = CGWindowListCopyWindowInfo(CGWindowListOption(ON_SCREEN), 0)
        .ok_or_else(|| Failure::failed("the window server listed no windows"))?;
    // SAFETY: the window list is an array of dictionaries.
    let list: CFRetained<CFArray<CFDictionary>> = unsafe { CFRetained::cast_unchecked(list) };
    let mut windows = Vec::new();
    for index in 0..list.len() {
        let Some(entry) = list.get(index) else {
            continue;
        };
        // SAFETY: Core Graphics' constant keys, alive for the process.
        let (number, layer, pid, owner, name, bounds) = unsafe {
            (
                kCGWindowNumber,
                kCGWindowLayer,
                kCGWindowOwnerPID,
                kCGWindowOwnerName,
                kCGWindowName,
                kCGWindowBounds,
            )
        };
        if cf::number(&entry, layer) != Some(0) {
            continue;
        }
        let (Some(id), Some(pid)) = (cf::number(&entry, number), cf::number(&entry, pid)) else {
            continue;
        };
        let app_name = cf::string(&entry, owner).unwrap_or_default();
        let mut rect = CGRect::default();
        let bounds = cf::value::<CFDictionary>(&entry, bounds);
        // SAFETY: a bounds dictionary of the window list and a rect to fill.
        if !unsafe { CGRectMakeWithDictionaryRepresentation(bounds.as_deref(), &mut rect) } {
            continue;
        }
        if rect.size.width < 2.0 || rect.size.height < 2.0 {
            continue;
        }
        let window = WindowInfo {
            id: id as u64,
            pid: pid as u32,
            process: executable(pid as libc::pid_t).unwrap_or_default(),
            app: app_name,
            title: cf::string(&entry, name).unwrap_or_default(),
            bounds: Rect::new(
                rect.origin.x,
                rect.origin.y,
                rect.size.width,
                rect.size.height,
            ),
            focused: false,
        };
        if app.is_none_or(|app| window.is_app(app)) {
            windows.push(window);
        }
    }
    let front = ax::frontmost_pid();
    if let Some(first) = windows
        .iter_mut()
        .find(|window| front.is_none_or(|pid| window.pid == pid))
    {
        first.focused = true;
    }
    Ok(windows)
}

/// The file name of process `pid`'s executable: `Calculator` for 计算器.
fn executable(pid: libc::pid_t) -> Option<String> {
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: a buffer of the size passed; the call writes at most that.
    let length = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let length = usize::try_from(length).ok().filter(|&length| length > 0)?;
    path.truncate(length);
    let path = String::from_utf8_lossy(&path).into_owned();
    std::path::Path::new(&path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

pub(super) fn window(id: u64) -> Result<WindowInfo, Failure> {
    windows(None)?
        .into_iter()
        .find(|window| window.id == id)
        .ok_or_else(|| Failure::not_found(format!("no on-screen window {id}")))
}

pub(super) fn focus(request: &FocusRequest) -> Result<(), Failure> {
    let target = match (request.window, request.pid, request.app.as_deref()) {
        (Some(id), _, _) => window(id)?,
        (None, Some(pid), _) => windows(None)?
            .into_iter()
            .find(|window| window.pid == pid)
            .ok_or_else(|| Failure::not_found(format!("process {pid} has no window on screen")))?,
        (None, None, Some(app)) => windows(Some(app))?
            .into_iter()
            .next()
            .ok_or_else(|| Failure::not_found(format!("no window of {app:?} on screen")))?,
        (None, None, None) => {
            return Err(Failure::invalid("focus needs a window, a pid or an app"));
        }
    };
    if ax::trusted() {
        return ax::raise(target.pid, request.window.map(|_| target.id));
    }
    // Without Accessibility, `open` still brings the app forward.
    run(Command::new("/usr/bin/open").args(["-a", &target.app]))
}

pub(super) fn launch(request: &LaunchRequest) -> Result<LaunchReply, Failure> {
    let trimmed = request.target.trim();
    // No shell expands `~` for `open`.
    let expanded = if trimmed.starts_with('~') {
        pb_mapper_computer_proto::resolve_path(trimmed, dirs::home_dir().as_deref())?
            .display()
            .to_string()
    } else {
        trimmed.to_string()
    };
    let target = expanded.as_str();
    let mut open = Command::new("/usr/bin/open");
    let path = std::path::Path::new(target);
    if path.is_absolute() && !path.exists() {
        return Err(Failure::not_found(format!("{target} does not exist")));
    }
    if target.contains("://") || path.is_absolute() {
        open.arg(target);
    } else if !target.contains(' ') && target.matches('.').count() >= 2 && !target.contains('/') {
        // A bundle id, such as com.apple.calculator.
        open.args(["-b", target]);
    } else {
        open.args(["-a", target]);
    }
    if !request.args.is_empty() {
        open.arg("--args").args(&request.args);
    }
    run(&mut open)?;
    Ok(LaunchReply { pid: None })
}

fn run(command: &mut Command) -> Result<(), Failure> {
    let output = command
        .output()
        .map_err(|e| Failure::failed(format!("cannot run open: {e}")))?;
    if output.status.success() {
        return Ok(());
    }
    // `open` says why only in words, in the system's language: they are
    // reported, never read.
    let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(Failure::failed(format!("open failed: {message}")))
}
