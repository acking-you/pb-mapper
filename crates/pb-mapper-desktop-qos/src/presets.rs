//! The quality presets, and what a preset gives at a video size: its frame
//! rate ceiling and its bits per frame, scaled by pixels.
use super::*;

/// A preset's fps and bits per frame (at 1080p).
pub(super) struct Preset {
    pub(super) min_fps: u32,
    pub(super) normal_fps: u32,
    pub(super) ceiling_fps: u32,
    pub(super) bpf_start: f64,
    pub(super) bpf_max: f64,
    pub(super) bpf_floor: f64,
    /// Where a receipt cut stops lowering bits per frame and lowers the pace
    /// instead, down to `min_fps`; only below that do bits per frame fall to
    /// `bpf_floor`. Quality keeps half its start, for sharpness.
    pub(super) cut_floor: f64,
}

pub(super) const QUALITY: Preset = Preset {
    min_fps: 8,
    normal_fps: 24,
    ceiling_fps: 30,
    bpf_start: 200_000.0,
    bpf_max: 400_000.0,
    bpf_floor: 50_000.0,
    cut_floor: 100_000.0,
};

pub(super) const BALANCED: Preset = Preset {
    min_fps: 10,
    normal_fps: 45,
    ceiling_fps: 60,
    bpf_start: 66_667.0,
    bpf_max: 133_333.0,
    bpf_floor: 16_667.0,
    cut_floor: 16_667.0,
};

pub(super) const SMOOTH: Preset = Preset {
    min_fps: 12,
    normal_fps: 50,
    ceiling_fps: 120,
    bpf_start: 50_000.0,
    bpf_max: 100_000.0,
    bpf_floor: 12_500.0,
    cut_floor: 12_500.0,
};

/// A preset's fps and bits per frame are each in order, floor to max, and a
/// receipt cut turns to the pace between its floor and its start.
pub(super) const fn ordered(p: &Preset) -> bool {
    p.min_fps <= p.normal_fps
        && p.normal_fps <= p.ceiling_fps
        && p.bpf_floor <= p.bpf_start
        && p.bpf_start <= p.bpf_max
        && p.bpf_floor <= p.cut_floor
        && p.cut_floor <= p.bpf_start
}

pub(super) fn preset(quality: QualityPreset) -> &'static Preset {
    match quality {
        QualityPreset::Quality => &QUALITY,
        QualityPreset::Balanced => &BALANCED,
        QualityPreset::Smooth => &SMOOTH,
    }
}

/// A preset's fps ceiling, before the viewer's `limits.max_fps`, which
/// replaces it when the viewer lists `fps_override`. The viewer's fps cap is
/// bounded by it too.
pub fn ceiling_fps(quality: QualityPreset) -> u32 {
    preset(quality).ceiling_fps
}

/// Bits per frame at `width` × `height` relative to 1080p.
pub(super) fn pixel_scale(width: u32, height: u32) -> f64 {
    (f64::from(width) * f64::from(height) / FULL_HD_PIXELS)
        .powf(PIXEL_SCALE_EXPONENT)
        .clamp(PIXEL_SCALE_MIN, PIXEL_SCALE_MAX)
}

/// The size the hardware encoder makes of a `width` × `height` display for a
/// viewer's bounds: fitted inside them, keeping its aspect ratio, never
/// upscaled, and even, as NV12 needs. A session's bits per frame start from it.
pub fn scaled_size(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    // Integer arithmetic avoids rounding beyond the renderer's bounds; at most
    // one source edge pixel is lost to rounding. A degenerate display a
    // backend reports must not divide by zero.
    let (width, height) = (width.max(1), height.max(1));
    let target_width = width.min(max_width);
    let target_height = height.min(max_height);
    let (width, height) = if u64::from(target_width) * u64::from(height)
        <= u64::from(target_height) * u64::from(width)
    {
        (
            target_width,
            (u64::from(height) * u64::from(target_width) / u64::from(width)) as u32,
        )
    } else {
        (
            (u64::from(width) * u64::from(target_height) / u64::from(height)) as u32,
            target_height,
        )
    };
    ((width & !1).max(2), (height & !1).max(2))
}
