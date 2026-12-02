//! H.264 sequence parameter sets, read through the VUI and written back,
//! and H.265's, read as far as their conformance window.
//!
//! Without a `bitstream_restriction` in the SPS's VUI, a stream may reorder
//! pictures as far as its level's decoded picture buffer allows, and a
//! decoder may hold pictures back for that before it shows them. A stream
//! that never reorders, as every encoder here is set up to make, can say so:
//! `max_num_reorder_frames` 0, and `max_dec_frame_buffering` its reference
//! frames. [`restrict_reorder`] rewrites an SPS that does not say so, once
//! per SPS the encoder writes, never per picture. Neutral: an encoder's
//! Annex B passes through `annexb::ParameterSets`, which calls it.
//!
//! The parser reads every field of `seq_parameter_set_data` up to the VUI's
//! `bitstream_restriction_flag` (High profiles' chroma format, bit depths and
//! scaling matrices included), and the writer writes them back; the scaling
//! matrices and the VUI's fields before the restriction are copied as the
//! bits they were. An SPS the parser does not take whole, or whose rewrite
//! does not read back as written, is sent as the encoder wrote it.
//!
//! An SPS also says which part of its coded picture a decoder shows: H.264's
//! `frame_cropping`, H.265's `conformance_window`. [`crop_sets`] has a
//! keyframe's SPS show only the top left of a picture coded larger, which a
//! Mac host codes padded to a multiple of 16 (`platform/macos/frame.rs`),
//! every other bit as the encoder wrote it: once per set of parameter sets
//! the encoder writes, never per picture. H.265's is read through the
//! profile, tier and level, its sub-layers', the chroma format and the
//! picture size to the window, and the rest is copied as the bits it was,
//! VUI and extensions included.

mod avc;
mod bits;
mod hevc;

pub use self::avc::Sps;
use self::{bits::*, hevc::*};
use pb_mapper_desktop_proto::VideoCodec;
use std::fmt;

/// The profiles whose SPS carries the chroma format, bit depths and scaling
/// matrices (H.264 7.3.2.1.1).
const HIGH_PROFILES: [u8; 13] = [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135];
/// H.264's SPS NAL unit type.
const SPS_NAL: u8 = 7;
/// H.265's SPS NAL unit type, in the six bits of its two-byte header's first
/// byte below the forbidden bit.
const HEVC_SPS_NAL: u8 = 33;
/// H.265's `sps_max_sub_layers_minus1` at most (H.265 7.4.3.2.1).
const HEVC_MAX_SUB_LAYERS_MINUS1: u32 = 6;
/// What a 4:2:0 picture's cropping counts in: a chroma sample, two luma
/// samples across and two down, for H.264's frames (`CropUnitX` and
/// `CropUnitY`) and H.265's conformance window (`SubWidthC`, `SubHeightC`).
const CHROMA_420_UNIT: u32 = 2;
/// The VUI fields before `bitstream_restriction_flag` of a VUI that sets
/// none of them: eight flags, all 0 (H.264 E.1.1).
const EMPTY_VUI_FIELDS: usize = 8;
/// What a decoder takes for an absent restriction's motion-vector bound, and
/// what VideoToolbox writes: no bound in practice, since every level's
/// motion vectors stay far inside it.
const LOG2_MAX_MV_LENGTH: u32 = 15;

/// What an encoder's H.264 SPS says about output reordering, and what is
/// sent of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpsReorder {
    /// Its VUI says no picture is ever reordered: sent as it is.
    None,
    /// It leaves reordering open: no `bitstream_restriction` (`stated` is
    /// `None`), or `max_num_reorder_frames` of `stated`. Sent rewritten to
    /// say no picture is reordered.
    Rewritten { stated: Option<u32> },
    /// The parser could not take it whole, or its rewrite did not read back
    /// as written: sent as it is.
    Unread,
}
impl fmt::Display for SpsReorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("0"),
            Self::Rewritten { stated: None } => f.write_str("unstated_rewritten_to_0"),
            Self::Rewritten { stated: Some(n) } => write!(f, "{n}_rewritten_to_0"),
            Self::Unread => f.write_str("unread"),
        }
    }
}

