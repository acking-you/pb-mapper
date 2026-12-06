//! Displays, in global points, and the session's lock state.

use super::cf;
use objc2_core_foundation::CFString;
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGGetActiveDisplayList,
    CGMainDisplayID, CGSessionCopyCurrentDictionary,
};
use pb_mapper_computer_proto::{DisplayInfo, Rect};

const MAX_DISPLAYS: usize = 16;

pub(super) fn displays() -> Vec<DisplayInfo> {
    let mut ids = [0u32; MAX_DISPLAYS];
    let mut count = 0u32;
    // SAFETY: a buffer of `MAX_DISPLAYS` ids and where to write the count.
    let error =
        unsafe { CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut count) };
    if error.0 != 0 {
        return Vec::new();
    }
    let main = CGMainDisplayID();
    ids.iter()
        .take(count as usize)
        .map(|&id| {
            let bounds = CGDisplayBounds(id);
            let scale = CGDisplayCopyDisplayMode(id)
                .map(|mode| {
                    let pixels = CGDisplayMode::pixel_width(Some(&mode)) as f64;
                    let points = CGDisplayMode::width(Some(&mode)) as f64;
                    pixels / points
                })
                .filter(|scale| scale.is_finite() && *scale > 0.0)
                .unwrap_or(1.0);
            DisplayInfo {
                id,
                name: if id == main {
                    "main".into()
                } else {
                    format!("display {id}")
                },
                bounds: Rect::new(
                    bounds.origin.x,
                    bounds.origin.y,
                    bounds.size.width,
                    bounds.size.height,
                ),
                scale,
                primary: id == main,
            }
        })
        .collect()
}

/// Whether the screen is locked, or this login is not on the console.
pub(super) fn locked() -> bool {
    let Some(session) = CGSessionCopyCurrentDictionary() else {
        // No window server session at all: nothing on screen is ours.
        return true;
    };
    let flag = |key: &'static str| {
        cf::value::<objc2_core_foundation::CFBoolean>(&session, &CFString::from_static_str(key))
            .is_some_and(|value| value.as_bool())
    };
    flag("CGSSessionScreenIsLocked") || !flag("kCGSSessionOnConsoleKey")
}

pub(super) fn os_version() -> String {
    // `sw_vers` is the one place macOS spells its marketing version.
    std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default()
}
