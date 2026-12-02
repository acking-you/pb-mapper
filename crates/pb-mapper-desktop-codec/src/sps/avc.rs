//! H.264's SPS, read through the VUI's `bitstream_restriction` and written
//! back: the High profiles' chroma format, the picture order, the VUI and its
//! restriction.
use super::*;

/// The chroma format, bit depths and scaling matrices of a High profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Chroma {
    pub(super) format_idc: u32,
    /// Only with `format_idc` 3.
    pub(super) separate_colour_plane: bool,
    pub(super) bit_depth_luma_minus8: u32,
    pub(super) bit_depth_chroma_minus8: u32,
    pub(super) transform_bypass: bool,
    /// The scaling lists `seq_scaling_matrix_present_flag` brings, as they
    /// were written; `None` without it.
    pub(super) scaling: Option<Bits>,
}

/// How picture order counts are coded (`pic_order_cnt_type`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PicOrder {
    /// 0: a counter of `log2_max_lsb_minus4 + 4` bits in each slice.
    Lsb { log2_max_lsb_minus4: u32 },
    /// 1: a cycle of offsets.
    Cycle {
        always_zero: bool,
        offset_for_non_ref_pic: i32,
        offset_for_top_to_bottom_field: i32,
        offsets: Vec<i32>,
    },
    /// 2: output order is decoding order.
    Decoding,
}

/// The VUI's `bitstream_restriction` (H.264 E.1.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Restriction {
    pub(super) motion_vectors_over_pic_boundaries: bool,
    pub(super) max_bytes_per_pic_denom: u32,
    pub(super) max_bits_per_mb_denom: u32,
    pub(super) log2_max_mv_length_horizontal: u32,
    pub(super) log2_max_mv_length_vertical: u32,
    pub(super) max_num_reorder_frames: u32,
    pub(super) max_dec_frame_buffering: u32,
}

/// The VUI: its fields before `bitstream_restriction_flag`, as they were
/// written, and the restriction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Vui {
    pub(super) fields: Bits,
    pub(super) restriction: Option<Restriction>,
}

/// An H.264 SPS (`seq_parameter_set_data`, H.264 7.3.2.1.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sps {
    pub(super) profile_idc: u8,
    /// `constraint_set0_flag` to `constraint_set5_flag` and the two reserved
    /// bits after them.
    pub(super) constraints: u8,
    pub(super) level_idc: u8,
    pub(super) id: u32,
    /// High profiles only.
    pub(super) chroma: Option<Chroma>,
    pub(super) log2_max_frame_num_minus4: u32,
    pub(super) order: PicOrder,
    pub(super) max_num_ref_frames: u32,
    pub(super) gaps_in_frame_num_allowed: bool,
    pub(super) width_in_mbs_minus1: u32,
    pub(super) height_in_map_units_minus1: u32,
    /// `None`: frames only. Else `mb_adaptive_frame_field_flag`.
    pub(super) fields: Option<bool>,
    pub(super) direct_8x8_inference: bool,
    /// Left, right, top and bottom.
    pub(super) crop: Option<[u32; 4]>,
    pub(super) vui: Option<Vui>,
}

impl Sps {
    /// Parse an SPS NAL unit, its header byte included. A zero byte after
    /// its trailing bits, which a byte stream may put before the next start
    /// code, is not part of it.
    pub fn parse(nal: &[u8]) -> Option<Self> {
        let (&header, payload) = nal.split_first()?;
        if header & 0x80 != 0 || header & 0x1f != SPS_NAL {
            return None;
        }
        let end = payload.iter().rposition(|&byte| byte != 0)? + 1;
        let rbsp = unescape(payload.get(..end)?);
        let mut bits = Reader::new(&rbsp);
        let sps = Self::read(&mut bits)?;
        bits.trailing()?;
        Some(sps)
    }