/// What `nal`, an H.264 SPS NAL unit with its header byte, says about
/// reordering, and the SPS to send instead when it leaves reordering open:
/// the same SPS with its VUI's restriction saying no picture is reordered,
/// and `max_dec_frame_buffering` its reference frames.
pub fn restrict_reorder(nal: &[u8]) -> (SpsReorder, Option<Vec<u8>>) {
    let Some((&header, _)) = nal.split_first() else {
        return (SpsReorder::Unread, None);
    };
    let Some(sps) = Sps::parse(nal) else {
        return (SpsReorder::Unread, None);
    };
    let stated = sps.reorder();
    if stated == Some(0) {
        return (SpsReorder::None, None);
    }
    let restricted = sps.without_reorder();
    let rewritten = restricted.to_nal(header);
    // The rewrite must read back as written, its every other field intact.
    if Sps::parse(&rewritten).as_ref() != Some(&restricted) {
        return (SpsReorder::Unread, None);
    }
    (SpsReorder::Rewritten { stated }, Some(rewritten))
}

/// `sets`, a keyframe's parameter sets of `codec` in decoding order, each
/// SPS among them showing only the top-left `size` of its coded picture
/// (`crop_to`) and every other set as it is. `None` where there is no SPS
/// or one does not crop: the parameter sets would not say what the viewer
/// is to see.
pub fn crop_sets(codec: VideoCodec, sets: &[&[u8]], size: (u32, u32)) -> Option<Vec<Vec<u8>>> {
    let mut cropped = Vec::with_capacity(sets.len());
    let mut sps = false;
    for set in sets {
        if is_sps(codec, set) {
            cropped.push(crop_to(codec, set, size)?);
            sps = true;
        } else {
            cropped.push(set.to_vec());
        }
    }
    sps.then_some(cropped)
}

/// Whether `nal`, a NAL unit of `codec` with its header, is an SPS.
fn is_sps(codec: VideoCodec, nal: &[u8]) -> bool {
    let Some(&header) = nal.first() else {
        return false;
    };
    match codec {
        VideoCodec::H264 => header & 0x1f == SPS_NAL,
        VideoCodec::H265 => (header >> 1) & 0x3f == HEVC_SPS_NAL,
        VideoCodec::Jpeg => false,
    }
}

/// `nal`, an SPS of `codec` with its NAL header, saying that a decoder
/// shows `size` of its picture: the top left of what it codes, cropped
/// further from the right and the bottom, every other bit as the encoder
/// wrote it. `None` for an SPS this does not read as far as its cropping,
/// one whose picture is not 4:2:0 frames, one that would show less than
/// `size` or an odd number of rows or columns more, and where the rewrite
/// does not read back as written, at `size`.
fn crop_to(codec: VideoCodec, nal: &[u8], size: (u32, u32)) -> Option<Vec<u8>> {
    if size.0 == 0 || size.1 == 0 {
        return None;
    }
    match codec {
        VideoCodec::H264 => {
            let (&header, _) = nal.split_first()?;
            let cropped = Sps::parse(nal)?.cropped_to(size)?;
            let rewritten = cropped.to_nal(header);
            let read = Sps::parse(&rewritten)?;
            (read == cropped && read.shown() == Some(size)).then_some(rewritten)
        }
        VideoCodec::H265 => {
            let (&header, _) = nal.split_first_chunk::<2>()?;
            let cropped = HevcSps::parse(nal)?.cropped_to(size)?;
            let rewritten = cropped.to_nal(header);
            let read = HevcSps::parse(&rewritten)?;
            (read == cropped && read.shown() == Some(size)).then_some(rewritten)
        }
        VideoCodec::Jpeg => None,
    }
}

/// `crop` (left, right, top and bottom, in chroma samples of a 4:2:0
/// picture), with which a decoder shows `shown`, widened on the right and
/// at the bottom so that it shows `size`: `None` where `size` is larger, or
/// an odd number of columns or rows smaller. Cropping nothing is no
/// cropping.
fn crop_further(
    crop: Option<[u32; 4]>,
    shown: (u32, u32),
    (width, height): (u32, u32),
) -> Option<Option<[u32; 4]>> {
    let units = |shown: u32, wanted: u32| {
        let extra = shown.checked_sub(wanted)?;
        extra
            .is_multiple_of(CHROMA_420_UNIT)
            .then_some(extra / CHROMA_420_UNIT)
    };
    let [left, right, top, bottom] = crop.unwrap_or_default();
    let crop = [
        left,
        right.checked_add(units(shown.0, width)?)?,
        top,
        bottom.checked_add(units(shown.1, height)?)?,
    ];
    Some((crop != [0; 4]).then_some(crop))
}

/// `coded` luma samples less `before` and `after` chroma samples of a 4:2:0
/// picture.
fn shown_side(coded: u32, before: u32, after: u32) -> Option<u32> {
    coded.checked_sub(before.checked_add(after)?.checked_mul(CHROMA_420_UNIT)?)
}

/// Encoders' parameter sets, for the tests here and the platforms' own.
#[doc(hidden)]
pub mod samples;

#[cfg(test)]
mod tests;
