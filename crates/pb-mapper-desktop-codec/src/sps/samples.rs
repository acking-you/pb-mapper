//! Parameter sets that encoders wrote: VideoToolbox's and the hardware
//! encoders' on the machines this was measured on, read back, rewritten and
//! cropped by the tests here and the platforms' own.

use pb_mapper_desktop_proto::VideoCodec;

/// The bytes of `text`, a sample's hexadecimal digits.
#[expect(
    clippy::unwrap_used,
    reason = "test data: a sample that is not hexadecimal fails the test reading it"
)]
pub fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// An SPS sample, its PPS, and the SPS `restrict_reorder` sends instead
/// (`None`: the sample as it is).
pub struct Sample {
    pub name: &'static str,
    pub sps: &'static str,
    pub pps: &'static str,
    pub rewritten: Option<&'static str>,
}

/// SPS and PPS that VideoToolbox's H.264 encoder wrote on the M6 Mac
/// of docs/benchmarks/2026-11-24-windows-encoder-settings, which
/// records how. Low-latency rate control states
/// `max_num_reorder_frames` 0; without it, the VUI says nothing of
/// reordering, or there is no VUI. Each rewrite was built bit by bit by
/// that record's own Python reader and writer, not this module's.
pub const VIDEO_TOOLBOX: [Sample; 8] = [
    Sample {
        name: "constrained high 1080p, low latency",
        sps: "2764002aac1314501e0089f966a0404040f0804258",
        pps: "28ee3cb0",
        rewritten: None,
    },
    Sample {
        name: "high 720p",
        sps: "27640020ac56805005b9",
        pps: "28ee3cb0",
        rewritten: Some("27640020ac56805005ba01e1008540"),
    },
    Sample {
        name: "high 720p, reordering allowed",
        sps: "27640020ac565014016e40",
        pps: "28ee3cb0",
        rewritten: Some("27640020ac565014016e807840212c"),
    },
    Sample {
        name: "main 640x360, reordering allowed",
        sps: "274d001fab281405ff2a",
        pps: "28ee3c80",
        rewritten: Some("274d001fab281405ff2c03c2010960"),
    },
    Sample {
        name: "baseline 640x360",
        sps: "2742001fab405017fca8",
        pps: "28ce3c80",
        rewritten: Some("2742001fab405017fcb00f08042a"),
    },
    Sample {
        name: "constrained high 1080p, BT.709, low latency",
        sps: "2764002aac1314501e0089f966a0202020f0804258",
        pps: "28ee3cb0",
        rewritten: None,
    },
    Sample {
        name: "constrained high 2160p, low latency",
        sps: "27640034ac1314600f0010fa6a0404040f08042680",
        pps: "28ee3cb0",
        rewritten: None,
    },
    Sample {
        name: "high 1080p, BT.709, reordering allowed",
        sps: "2764002aac56501e0089f966a020202040",
        pps: "28ee3cb0",
        rewritten: Some("2764002aac56501e0089f966a0202020f0804258"),
    },
];

/// SPS built bit by bit by the same record's Python writer, in shapes
/// VideoToolbox does not write and a Media Foundation encoder may:
/// timing (whose `num_units_in_tick` of 1 needs emulation prevention)
/// and an HRD in the VUI with a restriction that allows 2 reordered
/// frames; scaling matrices, picture order type 1 and field coding;
/// 4:4:4 with a separate colour plane and a VUI without a restriction.
pub const BUILT: [Sample; 3] = [
    Sample {
        name: "timing, NAL HRD, 2 reordered frames",
        sps: "6764002aacb403c0113f2e02d404040500000300010000030078606000f424000f425bdef81e1108b240",
        pps: "68ee3cb0",
        rewritten: Some(
            "6764002aacb403c0113f2e02d404040500000300010000030078606000f424000f425bdef81e1108d4",
        ),
    },
    Sample {
        name: "scaling matrices, picture order cycle, fields",
        sps: "67640c2822da49249249249422121084210842101efffffffffffffcd1a210a218168499",
        // VideoToolbox's High PPS, naming SPS 3.
        pps: "6892e3cb",
        rewritten: Some(
            "67640c2822da49249249249422121084210842101efffffffffffffcd1a210a21816849a01e10085c0",
        ),
    },
    Sample {
        name: "4:4:4, separate colour plane",
        sps: "27f4003392dd94b02802d96a4280",
        pps: "28ee3cb0",
        rewritten: Some("27f4003392dd94b02802d96a43e10084b0"),
    },
];

