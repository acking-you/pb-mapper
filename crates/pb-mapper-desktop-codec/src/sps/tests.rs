use super::{avc::PicOrder, samples::*, *};

/// Every sample, and every rewrite, reads whole and writes back byte
/// for byte: each field is read where the encoder wrote it.
#[test]
fn every_sample_writes_back_byte_identically() {
    for sample in samples() {
        for nal in [Some(sample.sps), sample.rewritten].into_iter().flatten() {
            let nal = hex(nal);
            let sps = Sps::parse(&nal).unwrap_or_else(|| panic!("{}", sample.name));
            assert_eq!(sps.to_nal(nal[0]), nal, "{}", sample.name);
        }
    }
}

/// What the parser reads matches what the record's own reader found:
/// sizes, cropping, reference frames and the stated reordering, and
/// the fields only the built samples have.
#[test]
fn the_parser_reads_what_the_encoder_wrote() {
    let read = |text: &str| Sps::parse(&hex(text)).unwrap();
    let sps = read(VIDEO_TOOLBOX[0].sps);
    assert_eq!(
        (sps.profile_idc, sps.constraints, sps.level_idc),
        (100, 0, 42)
    );
    assert_eq!(
        (sps.width_in_mbs_minus1, sps.height_in_map_units_minus1),
        (119, 67)
    );
    assert_eq!((sps.crop, sps.max_num_ref_frames), (Some([0, 0, 0, 4]), 4));
    assert_eq!(
        sps.order,
        PicOrder::Lsb {
            log2_max_lsb_minus4: 9
        }
    );
    let restriction = sps.vui.unwrap().restriction.unwrap();
    assert_eq!(
        (
            restriction.max_num_reorder_frames,
            restriction.max_dec_frame_buffering,
            restriction.log2_max_mv_length_vertical
        ),
        (0, 4, 15)
    );
    let sps = read(VIDEO_TOOLBOX[1].sps);
    assert_eq!((sps.vui, sps.crop, sps.max_num_ref_frames), (None, None, 1));
    let sps = read(VIDEO_TOOLBOX[4].sps);
    assert_eq!((sps.profile_idc, sps.chroma), (66, None));
    let sps = read(VIDEO_TOOLBOX[7].sps);
    assert_eq!(sps.vui.unwrap().restriction, None);

    let sps = read(BUILT[0].sps);
    assert_eq!(sps.order, PicOrder::Decoding);
    assert_eq!(sps.reorder(), Some(2));
    let sps = read(BUILT[1].sps);
    assert_eq!(
        (sps.constraints, sps.id, sps.max_num_ref_frames),
        (0x0c, 3, 2)
    );
    assert!(sps.chroma.unwrap().scaling.is_some());
    assert_eq!(
        sps.order,
        PicOrder::Cycle {
            always_zero: false,
            offset_for_non_ref_pic: -1,
            offset_for_top_to_bottom_field: 1,
            offsets: vec![2, -2, 4],
        }
    );
    assert_eq!(sps.fields, Some(true));
    let sps = read(BUILT[2].sps);
    let chroma = sps.chroma.unwrap();
    assert_eq!(
        (
            chroma.format_idc,
            chroma.separate_colour_plane,
            chroma.bit_depth_luma_minus8
        ),
        (3, true, 2)
    );
    assert!(sps.gaps_in_frame_num_allowed && !sps.direct_8x8_inference);
}

/// An SPS that says nothing of reordering, or allows some, is sent
/// saying none, with the decoder needing only the reference frames, and
/// is otherwise unchanged; one that already says none is sent as it
/// is.
#[test]
fn an_sps_that_leaves_reordering_open_is_rewritten_to_none() {
    for sample in samples() {
        let original = hex(sample.sps);
        let (reorder, rewritten) = restrict_reorder(&original);
        assert_eq!(
            rewritten.as_deref(),
            sample.rewritten.map(hex).as_deref(),
            "{}",
            sample.name
        );
        let before = Sps::parse(&original).unwrap();
        match &rewritten {
            None => assert_eq!(reorder, SpsReorder::None, "{}", sample.name),
            Some(rewritten) => {
                assert_eq!(
                    reorder,
                    SpsReorder::Rewritten {
                        stated: before.reorder()
                    },
                    "{}",
                    sample.name
                );
                let after = Sps::parse(rewritten).unwrap();
                let restriction = after.vui.as_ref().unwrap().restriction.clone().unwrap();
                assert_eq!(restriction.max_num_reorder_frames, 0);
                assert_eq!(
                    restriction.max_dec_frame_buffering,
                    before.max_num_ref_frames
                );
                // Already none: nothing more to rewrite.
                assert_eq!(restrict_reorder(rewritten), (SpsReorder::None, None));
                // Everything before the VUI is as it was.
                assert_eq!(
                    Sps {
                        vui: None,
                        ..after.clone()
                    },
                    Sps {
                        vui: None,
                        ..before.clone()
                    }
                );
                // So are the VUI's own fields, where it had a VUI.
                if let Some(vui) = &before.vui {
                    assert_eq!(after.vui.unwrap().fields, vui.fields);
                }
            }
        }
    }
    assert_eq!(
        restrict_reorder(&hex(BUILT[0].sps)).0,
        SpsReorder::Rewritten { stated: Some(2) }
    );
    assert_eq!(
        restrict_reorder(&hex(VIDEO_TOOLBOX[1].sps)).0,
        SpsReorder::Rewritten { stated: None }
    );
    assert_eq!(
        SpsReorder::Rewritten { stated: Some(2) }.to_string(),
        "2_rewritten_to_0"
    );
}

