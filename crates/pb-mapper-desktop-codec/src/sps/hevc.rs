//! H.265's SPS, read through the profile, tier and level as far as its
//! conformance window, and written back with another window.
use super::*;

/// `general_profile_space` through `general_level_idc` (H.265 7.3.3): the
/// space, tier and profile, 32 compatibility flags, four source flags, 43
/// constraint bits and one more, and the level.
pub(super) const GENERAL_PROFILE_TIER_LEVEL_BITS: usize = 2 + 1 + 5 + 32 + 4 + 43 + 1 + 8;

/// A sub-layer's profile when present: as the general one, without a level.
pub(super) const SUB_LAYER_PROFILE_BITS: usize = 2 + 1 + 5 + 32 + 4 + 43 + 1;

/// A sub-layer's level when present.
pub(super) const SUB_LAYER_LEVEL_BITS: usize = 8;

/// The sub-layers `profile_tier_level` keeps two reserved bits for in all.
pub(super) const SUB_LAYER_PLACES: usize = 8;

/// An H.265 SPS (`seq_parameter_set_rbsp`, H.265 7.3.2.2.1), read as far as
/// its conformance window: the bits before it as they were written, with
/// the chroma format and picture size read from them, the window, and the
/// bits after it up to its `rbsp_trailing_bits` as they were written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HevcSps {
    /// From `sps_video_parameter_set_id` through
    /// `pic_height_in_luma_samples`.
    pub(super) head: Bits,
    /// Read from `head`, which writes it.
    pub(super) chroma_format_idc: u32,
    /// `pic_width_in_luma_samples` and `pic_height_in_luma_samples`, read
    /// from `head`, which writes them.
    pub(super) coded: (u32, u32),
    /// `conf_win_left_offset`, right, top and bottom, in chroma samples.
    pub(super) window: Option<[u32; 4]>,
    /// From `bit_depth_luma_minus8` to the stop bit: the VUI and extensions
    /// among it.
    pub(super) tail: Bits,
}

impl HevcSps {
    /// Parse an SPS NAL unit, its two header bytes included. A zero byte
    /// after its trailing bits, which a byte stream may put before the next
    /// start code, is not part of it.
    pub(super) fn parse(nal: &[u8]) -> Option<Self> {
        let (&[first, _], payload) = nal.split_first_chunk::<2>()?;
        if first & 0x80 != 0 || (first >> 1) & 0x3f != HEVC_SPS_NAL {
            return None;
        }
        let end = payload.iter().rposition(|&byte| byte != 0)? + 1;
        let rbsp = unescape(payload.get(..end)?);
        let mut bits = Reader::new(&rbsp);
        // sps_video_parameter_set_id.
        bits.bits(4)?;
        let sub_layers_minus1 = bits.bits(3)?;
        if sub_layers_minus1 > HEVC_MAX_SUB_LAYERS_MINUS1 {
            return None;
        }
        // sps_temporal_id_nesting_flag.
        bits.bit()?;
        skip_profile_tier_level(&mut bits, sub_layers_minus1)?;
        // sps_seq_parameter_set_id.
        if bits.ue()? > 15 {
            return None;
        }
        let chroma_format_idc = bits.ue()?;
        if chroma_format_idc > 3 {
            return None;
        }
        if chroma_format_idc == 3 {
            // separate_colour_plane_flag.
            bits.bit()?;
        }
        let coded = (bits.ue()?, bits.ue()?);
        if coded.0 == 0 || coded.1 == 0 {
            return None;
        }
        let head = bits.since(0);
        let window = if bits.bit()? {
            Some([bits.ue()?, bits.ue()?, bits.ue()?, bits.ue()?])
        } else {
            None
        };
        // The stop bit is the RBSP's last 1, after everything read.
        let last = rbsp.iter().rposition(|&byte| byte != 0)?;
        let stop = last * 8 + 7 - rbsp.get(last)?.trailing_zeros() as usize;
        if stop < bits.at {
            return None;
        }
        let tail = Reader {
            data: &rbsp,
            at: stop,
        }
        .since(bits.at);
        Some(Self {
            head,
            chroma_format_idc,
            coded,
            window,
            tail,
        })
    }

    /// The RBSP of this SPS.
    pub(super) fn write(&self) -> Vec<u8> {
        let Self {
            head,
            chroma_format_idc: _,
            coded: _,
            window,
            tail,
        } = self;
        let mut out = Writer::default();
        out.copy(head);
        out.bit(window.is_some());
        for offset in window.iter().flatten() {
            out.ue(*offset);
        }
        out.copy(tail);
        out.finish()
    }

    /// This SPS as a NAL unit with `header` in front, emulation prevention
    /// included.
    pub(super) fn to_nal(&self, header: [u8; 2]) -> Vec<u8> {
        let payload = escape(&self.write());
        let mut nal = Vec::with_capacity(payload.len() + header.len());
        nal.extend_from_slice(&header);
        nal.extend_from_slice(&payload);
        nal
    }

    /// The size a decoder shows of a 4:2:0 picture: its luma samples less
    /// its conformance window. `None` for any other chroma format, whose
    /// window counts in other units.
    pub(super) fn shown(&self) -> Option<(u32, u32)> {
        if self.chroma_format_idc != 1 {
            return None;
        }
        let [left, right, top, bottom] = self.window.unwrap_or_default();
        Some((
            shown_side(self.coded.0, left, right)?,
            shown_side(self.coded.1, top, bottom)?,
        ))
    }

    /// This SPS showing `size` of its picture, its window widened on the
    /// right and at the bottom; nothing else changes.
    pub(super) fn cropped_to(&self, size: (u32, u32)) -> Option<Self> {
        let window = crop_further(self.window, self.shown()?, size)?;
        Some(Self {
            window,
            ..self.clone()
        })
    }
}

/// Read past `profile_tier_level(1, sps_max_sub_layers_minus1)` (H.265
/// 7.3.3): the general profile, tier and level, which flags say each
/// sub-layer's profile and level are present, the reserved bits after
/// them, and those present.
pub(super) fn skip_profile_tier_level(bits: &mut Reader<'_>, sub_layers_minus1: u32) -> Option<()> {
    bits.skip(GENERAL_PROFILE_TIER_LEVEL_BITS)?;
    let layers = usize::try_from(sub_layers_minus1).ok()?;
    let mut present = [(false, false); HEVC_MAX_SUB_LAYERS_MINUS1 as usize];
    let present = present.get_mut(..layers)?;
    for layer in present.iter_mut() {
        *layer = (bits.bit()?, bits.bit()?);
    }
    if layers > 0 {
        // reserved_zero_2bits.
        bits.skip(2 * (SUB_LAYER_PLACES - layers))?;
    }
    for &(profile, level) in present.iter() {
        if profile {
            bits.skip(SUB_LAYER_PROFILE_BITS)?;
        }
        if level {
            bits.skip(SUB_LAYER_LEVEL_BITS)?;
        }
    }
    Some(())
}
