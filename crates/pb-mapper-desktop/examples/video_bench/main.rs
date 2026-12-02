//! Capture and encode benchmark: `video_bench [seconds] [fps] [flags]`. Run it
//! with a visibly changing desktop, or with `--animate`. Static repeats do not
//! count as capture FPS. It measures capture and encode only, never network or
//! viewer presentation, and paces its submissions as the host's capture worker
//! does: the encoder never paces itself, and a tick that finds nothing new
//! stays armed and is asked again.
//!
//! - `--pattern-only`: animate the pattern window; no encoder runs here.
//! - `--animate`: animate the pattern window and encode it.
//! - `--backend`: drive the SDK backend instead of the encoder.
//! - `--grid`: pace on the even grid, as thread C did before it anchored
//!   ticks on presents (each consume undated), while still measuring the
//!   wait from each dated present: the baseline arm of a pacing comparison.
//! - `--pace 60,30,15,5`: encode `seconds` at each pace, at the nominal `fps`,
//!   and classify the encoder's rate model against the produced bitrate. It
//!   animates the pattern. The budget per frame (bitrate / nominal fps) must
//!   lie between the pattern's floor and its demand, about 50 and 90 kbit, or
//!   the content rather than the encoder decides the bitrate: the defaults
//!   here are 4 Mbit/s at a nominal 60 fps.
//! - `--dump <path>`: write `u32 BE length | access unit` records, the clip the
//!   synthetic test source plays. The pattern covers the whole display, so the
//!   clip holds pattern frames only, never desktop pixels.
//! - `--frames <n>`: stop after `n` access units.
//! - `--codec h264|h265`: the encoder; H.264 by default.
//! - `--exact`: encode exactly `--max-width` × `--max-height`, upscaling a
//!   smaller display, to measure a resolution this display does not have.
//! - `--noise`: cover the whole display with fresh noise every refresh, the
//!   worst case for an access unit's size. It is encoded with the desktop.
//! - `--bitrate`, `--max-width`, `--max-height`, `--output <raw Annex B>`,
//!   `--pause-ms` (encoder recovery probe), `--poll-us` (backend polling).
//! - `--poll-events`: build the encoder without its event watcher, so that
//!   its events are polled and it is drained every `DRAIN_POLL` while it
//!   holds units, as thread C drained every encoder before the watcher and
//!   still drains one that cannot be shut down: the baseline arm of an
//!   event comparison. Not with `--backend`.
//! - `--text`: cover the whole display with a still page of GDI text in
//!   several fonts, sizes and colours, painted once (and again only when
//!   Windows asks the window to repaint): a desktop of text, the content
//!   whose sharpness at a given bitrate the encoder settings below decide.
//!   After its first picture the encoder sees only the 250 ms repeats.
//! - `--still`: cover the whole display with one colour, painted once: a
//!   still desktop, whose capture calls, `AcquireNextFrame` calls and
//!   loop wakes per second are what a still screen with a viewer costs.
//! - `--spontaneous`: a pattern window that changes colour once a second,
//!   with no input: each change is the first present after stillness, whose
//!   wait to the submit that took it `after_still_present_to_submit_*`
//!   reports.
//! - `--greys`: cover the whole display with 16 still bands of grey, from
//!   black on the left to white on the right in steps of 17, painted once,
//!   and print a `greys` line: the mean luma of the middle of each band in
//!   the last picture the encoder was given, read back from the GPU, beside
//!   the studio-range luma the band's grey must become, and the largest
//!   difference. On a Windows HDR desktop, at each SDR content brightness,
//!   it shows whether SDR content arrives at the brightness it has on an
//!   SDR desktop; with `--sdr-duplication`, as before the tone map. Not
//!   with `--backend`.
//! - `--sdr-duplication`: duplicate the desktop in BGRA8 only, so that
//!   DXGI converts a Windows HDR desktop itself, as every capture did
//!   before the encoder tone mapped it: the baseline arm of that
//!   comparison, in the same build, which records what that conversion
//!   does on the device's driver. Nothing changes on an SDR desktop. Not
//!   with `--backend`.
//! - `--h264-profile base|high`: the H.264 profile asked for first (High by
//!   default, as a session: Constrained High, High, then Baseline where the
//!   encoder refuses them).
//! - `--qvs <0..100>`: `CODECAPI_AVEncCommonQualityVsSpeed` (0 by default,
//!   as a session).
//! - `--scenario display-remoting`: set `CODECAPI_AVScenarioInfo` to
//!   display remoting, which a session does not.
//! - `--gpu-priority`: raise the capture device's GPU thread priority and
//!   the process's GPU scheduling class to `HIGH` while the encoder lives,
//!   which a session does not. Run it beside a GPU-saturating 3D load, from
//!   an elevated prompt for the device priority, with
//!   `RUST_LOG=pb_mapper_desktop::session=info` to see what each call did
//!   (`desktop_gpu_priority`).
//! - `--dump-source <path>`: write the NV12 picture each submit gave the
//!   encoder, read back from the GPU (`height` luma rows, then `height / 2`
//!   rows of interleaved chroma, `width` bytes each, at the encoded size
//!   the `first_access_unit` line's `size` shows), one per submitted unit
//!   (`source_pictures`), so that frame n of `--output` decodes to frame n
//!   of this file unless the encoder discarded a late unit; the last few
//!   may still be in the encoder when the run ends. The reference for
//!   ffmpeg's PSNR and SSIM. Reading a picture back waits for the GPU, so
//!   time the encoder in a run without it. Not with `--backend`.
//! - `--gpu-time`: time the GPU work each submitted picture queues with
//!   D3D11 timestamp queries (a new picture's conversion, with its copy out
//!   of the duplication where there is one, or its HDR tone map, which is
//!   also timed apart; a repeat's copy of the last sample), read back once
//!   the GPU has them, and print a `gpu_time` line. A video processor on
//!   another engine of the GPU may not lie wholly inside the span; GPUView
//!   or PIX tells. Not with `--backend`.
//! - `--copy-capture`: copy each new picture out of the duplication before
//!   converting it, as a video processor that refuses the duplication's
//!   surface has it and as every picture was before direct conversion: the
//!   baseline arm of that comparison, in the same build (a repeat still
//!   copies the last sample). Not with `--backend`.
//! - `--vp-usage quality|speed`: ask the D3D11 video processor that scales
//!   and converts each picture for quality or for speed at every size,
//!   instead of a session's choice (speed, until a vendor earns quality
//!   where the picture is scaled down). Compare the two on `--text` at a
//!   downscaled size, with `--dump-source`.
//! - `--freeze <ms>`: with `--text`, scroll the page up 4 rows every
//!   display refresh, as a scrolled document, and freeze it `<ms>` before
//!   the run ends: every access unit collected after the freeze prints a
//!   `still_unit` line (its index in `--output`, ms since the freeze,
//!   bytes, whether it was a duplicate, a keyframe or a refinement repeat,
//!   and the QP the encoder says it coded it at, read for this run), and a
//!   `still` line sums them. With `--output` and `--dump-source`, decode
//!   the output and compare each unit after the freeze with the last new
//!   picture's source by ffmpeg's PSNR: how soon the frozen page
//!   converges. Not with `--pace`.
//! - `--refine on|off`: refine a still picture with a burst of repeats at
//!   the pace (`codec::refine`), or never (the liveness repeat only),
//!   instead of a session's choice (on only for an encoder a device run
//!   listed, none yet). Compare the two with `--freeze`.
//!
//! The encoder's read-back of its settings is printed as an
//! `encoder_opened` line (`desktop_video_encoder_opened`'s fields, and the
//! encoder's own H.264 SPS in hex as `encoder_sps`, to compare with the SPS
//! `--output` holds, which is the one sent), and each
//! unit's dwell in the encoder, submit to output, as `dwell_p50_ms` and
//! `dwell_p95_ms`; driving the encoder, so is the time from each dated
//! present to the drain that collected its unit (`present_to_output_*`,
//! which pairs units in order, so a run that discards a late unit, as
//! `--pause-ms` does, pairs the later ones wrongly). With `RUST_LOG` set,
//! as `pb_mapper_desktop::session=info`, the host's own events go to
//! stderr: `desktop_video_encoder_opened`, `desktop_h264_high_failed`,
//! `desktop_gpu_priority` and the rest.
//!
//! The loop waits as thread C does: until the next tick, the time the
//! encoder names (`idle_until`: the next repeat, or a retry while it waits
//! for an input request), the next drain of a polled encoder holding units
//! (or of one with an announced output still uncollected), or a wake from
//! the encoder's capture thread (each new picture, and the answer a held
//! repeat waits for) or event watcher (each output, and the input request a
//! waiting submit waits for), and at most 100 ms. The capture thread waits
//! for each present while the loop's tick wants a picture, so nothing polls
//! DXGI; a backend whose capture is pulled is asked again as thread C asks
//! it.
//!
//! It prints the largest keyframe and access unit, which `wire::MAX_PAYLOAD`
//! must hold. Driving the encoder, it also prints a `case=encoder` line: the
//! heap allocations and bytes the encoder's own calls ask for, and the time
//! and the cycles its thread ran in them, per access unit; and the median and
//! mean of each of a submit that converted a capture and of a drain that
//! returned a unit; a `capture` line: whether new pictures were converted
//! straight from the duplication's surface (`direct`), copied out of it
//! first (`copied`, where the video processor refused it) or tone mapped
//! from an HDR desktop first (`tone_mapped`), the display's SDR white
//! level read as the encoder was built for an HDR desktop
//! (`sdr_white_nits`), whether the
//! video processor was asked for quality, and the submits that repeated the
//! last picture by copying its sample, with their median and mean time,
//! whether the encoder refines still pictures (`refine`) and the repeats
//! that refined (`refined`, which leave the tick armed and count among the
//! polls); and
//! an `encoder_events` line: whether its events were
//! pushed or polled, the submits that found no input request (`waiting`, as
//! `Submit::Waiting`) and, pushed, how long each output waited from its
//! announcement to the start of the drain that collected it
//! (`have_output_to_collect_us`, counts per bucket, and the bucket that
//! holds the median). Either way it prints the capture calls per second,
//! and the polls among them: the calls that left the tick armed, having
//! found nothing new or, as `waiting` counts apart, an encoder that had not
//! asked for input yet; how often the loop woke (`loop_wakes_per_s`, thread
//! C's wakes) and how many of those an encoder event ended; and, with
//! thread C's own pacer anchoring each tick on the present it took (unless
//! `--grid`), the wait from a present to the submit that took it (p50 and
//! p95), the share of submits whose picture was dated, and the presents no
//! submitted picture showed (`coalesced_presents`: for each dated picture,
//! the presents it covers beyond one, as thread C's `coalesced_per_s`
//! counts them), and the same wait for the dated pictures presented at
//! least 250 ms after the one before (`after_still_present_to_submit_*`,
//! a change on a desktop that had been still). It also prints how long the
//! first access unit took from the start of the paced loop, and, driving
//! the encoder, what the duplication's first frame reported
//! (`first_acquire_*`), its capture thread's `AcquireNextFrame` calls
//! (`acquires`, `acquires_per_s`), and how long dropping it took at the end
//! (`drop_ms`: its capture thread's join, the encoder's shutdown and its
//! event watcher's join).
#[cfg(windows)]
#[path = "../probe_support/mod.rs"]
mod probe_support;
// The `--pace` classifier, shared with the macOS encoder's measurement test.
#[cfg(windows)]
use pb_mapper_desktop_codec::rate_fit;
// Thread C's capture pacer itself.
#[cfg(windows)]
#[path = "../../../pb-mapper-desktop-host/src/pacer.rs"]
mod pacer;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    bench::run()
}
#[cfg(not(windows))]
fn main() {}

/// The system allocator, counting each allocation and reallocation and the
/// bytes each asks for.
#[cfg(windows)]
mod counting;

/// The benchmark: its options, the paced loop and the report.
#[cfg(windows)]
mod bench;

#[cfg(windows)]
mod pattern;