/// Emulation prevention comes off on reading and goes back on exactly
/// where a start code would otherwise appear.
#[test]
fn emulation_prevention_comes_off_and_goes_back() {
    let rbsp = [0, 0, 0, 0, 0, 1, 0, 0, 2, 0, 0, 3, 0, 0, 4, 0, 0];
    let payload = escape(&rbsp);
    assert_eq!(
        payload,
        [
            0, 0, 3, 0, 0, 3, 0, 1, 0, 0, 3, 2, 0, 0, 3, 3, 0, 0, 4, 0, 0
        ]
    );
    assert_eq!(unescape(&payload), rbsp);
    // The built timing sample's 32-bit 1 and 120 carry two.
    let timing = hex(BUILT[0].sps);
    assert_eq!(timing.windows(3).filter(|run| *run == [0, 0, 3]).count(), 2);
}

/// What the parser cannot take whole is sent as the encoder wrote it:
/// a truncated SPS, another NAL type, bits after the trailing bits, an
/// unknown picture order type. Zero bytes after the trailing bits are
/// the byte stream's, not the SPS's.
#[test]
fn what_the_parser_cannot_take_whole_is_sent_as_it_is() {
    let sps = hex(VIDEO_TOOLBOX[1].sps);
    let unread = |nal: &[u8]| restrict_reorder(nal) == (SpsReorder::Unread, None);
    assert!(unread(&[]));
    assert!(unread(&sps[..1]));
    assert!(unread(&sps[..sps.len() - 2]));
    let mut pps = sps.clone();
    pps[0] = 0x28;
    assert!(unread(&pps));
    let mut forbidden = sps.clone();
    forbidden[0] |= 0x80;
    assert!(unread(&forbidden));
    // 0xb9's last bit is the stop bit: a 1 after it is not trailing.
    let mut extra = sps.clone();
    extra.push(0x80);
    assert!(unread(&extra));
    // pic_order_cnt_type 3.
    let mut order = Writer::default();
    for byte in [100, 0, 32] {
        order.bits(8, byte);
    }
    order.ue(0);
    order.ue(1);
    order.ue(0);
    order.ue(0);
    order.bit(false);
    order.bit(false);
    order.ue(0);
    order.ue(3);
    let order = [&[0x67][..], &escape(&order.finish())].concat();
    assert!(unread(&order));

    let mut padded = sps.clone();
    padded.extend_from_slice(&[0, 0]);
    assert_eq!(
        restrict_reorder(&padded),
        restrict_reorder(&sps),
        "a padded SPS is rewritten as the bare one"
    );
}

/// The size an SPS of `codec` shows.
fn shown(codec: VideoCodec, nal: &[u8]) -> Option<(u32, u32)> {
    match codec {
        VideoCodec::H264 => Sps::parse(nal)?.shown(),
        VideoCodec::H265 => HevcSps::parse(nal)?.shown(),
        VideoCodec::Jpeg => None,
    }
}

/// Every H.265 sample's SPS, and its crop, reads as far as its window
/// and writes back byte for byte: the bits before and after it are
/// where the encoder wrote them.
#[test]
fn every_hevc_sps_writes_back_byte_identically() {
    for sample in PADDED
        .iter()
        .filter(|sample| sample.codec == VideoCodec::H265)
    {
        let sps = hex(sample.sets[1]);
        let cropped = crop_to(VideoCodec::H265, &sps, sample.content).unwrap();
        for nal in [sps, cropped] {
            let read = HevcSps::parse(&nal).unwrap_or_else(|| panic!("{}", sample.name));
            assert_eq!(read.to_nal([nal[0], nal[1]]), nal, "{}", sample.name);
            assert_eq!(read.chroma_format_idc, 1);
        }
    }
}

