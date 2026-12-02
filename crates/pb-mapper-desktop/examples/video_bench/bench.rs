mod paced;
mod report;
mod stats;

use self::{paced::*, report::*, stats::*};
use crate::{
    pacer::Pacer,
    pattern::{Fill, GREYS, Pattern},
    probe_support::option,
};
use pb_mapper_desktop::{
    Backend, Display, DisplaySelection, NativeBackend, VideoCodec, VideoLimits, VideoRate,
    displays, native_backend,
    windows::video::{
        Encoded, Encoder, EncoderOptions, EncoderWake, GpuSpan, H264Profile, PICKUP_BOUNDS_US,
        Refinement, Statistics, VpUsage, h265_available,
    },
};
use std::{
    fs::File,
    io::{BufWriter, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The options that take a value, which is then no positional argument.
const VALUED: [&str; 17] = [
    "--max-width",
    "--max-height",
    "--bitrate",
    "--poll-us",
    "--output",
    "--pause-ms",
    "--pace",
    "--dump",
    "--frames",
    "--codec",
    "--h264-profile",
    "--qvs",
    "--scenario",
    "--dump-source",
    "--vp-usage",
    "--freeze",
    "--refine",
];
/// A step's bitrate is measured after this long, once the rate controller
/// has settled.
const SETTLE: Duration = Duration::from_secs(2);
/// Thread C's `HOT_WINDOW`: after a new picture, a pulled capture's
/// armed tick is asked again at its poll interval for this long, and
/// once a period after it. A present this long after the one before
/// counts as a change after stillness.
const HOT_WINDOW: Duration = Duration::from_millis(250);
/// Thread C's `CONTEXT_CHECK_INTERVAL`: it wakes at least this often.
const CONTEXT_CHECK_INTERVAL: Duration = Duration::from_millis(100);

pub fn run() -> Result {
    // The host's own events on stderr, as `RUST_LOG` selects them;
    // errors only without it.
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rates = Rates::parse(&args)?;
    let display = displays()?.into_iter().next().ok_or("no display")?;
    let pattern_only = flag(&args, "--pattern-only");
    let noise = flag(&args, "--noise");
    let text = flag(&args, "--text");
    let still = flag(&args, "--still");
    let spontaneous = flag(&args, "--spontaneous");
    let greys = flag(&args, "--greys");
    let still_fills = [text, still, spontaneous, greys]
        .into_iter()
        .filter(|fill| *fill)
        .count();
    let moving = noise
        || option(&args, "--dump").is_some()
        || ((still || spontaneous || greys) && (flag(&args, "--animate") || rates.paces.is_some()));
    if still_fills > 1 || (still_fills == 1 && moving) {
        return Err(
            "--text, --still, --greys and --spontaneous are still or change once a second: one at a time, not with --noise or --dump, and --still, --greys and --spontaneous not with --animate or --pace"
                .into(),
        );
    }
    let freeze = option(&args, "--freeze")
        .map(str::parse::<u64>)
        .transpose()?
        .map(Duration::from_millis);
    if freeze.is_some_and(|freeze| {
        !text || rates.paces.is_some() || freeze >= Duration::from_secs(rates.seconds)
    }) {
        return Err(
            "--freeze <ms> scrolls --text, not with --pace, and ends within the run".into(),
        );
    }
    let animation = if option(&args, "--dump").is_some() || noise || text || still || greys {
        Some(Pattern::new(
            display.x,
            display.y,
            display.width,
            display.height,
            if noise {
                Fill::Noise
            } else if text && freeze.is_some() {
                Fill::Scroll
            } else if text {
                Fill::Text
            } else if still {
                Fill::Still
            } else if greys {
                Fill::Greys
            } else {
                Fill::Colour
            },
        )?)
    } else if spontaneous {
        Some(Pattern::new(
            display.x + 32,
            display.y + 32,
            960,
            540,
            Fill::Second,
        )?)
    } else if pattern_only || flag(&args, "--animate") || rates.paces.is_some() {
        Some(Pattern::new(
            display.x + 32,
            display.y + 32,
            960,
            540,
            Fill::Colour,
        )?)
    } else {
        None
    };
    // What the paced loop sets to freeze the scrolling page.
    let frozen = animation.as_ref().map(Pattern::frozen);
    if pattern_only {
        println!(
            "Animating benchmark window for {}s; no encoder is running in this process",
            rates.seconds
        );
        std::thread::sleep(Duration::from_secs(rates.seconds));
        return Ok(());
    }
    let (limits, mut sinks) = Limits::parse(&args, &rates, &display)?;
    let (codec, fps) = (rates.codec, rates.fps);
    let Limits {
        max_width,
        max_height,
        bitrate,
        exact,
        ..
    } = limits;
    if codec == VideoCodec::H265 {
        // What a host asks before it offers H.265: probed once per adapter.
        for _ in 0..2 {
            let asked = Instant::now();
            let usable = h265_available(display.id);
            println!(
                "h265_available={usable} probe_ms={:.1}",
                asked.elapsed().as_secs_f64() * 1000.0
            );
        }
    }
    // What the encoder's capture thread and event watcher wake, and the
    // loop waits on.
    let wake = EncoderWake::new()?;
    let waker = wake.waker();
    let options = limits.options;
    let building = Instant::now();
    let mut encoder = if limits.backend {
        None
    } else if exact {
        Some(Encoder::new_exact(
            &display, codec, fps, bitrate, max_width, max_height, waker, options,
        )?)
    } else {
        Some(Encoder::new_with_size(
            &display, codec, fps, bitrate, max_width, max_height, waker, options,
        )?)
    };
    let build_ms = building.elapsed().as_secs_f64() * 1000.0;
    if let Some(encoder) = &mut encoder {
        if sinks.source.is_some() || limits.greys {
            encoder.keep_source();
        }
        if freeze.is_some() {
            encoder.read_qp();
        }
        if limits.gpu_time {
            encoder.time_gpu();
        }
        if limits.copy_capture {
            encoder.copy_captures();
        }
    }
    let mut coder = match encoder {
        Some(encoder) => Coder::Encoder(encoder),
        None => {
            let mut backend = native_backend(&DisplaySelection::Id(display.id))?;
            backend.bind(wake.waker().clone());
            backend.configure_video(
                VideoLimits {
                    max_width,
                    max_height,
                    max_fps: fps,
                },
                fps,
            )?;
            Coder::Backend(backend)
        }
    };
    println!(
        "encoder={} codec={codec:?} build_ms={build_ms:.1} display={}x{} nominal_fps={fps} max_size={max_width}x{max_height}{} target_bitrate={bitrate} h264_profile={:?} qvs={} scenario={} gpu_priority={} vp_usage={:?} sdr_duplication={} refinement={:?}",
        coder.name(),
        display.width,
        display.height,
        if exact { " exact" } else { "" },
        options.h264_profile,
        options.quality_vs_speed,
        if options.display_remoting {
            "display-remoting"
        } else {
            "none"
        },
        options.gpu_priority,
        options.vp_usage,
        options.sdr_duplication,
        options.refinement,
    );

    let steps = rates.steps();
    let mut tally = Tally {
        measured: vec![0; steps.len()],
        ..Tally::default()
    };
    let start = Instant::now();
    let run = Run {
        rates: &rates,
        limits: &limits,
        steps: &steps,
        wake: &wake,
        start,
        freeze: freeze.zip(frozen.as_deref()),
    };
    paced(&run, &mut coder, &mut sinks, &mut tally)?;
    if let Some(file) = &mut sinks.dump {
        file.flush()?;
        println!("dumped_units={}", tally.written);
    }
    if let Some(file) = &mut sinks.source {
        file.flush()?;
        println!("source_pictures={}", tally.sources);
    }
    let stats = match &coder {
        Coder::Encoder(encoder) => encoder.statistics(),
        Coder::Backend(_) => tally.backend_stats.clone(),
    };
    if tally.pending_idr.is_some() {
        return Err("hardware encoder did not honor requested keyframe".into());
    }
    if limits.pause_ms != 0 && (!tally.paused || tally.awaiting_recovery) {
        return Err("pause probe did not observe independent recovery".into());
    }
    // 0: the encoder reports none. A finite GOP under 5 s fails.
    if stats.gop != 0 && u64::from(stats.gop) < 5 * u64::from(fps) {
        return Err(format!("encoder GOP is {} frames, under 5 s", stats.gop).into());
    }
    let elapsed = start.elapsed().as_secs_f64();
    let reported = report(&tally, &stats, &rates, &limits, elapsed);
    // The encoder's teardown: its capture thread's join, the encoder's
    // shutdown and its event watcher's join.
    let dropping = Instant::now();
    drop(coder);
    println!("drop_ms={:.3}", dropping.elapsed().as_secs_f64() * 1e3);
    reported
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg == name)
}

/// `value`, or `none` for a setting the encoder read nothing back for.
fn or_none<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

/// What the run asks for that needs no display: how long, at which paces
/// and nominal rate, in which codec.
struct Rates {
    seconds: u64,
    paces: Option<Vec<u32>>,
    fps: u32,
    codec: VideoCodec,
}
impl Rates {
    fn parse(args: &[String]) -> Result<Self> {
        let mut positional = Vec::new();
        let mut operand = false;
        for arg in args {
            if std::mem::take(&mut operand) {
                continue;
            }
            operand = VALUED.contains(&arg.as_str());
            if !arg.starts_with("--") {
                positional.push(arg.as_str());
            }
        }
        let seconds: u64 = positional.first().copied().unwrap_or("10").parse()?;
        if !(1..=300).contains(&seconds) {
            return Err("benchmark duration must be 1..300 seconds".into());
        }
        let paces: Option<Vec<u32>> = option(args, "--pace")
            .map(|list| list.split(',').map(str::parse).collect())
            .transpose()?;
        let fps: u32 = positional
            .get(1)
            .copied()
            .unwrap_or(if paces.is_some() { "60" } else { "120" })
            .parse()?;
        if !(1..=120).contains(&fps) {
            return Err("nominal fps must be 1..120".into());
        }
        if let Some(paces) = &paces
            && (seconds < 3
                || paces.is_empty()
                || paces.iter().any(|pace| !(1..=fps).contains(pace)))
        {
            return Err("--pace needs 3 s or more per step, and paces of 1..fps".into());
        }
        let codec = match option(args, "--codec").unwrap_or("h264") {
            "h264" => VideoCodec::H264,
            "h265" => VideoCodec::H265,
            other => return Err(format!("unknown codec {other}: h264 or h265").into()),
        };
        Ok(Self {
            seconds,
            paces,
            fps,
            codec,
        })
    }

    /// Each step's pace: the `--pace` list, else the nominal rate alone.
    fn steps(&self) -> Vec<u32> {
        self.paces.clone().unwrap_or_else(|| vec![self.fps])
    }
}

/// What the run asks of the encoder or backend, read once the display is
/// known.
struct Limits {
    /// Drive the SDK backend instead of the encoder.
    backend: bool,
    /// Pace on the even grid, never anchored on a present.
    grid: bool,
    max_width: u32,
    max_height: u32,
    bitrate: u32,
    frames: Option<u64>,
    poll: Duration,
    pause_ms: u64,
    exact: bool,
    /// Time each picture's GPU work with timestamp queries.
    gpu_time: bool,
    /// Copy each new picture out of the duplication before converting
    /// it, as before direct conversion.
    copy_capture: bool,
    /// The display shows `--greys`' bands, whose luma the last picture
    /// given to the encoder is read back for.
    greys: bool,
    /// The encoder's profile, quality against speed, scenario, GPU
    /// priority and polled events, the video processor's usage, and
    /// the duplication's formats.
    options: EncoderOptions,
}
impl Limits {
    /// The limits, and the files they name, created as they are read.
    fn parse(args: &[String], rates: &Rates, display: &Display) -> Result<(Self, Sinks)> {
        let backend = flag(args, "--backend");
        let grid = flag(args, "--grid");
        let poll_events = flag(args, "--poll-events");
        if poll_events && backend {
            return Err("--poll-events builds the encoder; a backend's events wake it".into());
        }
        let max_width = option(args, "--max-width")
            .map(str::parse)
            .transpose()?
            .unwrap_or(display.width);
        let max_height = option(args, "--max-height")
            .map(str::parse)
            .transpose()?
            .unwrap_or(display.height);
        let bitrate: u32 = option(args, "--bitrate")
            .map(str::parse)
            .transpose()?
            .unwrap_or(if rates.paces.is_some() {
                4_000_000
            } else {
                24_000_000
            });
        let frames: Option<u64> = option(args, "--frames").map(str::parse).transpose()?;
        let poll = Duration::from_micros(
            option(args, "--poll-us")
                .map(str::parse)
                .transpose()?
                .unwrap_or(8_333),
        );
        if !(Duration::from_micros(500)..=Duration::from_millis(100)).contains(&poll) {
            return Err("poll interval must be 500..100000 microseconds".into());
        }
        let pause_ms: u64 = option(args, "--pause-ms")
            .map(str::parse)
            .transpose()?
            .unwrap_or(0);
        if pause_ms != 0 && (!(300..=1000).contains(&pause_ms) || backend) {
            return Err("pause probe requires the encoder mode and 300..1000 ms".into());
        }
        let output = option(args, "--output").map(File::create).transpose()?;
        let dump = option(args, "--dump")
            .map(File::create)
            .transpose()?
            .map(BufWriter::new);
        let exact = flag(args, "--exact");
        if exact && backend {
            return Err("--exact drives the encoder; a backend never upscales".into());
        }
        let (gpu_time, copy_capture) = (flag(args, "--gpu-time"), flag(args, "--copy-capture"));
        if backend && (gpu_time || copy_capture) {
            return Err(
                "--gpu-time and --copy-capture drive the encoder; not with --backend".into(),
            );
        }
        let options = EncoderOptions {
            h264_profile: match option(args, "--h264-profile").unwrap_or("high") {
                "high" => H264Profile::High,
                "base" => H264Profile::Base,
                other => {
                    return Err(format!("unknown H.264 profile {other}: base or high").into());
                }
            },
            quality_vs_speed: option(args, "--qvs")
                .map(str::parse)
                .transpose()?
                .unwrap_or(0),
            display_remoting: match option(args, "--scenario") {
                None => false,
                Some("display-remoting") => true,
                Some(other) => {
                    return Err(format!("unknown scenario {other}: display-remoting").into());
                }
            },
            gpu_priority: flag(args, "--gpu-priority"),
            poll_events,
            vp_usage: match option(args, "--vp-usage") {
                None => VpUsage::Auto,
                Some("quality") => VpUsage::Quality,
                Some("speed") => VpUsage::Speed,
                Some(other) => {
                    return Err(
                        format!("unknown video processor usage {other}: quality or speed").into(),
                    );
                }
            },
            sdr_duplication: flag(args, "--sdr-duplication"),
            refinement: match option(args, "--refine") {
                None => Refinement::Auto,
                Some("on") => Refinement::On,
                Some("off") => Refinement::Off,
                Some(other) => {
                    return Err(format!("unknown refinement {other}: on or off").into());
                }
            },
        };
        if options.quality_vs_speed > 100 {
            return Err("--qvs must be 0..100".into());
        }
        let changes_encoder = option(args, "--h264-profile").is_some()
            || option(args, "--qvs").is_some()
            || options.display_remoting
            || options.gpu_priority
            || options.vp_usage != VpUsage::Auto
            || options.sdr_duplication
            || options.refinement != Refinement::Auto;
        if backend && changes_encoder {
            return Err(
                "--h264-profile, --qvs, --scenario, --gpu-priority, --vp-usage, --sdr-duplication and --refine build the encoder; a backend takes a session's settings"
                    .into(),
            );
        }
        let source = option(args, "--dump-source")
            .map(File::create)
            .transpose()?
            .map(BufWriter::new);
        let greys = flag(args, "--greys");
        if (source.is_some() || greys) && backend {
            return Err(
                "--dump-source and --greys read the encoder's input back; not with --backend"
                    .into(),
            );
        }
        let limits = Self {
            backend,
            grid,
            max_width,
            max_height,
            bitrate,
            frames,
            poll,
            pause_ms,
            exact,
            gpu_time,
            copy_capture,
            greys,
            options,
        };
        Ok((
            limits,
            Sinks {
                output,
                dump,
                source,
            },
        ))
    }
}
