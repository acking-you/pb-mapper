//! A host display's modes as the protocol carries them: what a viewer may
//! ask the host to switch its display to, and the bounds every list keeps.

use serde::{Deserialize, Serialize};

/// The most modes a list carries.
pub const MAX_MODES: usize = 64;
/// The largest width or height of a mode, and so of a display or a picture
/// the viewer accepts.
pub const MAX_SIDE: u32 = 32_768;

/// A display mode's size, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
}
impl Mode {
    /// Both sides within `1..=MAX_SIDE`.
    pub fn valid(self) -> bool {
        (1..=MAX_SIDE).contains(&self.width) && (1..=MAX_SIDE).contains(&self.height)
    }
}

/// A display's modes as the host offers them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeList {
    pub current: Mode,
    /// The mode before this host changed it; equal to `current` when unchanged.
    pub original: Mode,
    /// Physical pixels, deduplicated by size, largest first, at most 64.
    pub supported: Vec<Mode>,
}
impl ModeList {
    /// The supported mode that best fits a viewer's display of `local`
    /// size: that size itself, else the largest mode inside it whose aspect
    /// ratio is within 2 % of its own, else none.
    pub fn fit_local(&self, local: Mode) -> Option<Mode> {
        if !local.valid() {
            return None;
        }
        if self.supported.contains(&local) {
            return Some(local);
        }
        let area = |mode: &Mode| u64::from(mode.width) * u64::from(mode.height);
        // |w/h - lw/lh| <= 2 % of lw/lh, without division.
        let near = |mode: &Mode| {
            let (w, h) = (u64::from(mode.width), u64::from(mode.height));
            let (lw, lh) = (u64::from(local.width), u64::from(local.height));
            50 * (w * lh).abs_diff(h * lw) <= h * lw
        };
        self.supported
            .iter()
            .filter(|mode| mode.width <= local.width && mode.height <= local.height && near(mode))
            .max_by_key(|mode| (area(mode), mode.width))
            .copied()
    }
    /// The host changed the display, and has not put it back.
    pub fn changed(&self) -> bool {
        self.current != self.original
    }
    /// At most 64 modes, every size in 1..=32768, `current` and `original`
    /// included.
    pub fn valid(&self) -> bool {
        self.supported.len() <= MAX_MODES
            && self.current.valid()
            && self.original.valid()
            && self.supported.iter().all(|mode| mode.valid())
    }
}

/// What a viewer asks the host's display to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeTarget {
    /// The mode the display had before this host changed it.
    Original,
    /// The supported mode that best fits the viewer's own display.
    FitLocal(Mode),
    /// This supported mode.
    Size(Mode),
}

/// Why a mode change was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DisplayModeError {
    /// The host offers no display modes.
    NotOffered,
    /// The viewer does not control the host.
    NotControlling,
    /// No supported mode fits the viewer's display.
    NoFit,
    /// The host does not list that mode.
    NotListed,
    /// The session has ended.
    Closed,
}
impl std::fmt::Display for DisplayModeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotOffered => "the host offers no display modes",
            Self::NotControlling => "this viewer does not control the host",
            Self::NoFit => "no mode of the host's display fits that size",
            Self::NotListed => "the host does not list that mode",
            Self::Closed => "the session has ended",
        })
    }
}
impl std::error::Error for DisplayModeError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32) -> Mode {
        Mode { width, height }
    }

    #[test]
    fn a_mode_list_is_valid_only_within_its_bounds() {
        let list = ModeList {
            current: mode(2560, 1440),
            original: mode(2560, 1440),
            supported: vec![mode(2560, 1440), mode(1920, 1080)],
        };
        assert!(list.valid());
        let too_many = ModeList {
            supported: vec![mode(800, 600); MAX_MODES + 1],
            ..list.clone()
        };
        let empty_side = ModeList {
            current: mode(0, 1440),
            ..list.clone()
        };
        let too_wide = ModeList {
            supported: vec![mode(MAX_SIDE + 1, 1440)],
            ..list
        };
        assert!(!too_many.valid() && !empty_side.valid() && !too_wide.valid());
    }

    /// Exact where offered, else the largest inside the local display within
    /// 2 % of its shape, else nothing.
    #[test]
    fn fit_local_takes_the_exact_size_then_the_nearest_shape_then_none() {
        let list = ModeList {
            current: mode(2560, 1440),
            original: mode(2560, 1440),
            supported: vec![
                mode(2560, 1440),
                mode(1920, 1200),
                mode(1920, 1080),
                mode(1280, 720),
                mode(1024, 768),
            ],
        };
        assert_eq!(list.fit_local(mode(1920, 1080)), Some(mode(1920, 1080)));
        // 2048x1152 is 16:9: 1920x1200 is too tall a shape, and 1920x1080
        // the largest 16:9 inside it.
        assert_eq!(list.fit_local(mode(2048, 1152)), Some(mode(1920, 1080)));
        assert_eq!(list.fit_local(mode(1000, 1000)), None);
    }
}