    pub(super) fn read(bits: &mut Reader<'_>) -> Option<Self> {
        let profile_idc = bits.byte()?;
        let constraints = bits.byte()?;
        let level_idc = bits.byte()?;
        let id = bits.ue()?;
        if id > 31 {
            return None;
        }
        let chroma = if HIGH_PROFILES.contains(&profile_idc) {
            Some(Chroma::read(bits)?)
        } else {
            None
        };
        let log2_max_frame_num_minus4 = bits.ue()?;
        if log2_max_frame_num_minus4 > 12 {
            return None;
        }
        let order = match bits.ue()? {
            0 => {
                let log2_max_lsb_minus4 = bits.ue()?;
                if log2_max_lsb_minus4 > 12 {
                    return None;
                }
                PicOrder::Lsb {
                    log2_max_lsb_minus4,
                }
            }
            1 => {
                let always_zero = bits.bit()?;
                let offset_for_non_ref_pic = bits.se()?;
                let offset_for_top_to_bottom_field = bits.se()?;
                let cycle = bits.ue()?;
                if cycle > 255 {
                    return None;
                }
                let offsets = (0..cycle).map(|_| bits.se()).collect::<Option<_>>()?;
                PicOrder::Cycle {
                    always_zero,
                    offset_for_non_ref_pic,
                    offset_for_top_to_bottom_field,
                    offsets,
                }
            }
            2 => PicOrder::Decoding,
            _ => return None,
        };
        let max_num_ref_frames = bits.ue()?;
        if max_num_ref_frames > 16 {
            return None;
        }
        let gaps_in_frame_num_allowed = bits.bit()?;
        let width_in_mbs_minus1 = bits.ue()?;
        let height_in_map_units_minus1 = bits.ue()?;
        let fields = if bits.bit()? { None } else { Some(bits.bit()?) };
        let direct_8x8_inference = bits.bit()?;
        let crop = if bits.bit()? {
            Some([bits.ue()?, bits.ue()?, bits.ue()?, bits.ue()?])
        } else {
            None
        };
        let vui = if bits.bit()? {
            Some(Vui::read(bits)?)
        } else {
            None
        };
        Some(Self {
            profile_idc,
            constraints,
            level_idc,
            id,
            chroma,
            log2_max_frame_num_minus4,
            order,
            max_num_ref_frames,
            gaps_in_frame_num_allowed,
            width_in_mbs_minus1,
            height_in_map_units_minus1,
            fields,
            direct_8x8_inference,
            crop,
            vui,
        })
    }

    /// The RBSP of this SPS.
    pub(super) fn write(&self) -> Vec<u8> {
        let Self {
            profile_idc,
            constraints,
            level_idc,
            id,
            chroma,
            log2_max_frame_num_minus4,
            order,
            max_num_ref_frames,
            gaps_in_frame_num_allowed,
            width_in_mbs_minus1,
            height_in_map_units_minus1,
            fields,
            direct_8x8_inference,
            crop,
            vui,
        } = self;
        let mut out = Writer::default();
        out.bits(8, u32::from(*profile_idc));
        out.bits(8, u32::from(*constraints));
        out.bits(8, u32::from(*level_idc));
        out.ue(*id);
        if let Some(chroma) = chroma {
            chroma.write(&mut out);
        }
        out.ue(*log2_max_frame_num_minus4);
        match order {
            PicOrder::Lsb {
                log2_max_lsb_minus4,
            } => {
                out.ue(0);
                out.ue(*log2_max_lsb_minus4);
            }
            PicOrder::Cycle {
                always_zero,
                offset_for_non_ref_pic,
                offset_for_top_to_bottom_field,
                offsets,
            } => {
                out.ue(1);
                out.bit(*always_zero);
                out.se(*offset_for_non_ref_pic);
                out.se(*offset_for_top_to_bottom_field);
                // At most 255, as read.
                out.ue(u32::try_from(offsets.len()).unwrap_or(u32::MAX - 1));
                for offset in offsets {
                    out.se(*offset);
                }
            }
            PicOrder::Decoding => out.ue(2),
        }
        out.ue(*max_num_ref_frames);
        out.bit(*gaps_in_frame_num_allowed);
        out.ue(*width_in_mbs_minus1);
        out.ue(*height_in_map_units_minus1);
        out.bit(fields.is_none());
        if let Some(adaptive) = fields {
            out.bit(*adaptive);
        }
        out.bit(*direct_8x8_inference);
        out.bit(crop.is_some());
        for offset in crop.iter().flatten() {
            out.ue(*offset);
        }
        out.bit(vui.is_some());
        if let Some(vui) = vui {
            vui.write(&mut out);
        }
        out.finish()
    }

    /// This SPS as a NAL unit with `header` in front, emulation prevention
    /// included.
    pub fn to_nal(&self, header: u8) -> Vec<u8> {
        let payload = escape(&self.write());
        let mut nal = Vec::with_capacity(payload.len() + 1);
        nal.push(header);
        nal.extend_from_slice(&payload);
        nal
    }

