//! Top-level windows, front to back, as Alt+Tab lists them; focusing past
//! the foreground lock; launching through the shell, as Explorer does.

use pb_mapper_computer_proto::{
    Failure, FailureKind, FocusRequest, LaunchReply, LaunchRequest, Rect, WindowInfo,
};
use std::ffi::c_void;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::System::Threading::{
    GetProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOWNORMAL,
    SetForegroundWindow, ShowWindow, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
    // SAFETY: `list` is the vector `windows` passed, alive for the call.
    let list = unsafe { &mut *(list.0 as *mut Vec<HWND>) };
    list.push(window);
    BOOL(1)
}

pub(super) fn handle(id: u64) -> HWND {
    HWND(id as usize as *mut c_void)
}

fn title(window: HWND) -> String {
    // SAFETY: a window handle and a buffer of the length asked for.
    unsafe {
        let length = GetWindowTextLengthW(window);
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let read = GetWindowTextW(window, &mut buffer);
        String::from_utf16_lossy(&buffer[..read.max(0) as usize])
    }
}

fn process_name(pid: u32) -> String {
    // SAFETY: a limited query handle, closed below, and a buffer of its size.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let named = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        if named.is_err() {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        std::path::Path::new(&path)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or(path)
    }
}

fn bounds(window: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    // SAFETY: a window handle and a RECT of the attribute's size.
    let framed = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            std::ptr::from_mut(&mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    };
    // SAFETY: as above.
    if framed.is_err() && unsafe { GetWindowRect(window, &mut rect) }.is_err() {
        return None;
    }
    Some(Rect::new(
        f64::from(rect.left),
        f64::from(rect.top),
        f64::from(rect.right - rect.left),
        f64::from(rect.bottom - rect.top),
    ))
}

fn listed(window: HWND) -> bool {
    // SAFETY: reads of a window's state.
    unsafe {
        if !IsWindowVisible(window).as_bool() {
            return false;
        }
        if GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid()) {
            return false;
        }
        if GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return false;
        }
        let mut cloaked = 0u32;
        let read = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            std::ptr::from_mut(&mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        read.is_err() || cloaked == 0
    }
}

pub(super) fn windows(app: Option<&str>) -> Result<Vec<WindowInfo>, Failure> {
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    unsafe {
        EnumWindows(
            Some(collect),
            LPARAM(std::ptr::from_mut(&mut handles) as isize),
        )
    }
    .map_err(|e| Failure::failed(format!("cannot list the windows: {e}")))?;
    // SAFETY: a plain read.
    let foreground = unsafe { GetForegroundWindow() };
    let wanted = app.map(str::to_lowercase);
    let mut windows = Vec::new();
    for window in handles {
        if !listed(window) {
            continue;
        }
        let title = title(window);
        if title.is_empty() {
            continue;
        }
        let mut pid = 0u32;
        // SAFETY: a window handle and where to put its pid.
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        let app_name = process_name(pid);
        if let Some(wanted) = &wanted
            && !app_name.to_lowercase().contains(wanted.as_str())
            && !title.to_lowercase().contains(wanted.as_str())
        {
            continue;
        }
        let Some(bounds) = bounds(window) else {
            continue;
        };
        windows.push(WindowInfo {
            id: window.0 as usize as u64,
            pid,
            // The executable is the name Windows lists apps by.
            process: app_name.clone(),
            app: app_name,
            title,
            bounds,
            focused: window == foreground,
        });
    }
    Ok(windows)
}

pub(super) fn window(id: u64) -> Result<WindowInfo, Failure> {
    windows(None)?
        .into_iter()
        .find(|window| window.id == id)
        .ok_or_else(|| Failure::not_found(format!("no window {id}")))
}

pub(super) fn focus(request: &FocusRequest) -> Result<(), Failure> {
    let target = match (request.window, request.pid, request.app.as_deref()) {
        (Some(id), _, _) => window(id)?,
        (None, Some(pid), _) => windows(None)?
            .into_iter()
            .find(|window| window.pid == pid)
            .ok_or_else(|| Failure::not_found(format!("process {pid} has no window")))?,
        (None, None, Some(app)) => windows(Some(app))?
            .into_iter()
            .next()
            .ok_or_else(|| Failure::not_found(format!("no window of {app:?}")))?,
        (None, None, None) => {
            return Err(Failure::invalid("focus needs a window, a pid or an app"));
        }
    };
    let window = handle(target.id);
    // SAFETY: calls on a window handle that was just listed.
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
    }
    // The foreground lock lets a process that just took keyboard input
    // change the foreground: tap Alt first.
    super::input::chord(pb_mapper_computer_proto::Chord {
        modifiers: pb_mapper_computer_proto::Modifiers {
            alt: true,
            ..Default::default()
        },
        key: None,
    })?;
    // SAFETY: as above.
    unsafe {
        let _ = SetForegroundWindow(window);
        let _ = BringWindowToTop(window);
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    // SAFETY: a plain read.
    if unsafe { GetForegroundWindow() } == window {
        Ok(())
    } else {
        Err(Failure::new(
            FailureKind::Failed,
            "Windows refused to bring the window forward; click it instead",
        ))
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `arg` as the C runtime and `CommandLineToArgvW` read it back: quoted
/// when it has blanks or quotes, a quote escaped, and the backslashes before
/// a quote, the closing one too, doubled.
fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return arg.to_string();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(c);
                backslashes = 0;
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

pub(super) fn launch(request: &LaunchRequest) -> Result<LaunchReply, Failure> {
    let trimmed = request.target.trim();
    let file = if trimmed.starts_with('~') {
        wide(
            &pb_mapper_computer_proto::resolve_path(trimmed, dirs::home_dir().as_deref())?
                .display()
                .to_string(),
        )
    } else {
        wide(trimmed)
    };
    let parameters = request
        .args
        .iter()
        .map(|arg| quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let parameters = wide(&parameters);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: if request.args.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(parameters.as_ptr())
        },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call, which fills `info`.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| {
        Failure::new(
            FailureKind::NotFound,
            format!("Windows cannot open {:?}: {e}", request.target),
        )
    })?;
    let pid = if info.hProcess.is_invalid() {
        None
    } else {
        // SAFETY: the process handle the call returned, closed once.
        unsafe {
            let pid = GetProcessId(info.hProcess);
            let _ = CloseHandle(info.hProcess);
            (pid != 0).then_some(pid)
        }
    };
    Ok(LaunchReply { pid })
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn arguments_reach_the_program_unchanged() {
        assert_eq!(quote("plain"), "plain");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote(r"C:\Program Files\"), r#""C:\Program Files\\""#);
        assert_eq!(quote(r"a\b c"), r#""a\b c""#);
        assert_eq!(quote(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote(r#"a\"b"#), r#""a\\\"b""#);
    }
}
