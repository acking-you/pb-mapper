//! Which of a Mac display's modes a viewer is offered. macOS lists one
//! pixel size several times: a HiDPI mode (two pixels a point) and its
//! low-resolution twin (one), each at several refresh rates. A viewer picks
//! by pixel size, so each size is offered once, at the scale the owner uses
//! now where the display has it, else at the lower scale (more desktop for
//! the same picture); the scale is kept, so the owner's own mode is found
//! again exactly.

use pb_mapper_desktop_platform::modes::{Mode, Setting};

/// No mode is offered below this.
const MIN_SIZE: (u32, u32) = (800, 600);
/// The most modes offered.
const MAX_MODES: usize = 64;

/// One mode as `CGDisplayCopyAllDisplayModes` lists it, turned like the
/// display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Raw {
    pub pixels: (u32, u32),
    pub points: (u32, u32),
    /// Rounded; 0 for a panel that reports none.
    pub hz: u32,
    /// For the desktop, not only a game or a mirror.
    pub usable: bool,
}

impl Raw {
    /// Pixels per point: 1 or 2.
    pub(crate) fn scale(&self) -> u32 {
        match self.points.0 {
            0 => 1,
            points => (self.pixels.0 / points).max(1),
        }
    }
    pub(crate) fn size(&self) -> Mode {
        Mode {
            width: self.pixels.0,
            height: self.pixels.1,
        }
    }
    pub(crate) fn setting(&self) -> Setting {
        Setting {
            width: self.pixels.0,
            height: self.pixels.1,
            hz: self.hz,
            bpp: 0,
            scale: self.scale(),
        }
    }
    /// The mode `setting` was made from.
    pub(crate) fn is(&self, setting: &Setting) -> bool {
        self.pixels == (setting.width, setting.height)
            && self.hz == setting.hz
            && self.scale() == setting.scale
    }
    /// Whether this mode, of the same pixel size, suits a display showing
    /// `current` better than `other`: its scale, else the lower scale; its
    /// refresh rate, else the faster.
    fn better(&self, other: &Self, current: &Self) -> bool {
        let rank = |mode: &Self| {
            (
                mode.scale() == current.scale(),
                std::cmp::Reverse(mode.scale()),
                mode.hz == current.hz,
                speed(mode.hz),
            )
        };
        rank(self) > rank(other)
    }
}

/// How fast a rate is, to choose between them: 0, which a display lists
/// beside fixed rates for its variable mode (ProMotion, up to 120 Hz), is
/// the fastest.
fn speed(hz: u32) -> u32 {
    if hz == 0 { u32::MAX } else { hz }
}

/// What a viewer is offered of `all`, a display showing `current`: usable
/// modes of at least 800x600 pixels, one per pixel size, largest first, at
/// most 64.
pub(crate) fn offered(all: &[Raw], current: &Raw) -> Vec<Raw> {
    let mut kept: Vec<Raw> = Vec::new();
    let usable = all
        .iter()
        .filter(|mode| mode.usable && mode.pixels.0 >= MIN_SIZE.0 && mode.pixels.1 >= MIN_SIZE.1);
    for mode in usable {
        match kept.iter_mut().find(|kept| kept.pixels == mode.pixels) {
            Some(kept) if mode.better(kept, current) => *kept = *mode,
            Some(_) => {}
            None => kept.push(*mode),
        }
    }
    let area = |mode: &Raw| u64::from(mode.pixels.0) * u64::from(mode.pixels.1);
    kept.sort_by(|a, b| area(b).cmp(&area(a)).then(b.pixels.0.cmp(&a.pixels.0)));
    kept.truncate(MAX_MODES);
    kept
}

/// The usable listed mode `setting` names, at its rate where the display
/// still has it, else at the fastest. A mode not for the desktop (stretched,
/// interlaced, for mirroring) is never set, even where it is listed first
/// at the same size, scale and rate.
pub(crate) fn find(all: &[Raw], setting: &Setting) -> Option<Raw> {
    let usable = || all.iter().filter(|mode| mode.usable);
    usable()
        .find(|mode| mode.is(setting))
        .or_else(|| {
            usable()
                .filter(|mode| {
                    mode.pixels == (setting.width, setting.height) && mode.scale() == setting.scale
                })
                .max_by_key(|mode| speed(mode.hz))
        })
        .copied()
}