    /// `max_num_reorder_frames`, when the VUI states it.
    pub(super) fn reorder(&self) -> Option<u32> {
        let restriction = self.vui.as_ref()?.restriction.as_ref()?;
        Some(restriction.max_num_reorder_frames)
    }

    /// This SPS saying that no picture is reordered and that a decoder
    /// needs no more pictures than the reference frames: the VUI's
    /// restriction set to that, and a VUI with no other field where there
    /// was no VUI. A restriction added where there was none states, besides,
    /// what VideoToolbox writes in its own: motion vectors may cross picture
    /// boundaries, at the length an absent restriction allows
    /// (`LOG2_MAX_MV_LENGTH`), as H.264 E.2.1 infers both; and both
    /// denominators 0, which states no bound on a picture's or a
    /// macroblock's size, where E.2.1 would infer 2 and 1. Nothing else
    /// changes, the constraint flags included.
    pub(super) fn without_reorder(&self) -> Self {
        let buffering = self.max_num_ref_frames;
        let mut sps = self.clone();
        let vui = sps.vui.get_or_insert_with(|| Vui {
            fields: Bits::zeros(EMPTY_VUI_FIELDS),
            restriction: None,
        });
        let restriction = vui.restriction.get_or_insert(Restriction {
            motion_vectors_over_pic_boundaries: true,
            // 0: no bound stated.
            max_bytes_per_pic_denom: 0,
            max_bits_per_mb_denom: 0,
            log2_max_mv_length_horizontal: LOG2_MAX_MV_LENGTH,
            log2_max_mv_length_vertical: LOG2_MAX_MV_LENGTH,
            max_num_reorder_frames: 0,
            max_dec_frame_buffering: buffering,
        });
        restriction.max_num_reorder_frames = 0;
        restriction.max_dec_frame_buffering = buffering;
        sps
    }

    /// The size a decoder shows of a 4:2:0 picture of frames: its
    /// macroblocks less its cropping. `None` for any other picture, whose
    /// cropping counts in other units.
    pub(super) fn shown(&self) -> Option<(u32, u32)> {
        // Without the chroma format, a profile's is 4:2:0.
        let four_two_zero = self
            .chroma
            .as_ref()
            .is_none_or(|chroma| chroma.format_idc == 1);
        if !four_two_zero || self.fields.is_some() {
            return None;
        }
        let in_mbs = |minus1: u32| minus1.checked_add(1)?.checked_mul(16);
        let [left, right, top, bottom] = self.crop.unwrap_or_default();
        Some((
            shown_side(in_mbs(self.width_in_mbs_minus1)?, left, right)?,
            shown_side(in_mbs(self.height_in_map_units_minus1)?, top, bottom)?,
        ))
    }

    /// This SPS showing `size` of its picture, cropped further from the
    /// right and the bottom; nothing else changes.
    pub(super) fn cropped_to(&self, size: (u32, u32)) -> Option<Self> {
        let crop = crop_further(self.crop, self.shown()?, size)?;
        Some(Self {
            crop,
            ..self.clone()
        })
    }
}

impl Chroma {
    pub(super) fn read(bits: &mut Reader<'_>) -> Option<Self> {
        let format_idc = bits.ue()?;
        if format_idc > 3 {
            return None;
        }
        let separate_colour_plane = format_idc == 3 && bits.bit()?;
        let bit_depth_luma_minus8 = bits.ue()?;
        let bit_depth_chroma_minus8 = bits.ue()?;
        if bit_depth_luma_minus8 > 6 || bit_depth_chroma_minus8 > 6 {
            return None;
        }
        let transform_bypass = bits.bit()?;
        let scaling = if bits.bit()? {
            let from = bits.at;
            let lists = if format_idc == 3 { 12 } else { 8 };
            for list in 0..lists {
                if bits.bit()? {
                    skip_scaling_list(bits, if list < 6 { 16 } else { 64 })?;
                }
            }
            Some(bits.since(from))
        } else {
            None
        };
        Some(Self {
            format_idc,
            separate_colour_plane,
            bit_depth_luma_minus8,
            bit_depth_chroma_minus8,
            transform_bypass,
            scaling,
        })
    }