/// Each sample's SPS shows the size VideoToolbox coded and, cropped,
/// the content alone, cropped from the right and the bottom in chroma
/// samples; every other field, and every other set, is as the encoder
/// wrote it. Cropping again to the content changes nothing, and
/// cropping to the coded size gives the encoder's own SPS back.
#[test]
fn every_padded_sample_crops_to_its_content() {
    for sample in &PADDED {
        let codec = sample.codec;
        let sets = padded_sets(sample);
        let borrowed: Vec<&[u8]> = sets.iter().map(Vec::as_slice).collect();
        let cropped = crop_sets(codec, &borrowed, sample.content)
            .unwrap_or_else(|| panic!("{}", sample.name));
        assert_eq!(cropped.len(), sets.len());
        let at = usize::from(codec == VideoCodec::H265);
        for (index, (before, after)) in sets.iter().zip(&cropped).enumerate() {
            if index != at {
                assert_eq!(before, after, "{}", sample.name);
            }
        }
        let (before, after) = (&sets[at], &cropped[at]);
        assert_eq!(shown(codec, before), Some(sample.coded), "{}", sample.name);
        assert_eq!(shown(codec, after), Some(sample.content), "{}", sample.name);
        let extra = (
            (sample.coded.0 - sample.content.0) / 2,
            (sample.coded.1 - sample.content.1) / 2,
        );
        match codec {
            VideoCodec::H264 => {
                let read = Sps::parse(before).unwrap();
                let cropped = Sps::parse(after).unwrap();
                assert_eq!(read.crop, None, "{}", sample.name);
                assert_eq!(
                    cropped.crop,
                    Some([0, extra.0, 0, extra.1]),
                    "{}",
                    sample.name
                );
                assert_eq!(
                    Sps {
                        crop: None,
                        ..cropped
                    },
                    read,
                    "{}",
                    sample.name
                );
            }
            VideoCodec::H265 | VideoCodec::Jpeg => {
                let read = HevcSps::parse(before).unwrap();
                let cropped = HevcSps::parse(after).unwrap();
                let [left, right, top, bottom] = read.window.unwrap_or_default();
                assert_eq!(
                    cropped.window,
                    Some([left, right + extra.0, top, bottom + extra.1]),
                    "{}",
                    sample.name
                );
                assert_eq!(
                    HevcSps {
                        window: read.window,
                        ..cropped
                    },
                    read,
                    "{}",
                    sample.name
                );
            }
        }
        assert_eq!(crop_to(codec, after, sample.content).as_ref(), Some(after));
        assert_eq!(crop_to(codec, before, sample.coded).as_ref(), Some(before));
    }
}

/// An H.265 SPS of `sub_layers` (whether each one's profile and level
/// are present), `chroma` (`chroma_format_idc`), `coded` luma samples
/// and `window`, a few of the usual fields after the window: built bit
/// by bit, every bit of the profiles and levels a 1, so that a length
/// misread lands on another size.
fn hevc_sps(
    sub_layers: &[(bool, bool)],
    chroma: u32,
    coded: (u32, u32),
    window: Option<[u32; 4]>,
) -> Vec<u8> {
    let mut out = Writer::default();
    // sps_video_parameter_set_id, sps_max_sub_layers_minus1 and
    // sps_temporal_id_nesting_flag.
    out.bits(4, 0);
    out.bits(3, sub_layers.len() as u32);
    out.bit(true);
    let ones = |out: &mut Writer, n: usize| (0..n).for_each(|_| out.bit(true));
    ones(&mut out, GENERAL_PROFILE_TIER_LEVEL_BITS);
    for &(profile, level) in sub_layers {
        out.bit(profile);
        out.bit(level);
    }
    if !sub_layers.is_empty() {
        out.bits(2 * (SUB_LAYER_PLACES - sub_layers.len()) as u32, 0);
    }
    for &(profile, level) in sub_layers {
        if profile {
            ones(&mut out, SUB_LAYER_PROFILE_BITS);
        }
        if level {
            ones(&mut out, SUB_LAYER_LEVEL_BITS);
        }
    }
    out.ue(0);
    out.ue(chroma);
    if chroma == 3 {
        out.bit(false);
    }
    out.ue(coded.0);
    out.ue(coded.1);
    out.bit(window.is_some());
    for offset in window.iter().flatten() {
        out.ue(*offset);
    }
    // 8-bit depths, a 16-bit picture order count, one sub-layer's
    // ordering, then flags.
    for value in [0, 0, 12, 1, 4, 0] {
        out.ue(value);
    }
    for flag in [true, false, true, true, false] {
        out.bit(flag);
    }
    [&[0x42, 0x01][..], &escape(&out.finish())].concat()
}

