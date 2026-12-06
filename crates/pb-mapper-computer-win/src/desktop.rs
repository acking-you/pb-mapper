//! The GUI thread's setup, the input desktop's name, and the displays.

use pb_mapper_computer_proto::{DisplayInfo, Failure, FailureKind, Rect};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};

/// Per-monitor DPI awareness, so every coordinate on this thread is a
/// physical pixel, and a multithreaded apartment for UI Automation.
pub(super) fn enter_gui_thread() {
    // SAFETY: thread-local settings of the GUI thread, which keeps them for
    // its life.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn secure_desktop() -> Failure {
    Failure::new(
        FailureKind::SecureDesktop,
        "UAC, the lock screen or another session owns the screen; the remote desktop's helper reaches it",
    )
}

/// `Ok` while the ordinary desktop takes input, as a user process sees it.
pub(super) fn ordinary() -> Result<(), Failure> {
    // SAFETY: a read-only handle to the input desktop, closed below.
    let desktop = unsafe { OpenInputDesktop(Default::default(), false, DESKTOP_READOBJECTS) }
        .map_err(|_| secure_desktop())?;
    let mut name = [0u16; 256];
    // SAFETY: the open desktop handle and a buffer of its size.
    let read = unsafe {
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            None,
        )
    };
    // SAFETY: closed once.
    unsafe {
        let _ = CloseDesktop(desktop);
    }
    read.map_err(|_| secure_desktop())?;
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    if String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("default") {
        Ok(())
    } else {
        Err(secure_desktop())
    }
}

pub(super) fn displays() -> Vec<DisplayInfo> {
    let Ok(monitors) = xcap::Monitor::all() else {
        return Vec::new();
    };
    monitors
        .iter()
        .filter_map(|monitor| {
            Some(DisplayInfo {
                id: monitor.id().ok()?,
                name: monitor
                    .friendly_name()
                    .or_else(|_| monitor.name())
                    .unwrap_or_default(),
                bounds: Rect::new(
                    f64::from(monitor.x().ok()?),
                    f64::from(monitor.y().ok()?),
                    f64::from(monitor.width().ok()?),
                    f64::from(monitor.height().ok()?),
                ),
                // Screen space is physical pixels already.
                scale: 1.0,
                primary: monitor.is_primary().unwrap_or(false),
            })
        })
        .collect()
}

pub(super) fn os_version() -> String {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "ver"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default()
}