    pub(super) fn write(&self, out: &mut Writer) {
        let Self {
            format_idc,
            separate_colour_plane,
            bit_depth_luma_minus8,
            bit_depth_chroma_minus8,
            transform_bypass,
            scaling,
        } = self;
        out.ue(*format_idc);
        if *format_idc == 3 {
            out.bit(*separate_colour_plane);
        }
        out.ue(*bit_depth_luma_minus8);
        out.ue(*bit_depth_chroma_minus8);
        out.bit(*transform_bypass);
        out.bit(scaling.is_some());
        if let Some(scaling) = scaling {
            out.copy(scaling);
        }
    }
}

/// Read past one `scaling_list` of `size` entries (H.264 7.3.2.1.1.1).
pub(super) fn skip_scaling_list(bits: &mut Reader<'_>, size: usize) -> Option<()> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            let delta = bits.se()?;
            if !(-128..=127).contains(&delta) {
                return None;
            }
            next = (last + delta + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// Read past `hrd_parameters` (H.264 E.1.2).
pub(super) fn skip_hrd(bits: &mut Reader<'_>) -> Option<()> {
    let cpb_cnt_minus1 = bits.ue()?;
    if cpb_cnt_minus1 > 31 {
        return None;
    }
    // bit_rate_scale, cpb_size_scale.
    bits.bits(8)?;
    for _ in 0..=cpb_cnt_minus1 {
        bits.ue()?;
        bits.ue()?;
        bits.bit()?;
    }
    // The four delay and offset lengths.
    bits.bits(20)?;
    Some(())
}

impl Vui {
    pub(super) fn read(bits: &mut Reader<'_>) -> Option<Self> {
        let from = bits.at;
        // aspect_ratio_info_present_flag: aspect_ratio_idc, and with
        // Extended_SAR (255) the sample aspect ratio.
        if bits.bit()? && bits.byte()? == 255 {
            bits.bits(32)?;
        }
        // overscan_info_present_flag: overscan_appropriate_flag.
        if bits.bit()? {
            bits.bit()?;
        }
        // video_signal_type_present_flag: video_format, the full-range flag,
        // and with colour_description_present_flag the colour description.
        if bits.bit()? {
            bits.bits(4)?;
            if bits.bit()? {
                bits.bits(24)?;
            }
        }
        // chroma_loc_info_present_flag: the two sample locations.
        if bits.bit()? {
            bits.ue()?;
            bits.ue()?;
        }
        // timing_info_present_flag: num_units_in_tick, time_scale and
        // fixed_frame_rate_flag.
        if bits.bit()? {
            bits.bits(32)?;
            bits.bits(32)?;
            bits.bit()?;
        }
        let nal_hrd = bits.bit()?;
        if nal_hrd {
            skip_hrd(bits)?;
        }
        let vcl_hrd = bits.bit()?;
        if vcl_hrd {
            skip_hrd(bits)?;
        }
        if nal_hrd || vcl_hrd {
            // low_delay_hrd_flag.
            bits.bit()?;
        }
        // pic_struct_present_flag.
        bits.bit()?;
        let fields = bits.since(from);
        let restriction = if bits.bit()? {
            Some(Restriction {
                motion_vectors_over_pic_boundaries: bits.bit()?,
                max_bytes_per_pic_denom: bits.ue()?,
                max_bits_per_mb_denom: bits.ue()?,
                log2_max_mv_length_horizontal: bits.ue()?,
                log2_max_mv_length_vertical: bits.ue()?,
                max_num_reorder_frames: bits.ue()?,
                max_dec_frame_buffering: bits.ue()?,
            })
        } else {
            None
        };
        Some(Self {
            fields,
            restriction,
        })
    }

    pub(super) fn write(&self, out: &mut Writer) {
        let Self {
            fields,
            restriction,
        } = self;
        out.copy(fields);
        out.bit(restriction.is_some());
        if let Some(restriction) = restriction {
            let Restriction {
                motion_vectors_over_pic_boundaries,
                max_bytes_per_pic_denom,
                max_bits_per_mb_denom,
                log2_max_mv_length_horizontal,
                log2_max_mv_length_vertical,
                max_num_reorder_frames,
                max_dec_frame_buffering,
            } = restriction;
            out.bit(*motion_vectors_over_pic_boundaries);
            out.ue(*max_bytes_per_pic_denom);
            out.ue(*max_bits_per_mb_denom);
            out.ue(*log2_max_mv_length_horizontal);
            out.ue(*log2_max_mv_length_vertical);
            out.ue(*max_num_reorder_frames);
            out.ue(*max_dec_frame_buffering);
        }
    }
}