/// The profile, tier and level of every sub-layer present is read past,
/// whichever are present: the picture size and window are found where
/// they are, and the window is widened to crop to the content asked
/// for.
#[test]
fn an_hevc_sps_with_sub_layers_is_read_to_its_window() {
    for sub_layers in [
        &[][..],
        &[(true, true), (false, true)],
        &[(false, false); 6],
        &[
            (true, false),
            (true, true),
            (false, true),
            (true, true),
            (false, false),
            (true, true),
        ],
    ] {
        let sps = hevc_sps(sub_layers, 1, (1928, 1088), Some([0, 4, 0, 4]));
        let read = HevcSps::parse(&sps).unwrap_or_else(|| panic!("{sub_layers:?}"));
        assert_eq!(
            (read.coded, read.window),
            ((1928, 1088), Some([0, 4, 0, 4]))
        );
        assert_eq!(read.shown(), Some((1920, 1080)));
        let cropped = crop_to(VideoCodec::H265, &sps, (1910, 1076)).unwrap();
        let after = HevcSps::parse(&cropped).unwrap();
        assert_eq!(after.window, Some([0, 9, 0, 6]), "{sub_layers:?}");
        assert_eq!((after.head, after.tail), (read.head, read.tail));
    }
    // No window becomes one; a window of nothing is none.
    let sps = hevc_sps(&[], 1, (1920, 1088), None);
    let cropped = crop_to(VideoCodec::H265, &sps, (1920, 1080)).unwrap();
    assert_eq!(HevcSps::parse(&cropped).unwrap().window, Some([0, 0, 0, 4]));
    assert_eq!(crop_to(VideoCodec::H265, &sps, (1920, 1088)), Some(sps));
    // Seven sub-layers is more than H.265 has.
    let seven = hevc_sps(&[(false, false); 7], 1, (64, 64), None);
    assert!(HevcSps::parse(&seven).is_none());
}

/// What would not show the content exactly is refused, and the caller
/// sends nothing cropped: a larger size, an odd number of rows or
/// columns to crop, an empty size, a picture other than 4:2:0 frames
/// (H.264's 4:4:4 and field samples, an H.265 4:4:4 one), an SPS cut
/// short or of the other codec, sets without an SPS, and JPEG.
#[test]
fn what_would_not_crop_exactly_is_refused() {
    let h264 = hex(PADDED[0].sets[0]);
    let h265 = hex(PADDED[6].sets[1]);
    for (codec, sps) in [(VideoCodec::H264, &h264), (VideoCodec::H265, &h265)] {
        assert!(crop_to(codec, sps, (1920, 1080)).is_some());
        assert!(crop_to(codec, sps, (1922, 1080)).is_none());
        assert!(crop_to(codec, sps, (1920, 1090)).is_none());
        assert!(crop_to(codec, sps, (1919, 1080)).is_none());
        assert!(crop_to(codec, sps, (1920, 1081)).is_none());
        assert!(crop_to(codec, sps, (0, 1080)).is_none());
        // Cut before the window. H.265's bits after it are copied, not
        // read, so a cut there goes out cut, as the encoder wrote it.
        assert!(crop_to(codec, &sps[..16], (1920, 1080)).is_none());
        assert!(crop_to(VideoCodec::Jpeg, sps, (1920, 1080)).is_none());
    }
    assert!(crop_to(VideoCodec::H264, &h264[..h264.len() - 3], (1920, 1080)).is_none());
    assert!(crop_to(VideoCodec::H264, &hex(BUILT[2].sps), (8, 8)).is_none());
    assert!(crop_to(VideoCodec::H264, &hex(BUILT[1].sps), (8, 8)).is_none());
    let four_four_four = hevc_sps(&[], 3, (1920, 1088), None);
    assert!(HevcSps::parse(&four_four_four).is_some());
    assert!(crop_to(VideoCodec::H265, &four_four_four, (1920, 1080)).is_none());
    assert!(crop_to(VideoCodec::H265, &h264, (1920, 1080)).is_none());
    assert!(crop_to(VideoCodec::H264, &h265, (1920, 1080)).is_none());
    let vps_pps = [hex(PADDED[6].sets[0]), hex(PADDED[6].sets[2])];
    let vps_pps: Vec<&[u8]> = vps_pps.iter().map(Vec::as_slice).collect();
    assert!(crop_sets(VideoCodec::H265, &vps_pps, (1920, 1080)).is_none());
}