/// Every sample: VideoToolbox's, then the built ones.
pub fn samples() -> impl Iterator<Item = &'static Sample> {
    VIDEO_TOOLBOX.iter().chain(BUILT.iter())
}

/// Parameter sets VideoToolbox wrote in front of a keyframe at a size a
/// Mac host pads its content to, and that content.
pub struct Padded {
    pub name: &'static str,
    pub codec: VideoCodec,
    /// In decoding order: H.265's VPS, SPS and PPS.
    pub sets: &'static [&'static str],
    pub coded: (u32, u32),
    pub content: (u32, u32),
}

/// What `video_toolbox_parameter_sets` (`platform/macos/tests.rs`)
/// printed on the M6 Mac of
/// docs/benchmarks/2026-11-24-mac-vt-padded-capture: H.264 with
/// low-latency rate control (Constrained High, which this macOS writes
/// with `constraint_set4` and `constraint_set5`), H.264 without it
/// (High), and H.265 with it (Main), each coding a picture padded from
/// 1920x1080, 3024x1964 and 3340x2160.
pub const PADDED: [Padded; 9] = [
    Padded {
        name: "constrained high 1920x1088, low latency",
        codec: VideoCodec::H264,
        sets: &["27640c2aac1314501e0089a6a0202020f0804258", "28ee3cb0"],
        coded: (1920, 1088),
        content: (1920, 1080),
    },
    Padded {
        name: "constrained high 3024x1968, low latency",
        codec: VideoCodec::H264,
        sets: &["27640c34ac13142002f40f7a6a0202020f08042220", "28ee3cb0"],
        coded: (3024, 1968),
        content: (3024, 1964),
    },
    Padded {
        name: "constrained high 3344x2160, low latency",
        codec: VideoCodec::H264,
        sets: &["27640c34ac1314700d1010fa6a0202020f08042780", "28ee3cb0"],
        coded: (3344, 2160),
        content: (3340, 2160),
    },
    Padded {
        name: "high 1920x1088",
        codec: VideoCodec::H264,
        sets: &["2764002aac56807802269a80808081", "28ee3cb0"],
        coded: (1920, 1088),
        content: (1920, 1080),
    },
    Padded {
        name: "high 3024x1968",
        codec: VideoCodec::H264,
        sets: &["27640034ac56802f40f7a6a020202040", "28ee3cb0"],
        coded: (3024, 1968),
        content: (3024, 1964),
    },
    Padded {
        name: "high 3344x2160",
        codec: VideoCodec::H264,
        sets: &["27640034ac5680344043e9a808080810", "28ee3cb0"],
        coded: (3344, 2160),
        content: (3340, 2160),
    },
    Padded {
        name: "main 1920x1088, low latency",
        codec: VideoCodec::H265,
        sets: &[
            "40010c03ffff016000000300b0000003000003007b00001b0240",
            "420103016000000300b0000003000003007b0000a003c0801105881b9245232e7e13d0bea1bd529a80808081fc201040",
            "4401c0764c16c9",
        ],
        coded: (1920, 1088),
        content: (1920, 1080),
    },
    Padded {
        name: "main 3024x1968, low latency",
        codec: VideoCodec::H265,
        sets: &[
            "40010c03ffff016000000300b00000030000030099000008c090",
            "420103016000000300b000000300000300990000a0017a2007b1620239245210b9f84f42fa86f543faa823d5529a80808081fc201040",
            "4401c0764c16c9",
        ],
        coded: (3024, 1968),
        content: (3024, 1964),
    },
    Padded {
        name: "main 3344x2160, low latency",
        codec: VideoCodec::H265,
        sets: &[
            "40010c03ffff016000000300b0000003000003009900001b0240",
            "420103016000000300b000000300000300990000a001a220021c5881b9245232e7e13d0bea1bd529a80808081fc20104",
            "4401c0764c16c9",
        ],
        coded: (3344, 2160),
        content: (3340, 2160),
    },
];

/// A padded sample's sets, as bytes.
pub fn padded_sets(sample: &Padded) -> Vec<Vec<u8>> {
    sample.sets.iter().map(|set| hex(set)).collect()
}
