# Desktop viewer acceptance

The acceptance entry `ui/tool/desktop_viewer_acceptance.dart` runs the normal
`DesktopApi`, `DesktopStore`, viewer widget and native decoder against a
dedicated test host. Like the product UI, it requests control after a fresh
presentation when the host permits it; the entry itself generates no pointer or
keyboard input. It records one sample per second for the requested number of
seconds, disconnects with a thumbnail, and sends its report (schema 2, below)
back to the loopback bootstrap. The report holds counters and status, never
images, invitations or relay credentials.

The host defaults to view-only. Pass `--control` only against a benign target
you own. Never run the entry as the packaged application.

## Host setup

On the Windows host, from the repository root, in three terminals:

```powershell
cargo build --release -p pb-mapper-desktop --example deployed --example video_bench
target/release/examples/deployed.exe APP_CONFIG_PATH target/desktop-acceptance serve 600 --tcp --control --feedback-log
node scripts/test/desktop-bootstrap.cjs target/desktop-acceptance        # after "host_ready"
target/release/examples/video_bench.exe 300 60 --pattern-only            # moving content, 300 s at most
```

- `APP_CONFIG_PATH` is an existing local app configuration that may issue a
  dedicated expiring relay scope. Do not paste or log its contents. Only the
  generated temporary scope enters `controller.json`, and the host revokes it
  when it exits. Use a new output directory without a stale `stop` file.
- `--tcp` is a test override of the carrier and leaves the configuration
  unchanged. For a QUIC run, restart `deployed` **without** `--tcp`: it then
  uses the carrier of `APP_CONFIG_PATH`, which must be QUIC, so check that
  before the run. `controller.json` hands the carrier to the viewer.
- `--feedback-log` installs its own filter over the desktop crate's diagnostic
  targets, which carry no secret, and deliberately ignores `RUST_LOG`. Setting
  `RUST_LOG` has no effect.
- `video_bench --pattern-only` keeps its animation window topmost so the
  viewer cannot cover the source. It injects no input. A static desktop's
  liveness repeats are not unique desktop updates.

The bootstrap listens on `127.0.0.1:18747` only:

- `GET /controller.json` returns the host's setup to the viewer.
- `PUT /report` takes the viewer's report: at most 8 MiB, and it must parse as
  JSON. The bootstrap picks the name, writes `report-<n>.json` into the
  directory it serves, and prints `report_saved <path>`.

## Phone viewer

First build the Android FFI for the phone's ABI, from the repository root
([prerequisites](../../docs/ui-updates.md#local-android-build-and-recovery)).
`ui/native/android` is git-ignored and the APK packages whatever it holds: in a
fresh checkout the tool would ship without the library, and in an older one
with a stale library.

```powershell
cargo ndk -o ui/native/android -t arm64-v8a build -p pb-mapper-ffi --release
```

From `ui/`, build and install the tool:

```powershell
flutter build apk --release --split-per-abi --target-platform android-arm64 `
  --target tool/desktop_viewer_acceptance.dart `
  --dart-define=setupUrl=http://127.0.0.1:18747/controller.json --dart-define=seconds=120 `
  --dart-define=quality=balanced
adb install -r build\app\outputs\flutter-apk\app-arm64-v8a-release.apk
adb reverse tcp:18747 tcp:18747
```

Then start the installed app.

- The x86_64 emulator builds the FFI with `-t x86_64`, takes
  `--target-platform android-x64` and installs `app-x86_64-release.apk`.
- Build split per ABI, as the release does: a split APK's versionCode is the
  build number plus 2000 on arm64 or 4000 on x86_64 (2925 or 4925 at `+925`),
  as the product's is. A universal build carries the bare build number, and
  `adb install -r` refuses it over the product as a downgrade.
- Relay-only runs add `--dart-define=relayOnly=true`. `deployed` writes no
  `relay_only` into `controller.json`, so the define decides. A local
  `controller.json` may still override `relay_only` and `seconds` (15..1800)
  without a rebuild.
- An A/B run with LAN-first off sets it on the host: switching off *Try the
  local network first* in the app's Settings writes `lan_first: false` into
  its `config.json`, the `APP_CONFIG_PATH` file, which `deployed` reads only
  when it starts, so restart `deployed` after changing it (`host_ready` prints
  the value). `deployed` writes it into `controller.json` as `lan_first`, so
  the viewer runs the same arm and the report records it; the `lanFirst`
  define (default true) applies only to a `controller.json` without it.
  Editing `lan_first` in the local `controller.json` changes the viewer
  alone, and the report then records the viewer's value, not the host's.
- `quality` (`quality`, `balanced` or `smooth`) is a report schema 2 define;
  the Stage 1 tool, built from tag `ovh-g1`, ignores it.
- Two optional schema 2 defines label the report: `case` (for example
  `--dart-define=case=A`) and `host`, the host's GPU and display refresh,
  which a viewer cannot see (for example
  `--dart-define="host=RTX 5070 Ti, 60 Hz"`).
- At the end of the run the tool sends its report with
  `PUT http://127.0.0.1:18747/report` through the same `adb reverse`. Nothing
  is read from the app's private storage, so a release APK, which is not
  debuggable and cannot use `run-as`, works.
- The release build needs the pinned signing key
  (`ui/android/app/build.gradle.kts`). If it does not resolve, restore it (the
  build forbids generating a replacement), or build the acceptance APK with
  `--profile` (`app-arm64-v8a-profile.apk`). Only if that APK's signature
  differs from the installed product's does `adb install -r` need
  `adb uninstall com.pb_mapper.ui` first. Never answer any other failed
  `install -r`, a downgrade above all, with an uninstall: it deletes the
  phone's app data, and the relay credential and remembered computers with it.

Never install the tool as the product entry. Reinstall the product APK
afterwards.

## macOS viewer

Run `make build-pb-mapper-ffi-macos` at the repository root. From `ui/`,
build the acceptance entry in a separate checkout or build directory so its
bundle stays separate from the product:

```sh
FLUTTER_XCODE_ARCHS="$(uname -m)" FLUTTER_XCODE_ONLY_ACTIVE_ARCH=YES \
  ../scripts/build/flutter-macos.sh build macos --release \
  --target tool/desktop_viewer_acceptance.dart \
  --dart-define=setupUrl=http://127.0.0.1:18747/controller.json \
  --dart-define=maxFps=60 --dart-define=cycleWindow=true
open -n build/macos/Build/Products/Release/pb-mapper.app
```

For a view-only run on one Mac, serve the replay host below with
`--relay-only --view-only`. A native `desktop_host` on a loopback relay
can share a second display with Screen Recording permission. Leave control
off. The optional `cycleWindow` switch hides the desktop viewer after eight
samples and shows it again four samples later. Check `events` for pause and
resume and `summary.resume_picture_ms` for the return of a fresh picture.

The viewer presents through Flutter's texture; to compare with its own
Core Animation layer, build the same entry a second time with
`--dart-define=presenter=layer` and keep each bundle apart. The report's
`presenter` says which a run used. Each sample's `native` holds
VideoToolbox's own figures: the counts; `timings.decode`
(`VTDecompressionSessionDecodeFrame`, keyframes included) and either
`timings.present` (layer: the end of a picture's decode to the end of its
commit) or `timings.surface_consume` (texture: a picture's publication to
the compositor taking it), each `samples`, `mean_ms` and `max_ms` since the
timings began; `decoderCpuMs`, the CPU time of the texture's decoder threads,
which a reconnect's new thread adds to and which, with the layer, includes
the commits; `hardware`; `lowLatency`; and `refreshHz`, the display the
viewer window is on. With the layer, `presented` counts commits, so
`picture_latency_ms` ends earlier than with the texture: do not compare it
across presenters. Compare builds as on Windows below, with `decoderCpuMs`
gained per second in place of `decoderCycles`. Run with the display on and
the session unlocked: with the screen locked the texture path's Flutter
frames fell to about 5 a second after the first 30 s, while the layer kept
committing every picture.

The time from a picture's decode to the screen, which decides whether the
layer becomes the default, needs a trace: with timings on, which the tool
asks for, the runner marks each picture's `Decoded`, the layer's `Commit`
and the texture's `Consumed` as points of interest, with its generation and
frame. While a run streams, record the viewer's process with the display's
tracks beside them, at the display's top refresh and again at 60 Hz:

```bash
xcrun xctrace record --template 'Animation Hitches' \
  --instrument 'Points of Interest' --attach "$VIEWER_PID" \
  --time-limit 10s --output layer-144hz.trace
```

`trace-run.sh` in
[the layer presenter's record](../../docs/benchmarks/2026-11-24-mac-viewer-layer/README.md)
does this around one run and exports the marks. Then compare, for each
presenter, the time from each `Decoded` to the frame that showed it, with
`Metal System Trace` for WindowServer's GPU time. The layer becomes the
Mac's default only with a median lower by at least half a refresh at both
rates, a p95 no worse, and WindowServer's GPU time no higher.

The layer's **Sharpen enlarged picture** is set for a run by
`--dart-define=enhance=off|low|medium|high` (default `off`), which the
report repeats as `enhance`; each sample's `native.enhanced` gives the level
and size the metal layer drew at, and is missing while the content layer
showed the picture (a picture shown smaller than its own size, or a window
not visible). Build one bundle per level beside an `off` one, replay a
1920x1080 and a 2560x1440 text clip from `desktop_ui_host` into a viewer
made full screen, on a Retina panel and on a 4K or 5K display, at 60 and at
120 frames a second, and compare against `off`:

- `xcrun xctrace record --template 'Metal System Trace' --attach "$VIEWER_PID"`
  for the GPU time of the `upscale` and `sharpenImage` passes (or
  `sharpenPlanes` at 1:1) per picture, and WindowServer's;
- `timings.present`, which with the enhancement runs to its present, and
  the `Enhance` and `Commit` points of interest in Animation Hitches;
- `timings.decode` and the decoded and presented rates, which must not
  change: the decoder thread only hands the picture over;
- crops of the same text region in Screenshot.app at each level;
- a letterboxed viewer whose window height puts the picture's top edge on
  a half pixel (for 1920x1080 fitted 3024 pixels wide on a 2x panel, a
  picture area an odd number of pixels taller than 1701) beside one on a
  whole pixel: the crops must be equally sharp, since the metal layer goes
  on whole pixels;
- a pinch zoom, a pan and a window resize while the remote desktop is
  still, which must redraw the picture at its new size with nothing from
  the host and keep it as sharp.

## Windows viewer

Build the FFI library and helper with `scripts/build/pb-mapper-ffi-windows.ps1`,
then from `ui/`:

```powershell
flutter build windows --release --target tool/desktop_viewer_acceptance.dart `
  --dart-define=setupUrl=http://127.0.0.1:18747/controller.json --dart-define=seconds=120 `
  --dart-define=quality=balanced
```

The tool keeps its configuration in the app support directory's
`desktop-acceptance`, never in the app's own; `--dart-define=appDir=DIR` puts
it in DIR instead, for example a scratch directory beside the test relay's.
Launch it from its build directory. The report reaches the bootstrap directly
over loopback. Restore the normal entry before producing any product artifact:
`flutter build windows --release --target lib/main.dart`.

Each sample's `native` holds the Windows decoder's own figures: the counts;
`timings.surface_consume` (release to Flutter's acquisition) and
`timings.convert` (opening the decoded picture to the GPU finishing its copy,
the wait included), each `samples`, `mean_ms` and `max_ms` since the timings
began; `refreshHz`; `decoderCycles`, the decoder thread's CPU cycles since it
started (a reconnect starts a new thread); and `lowLatency` only where the decoder's codec API confirmed it. To
compare two builds, run the same case on the same machine with each and
compare, over the samples after the warm-up, `decoderCycles` gained per
second, each timing's mean between two samples (the change in
`samples * mean_ms` over the change in `samples`), `picture_latency_ms`, and
presented against received fps. Run DebugView (or a debugger) beside the
viewer: a decoder that stopped trusting the GPU's completion event says so
once, in a line starting `Desktop video: the GPU completion event`, and then
polls.

## Linux viewer

Build the FFI library (`cargo build --release -p pb-mapper-ffi`, copied to
`ui/native/linux/x64/`), then from `ui/`, once per presenter, each into a
bundle of its own:

```sh
flutter build linux --release --target tool/desktop_viewer_acceptance.dart \
  --dart-define=setupUrl=http://127.0.0.1:18747/controller.json \
  --dart-define=seconds=120 --dart-define=quality=smooth --dart-define=maxFps=120
# the same with --dart-define=presenter=plane, into a second bundle
```

The viewer presents through Flutter's texture; `presenter=plane` asks the
runner for its video plane under the Flutter view, and the report's
`plane` says whether the runner gave it (it refuses under
`FLUTTER_LINUX_RENDERER=software` and where its GL area does not realize;
`G_MESSAGES_DEBUG=pb-mapper-video` logs why, and the context it drew in).
Each sample's `native` holds the decoder's counts, `timings.decode`,
`timings.convert` and `timings.surface_consume` (`frame_ready` to the
texture's `populate`, or to the plane's render taking the picture),
`refreshHz`, `dmabuf` and `videoconvert`; with the plane also
`refreshIntervalMs`, the refresh interval GDK's recent frames carry,
`planeIntervalP50Ms` and `planeIntervalP95Ms`, the intervals between the
frames that drew a newer picture, `planeFilter`, the filter its last draw
scaled the picture with, and, on desktop GL 3.3 or later,
`planeScaleGpuP50Ms` and `planeScaleGpuP95Ms`, the GPU time of those
draws. Without `refreshIntervalMs` no frame
carried one, as on an X11 desktop whose compositor reports no frame
timings, where GDK paces the window at 1/60 s whatever the monitor. On
Wayland GDK puts its own 1/60 s (16.667) for an output whose mode it does
not know, so there the plane's intervals, not this figure, say how fast it
drew.

The plane becomes the Linux default only after these runs, before and
after, each on an Intel iGPU and an NVIDIA desktop, under GNOME Wayland,
KDE Wayland, GNOME X11 and Xfce X11, on a 60 Hz and a 144 Hz monitor, at
1080p with Balanced and Smooth (`maxFps` 0 and 120), against
`desktop_ui_host` or a real host:

- `presented_fps` and `picture_latency_ms` p50 and p95, native presented a
  second, `timings.surface_consume`, the plane's intervals and
  `refreshIntervalMs`;
- CPU per thread with `pidstat -t -p <pid> 1` (the GTK thread, Flutter's
  raster and UI threads, the decoder) and the GPU with `intel_gpu_top` or
  `nvidia-smi dmon`;
- the picture itself: placed where the texture was through pan, zoom,
  1:1 and a resize, the cursor and overlays over it, a click on it, the
  reconnect's grey still, and no video during a route transition;
- a covered window for 10 s, then the window on another workspace for
  10 s: no keyframe requests in the viewer's trace, no `No video for 5 s`
  reconnect, and receipts continuing;
- the UI thread as a separate A/B: the plane bundle run with and without
  `PB_MAPPER_UI_THREAD=separate` under Dart load (the quality panel open,
  panning continuously), keeping the separate thread only if the plane's
  p95 interval improves, and checking the tray menu and window moves with
  it;
- the texture bundle against one built before the plane: typing, an input
  method's preedit, a window drag and resize, and the tray menu, since
  every Linux build now puts the Flutter view in a `GtkOverlay` over the
  hidden plane.

The plane's scaling
([its record](../../docs/benchmarks/2026-11-24-linux-plane-scaling/README.md)
ran only on a Mac's OpenGL) needs its own runs, on the plane bundle built
once with `--dart-define=enhance=off` and once with `high` (the report
repeats it as `enhance`), against a `desktop_ui_host` text clip or a real
host showing text, on an Intel iGPU and an NVIDIA desktop:

- a 1440p or 4K picture in a window sized for 0.375x, 0.5x and 0.75x, and
  a 1080p one zoomed to 1.5x and 2x and full screen on a 1440p or 4K
  monitor, with `planeFilter` in the samples saying which filter drew;
- screenshots of the same region at each, with `grim` on Wayland or
  `import -window root` on X11, side by side, and their SSIM against a CPU
  Lanczos-3 reference of the same host frame (`plane_reference.h` has one);
- `planeScaleGpuP50Ms` and `planeScaleGpuP95Ms` beside `intel_gpu_top` or
  `nvidia-smi dmon`, off against high;
- presented fps and `planeIntervalP95Ms` at 120 frames a second, which the
  filters must leave unchanged;
- a pinch zoom, a pan and a resize while the remote desktop is still,
  which must redraw at the new scale with nothing from the host.

A 240 fps camera filming a flashing pattern on both screens gives the time
from glass to glass, optionally. Record the runs under `docs/benchmarks/`
with the machine, the compositor and the monitor.

## Pointer shapes and keyboard against a safe host

To check pointer shapes and the keyboard on a real screen, the host must not
be the viewer's own desktop: a viewer controlling the computer it runs on feeds
back into itself. `desktop_ui_host` hosts a recorded clip instead, on a relay in
its own process, and prints every input it applies (`host_input …`, physical
keys as `usage=0x…`) and every pointer shape it reports (`host_shape …`). The
shape follows six vertical bands, left to right: arrow, I-beam, resize
(top-left to bottom-right), hand, a custom checkered disc and the busy
hourglass, which a Mac viewer, having no busy pointer of its own, shows as
the host's bitmap. Make an all-IDR clip whose picture labels the bands, start
the host, and serve its `controller.json` with the bootstrap:

```powershell
ffmpeg -f lavfi -i "color=c=0x202020:s=1280x720:r=30:d=4" -c:v libx264 -profile:v baseline `
  -pix_fmt yuv420p -bf 0 -x264-params keyint=1:min-keyint=1:scenecut=0:repeat-headers=1:aud=1 `
  -f h264 target/desktop-ui/clip.h264
cargo run -p pb-mapper --features desktop --example desktop_ui_host -- `
  --clip target/desktop-ui/clip.h264 --dir target/desktop-ui --relay-only
node scripts/test/desktop-bootstrap.cjs target/desktop-ui
```

- `--relay-only` keeps the host and the viewer on the relay, which listens on
  loopback only, so no firewall prompt appears.
- `--no-shapes` hosts without `cursor_shape`, as a 0.11 host does.
- `--macos` lists `os_macos`, so a Windows viewer offers "Ctrl acts as Cmd".
- On the Android emulator, `adb reverse` both the bootstrap port and the relay
  port that `host_ready` prints. The tool shows the touch viewer there, as the
  product does on a phone.
- The tool requests control itself; pointer and keys come from the person (or
  a driver) at the viewer, never from the tool.
- Create `target/desktop-ui/stop` to end the host.

## After a run

Create `target/desktop-acceptance/stop` and let the host exit normally. It
revokes its scope and removes `controller.json`. Stop the bootstrap and close
the viewer. Keep each `report-<n>.json` with the host `feedback` log of its
case. Never publish the bootstrap directory or a controller setup alongside
the reports.

Record with every case the build, quality preset, both refresh rates, the host
GPU, the phone, its decoder, temperature and the network. A schema 2 report
carries all of them but the host's, which the `host` define supplies. Where
the report's battery temperature is null (Android may refuse an app the
sensor), read it before and after the run with
`adb shell dumpsys battery` (`temperature` is in tenths of a degree).

## Report schema 2

One JSON object:

- `schema` (2), `case`, `quality`, `relay_only`, `lan_first`, `decoder_hints`,
  `presenter` (`texture`, or the `layer` or `plane` a build asked for),
  `plane` (whether the Linux runner gave its plane), `transport`, `seconds`,
  `warmup_seconds` (5).
- `build`: the app version, build number and mode (`release`, `profile` or
  `debug`).
- `device`: the OS and its version, processors, the display refresh rate
  and, on Android, the manufacturer, model and SDK level.
- `network`: the interface names (never addresses) and `type`, the first of
  `wifi`, `ethernet` and `cellular` among them.
- `host`: the `host` define, plus the `rate_model` (and `gop` when the
  viewer status carries it) from the last sample. The host's
  `desktop_feedback_interval` log has `gop` and stays the authority for
  host-side values.
- `decoder`: the viewer status's decoder (`name`, `hardware`, `state`) at
  the end.
- `battery_celsius`: `start` and `end`, or null.
- `connect_ms`: from the connect to the first live picture.
- `disconnect`: whether the picture was `fresh`, `disconnect_ms` (the
  thumbnail and the disconnect together), and whether the thumbnail was
  written and its size (D23: at most 300 ms, never blocking).
- `samples`, one per second: `elapsed_us`, the store's `phase`,
  `reconnect_attempt`, `failure`, the app `lifecycle`, `status` (the
  `viewer_status` exactly as Rust reported it: state, `stats` with
  `presented_fps`, `received_fps`, `picture_latency_ms`, `rtt_ms`,
  `adaptation`, `rate_model`, `fps_cap`, `keyframes`, `keyframes_requested`,
  `backlog_drops`, `present_interval` with its p50/p95/p99/max and the session
  totals `gaps_100`/`gaps_250`, and `decoder`), `native` (the native
  decoder's own counters, where there is one; on Android also `credits`, the
  pictures released to the texture and not yet consumed, at most two, and
  `refreshHz`, the display mode the window asks for while video shows; on
  Windows also the timings, `refreshHz`, `decoderCycles` and `lowLatency`
  that [Windows viewer](#windows-viewer) lists; on macOS the timings,
  `decoderCpuMs`, `hardware`, `lowLatency` and `refreshHz` that
  [macOS viewer](#macos-viewer) lists; on Linux the timings, `refreshHz`,
  `dmabuf`, `videoconvert` and the plane's figures that
  [Linux viewer](#linux-viewer) lists) and
  `flutter`: the frame timings Flutter reported in that second (it batches
  them about once a second), with the frames whose build or raster took
  longer than one refresh interval as `over_budget`.
- `events`: each phase change (with its failure code), each app lifecycle
  change, and after each return from the background `resume_picture_ms`, the
  time to the first new presented picture read from the view leaf (null
  when none came within 10 s): case E.
- `summary`: the perf 11.4 measures over the samples after the warm-up, with
  no verdict. Presented and received fps, latency and RTT as p50/min/max over
  live seconds; the worst `present_interval` percentiles; the rise of
  `gaps_100` (also per minute), `gaps_250`, `keyframes`,
  `keyframes_requested`, `backlog_drops` and `dropped_frames` (counted across
  reconnects); the seconds in each `adaptation` and `fps_cap`, and degraded;
  the resolutions seen; reconnects; the resume times; and the Flutter frame
  totals.

## Stages

Stage 1 needs the report schema 1 tool and the old app pipeline, which exist
only at tag `ovh-g1`. Build its tool in a checkout of that tag with the
commands above, the FFI build first, so the APK carries that tag's library;
the tag's build number is also 925, so it installs with `-r` over a product of
build 925. Stages 2 and 3 use this tree's schema 2 tool, which replaces it.

### Stage 1: the old pipeline on the new core

The phone runs the old app pipeline, with the schema 1 tool, against the
rewritten Rust core.

- Case A: direct Wi-Fi, 60 Hz phone.
- Case B: relay only (`relayOnly=true`), over TCP (`deployed --tcp`), then over
  QUIC (`deployed` restarted without `--tcp`).

Look for: no "burst, stall, burst" (no gaps over 250 ms while the RTT is
stable), skipped capture ticks without a pause, and a resolution that never
changes. This stage is evidence, not pass or fail.

### Stage 2: smoke on both viewers

On the phone and on a Windows viewer:

- connect;
- take control, and move, click and type;
- background or minimise for 10 s, then resume: a picture within 1 s and no
  reconnect. On Windows also hide to the tray with the close button and
  restore;
- on the phone, background for 60 s and for 5 min and note whether Android
  froze the app (it then reconnects once on resume);
- toggle Wi-Fi: it reconnects, and the last picture stays grey under the
  reconnect pill;
- disconnect while `video_bench` animates: the thumbnail file is written on
  both platforms.

Also confirm that the native single-instance tokens match in the debug log.

### Stage 3: full acceptance

The pass criteria are proposals; the owner decides. The owner accepted
fluidity on 2026-11-10, on their own use of the stage7 build, which lifted
PR #51's merge block.

1. Performance:
   - A: direct Wi-Fi, Balanced, 60 Hz: presented fps p50 ≥ 55, interval p95
     ≤ 25 ms and p99 ≤ 50 ms, no gap over 250 ms, latency p50 ≤ 80 ms, plus
     one camera check (20 readings against the host's "Unique desktop
     presentation N").
   - B: relay over TCP and over QUIC: ≥ 30 fps, no burst-stall.
   - C: cellular.
   - D: Smooth and Quality, and a Windows viewer at the display refresh.
   - E: background 10 s, then resume, five times, then once each for 60 s and
     5 min. Without a freeze: a picture within 1 s and no reconnect. After a
     freeze: one immediate reconnect and a picture within 3 s. Always at most
     two IDRs per resume, and no input replay.
   - F: decoder hints (low latency, realtime priority, the highest operating
     rate, 60 fps) on versus off: A, then A again with `deployed … serve
     --no-decoder-hints`, which writes `decoder_hints: false` into
     `controller.json`; no rebuild. The report's `decoder_hints` is the arm
     asked for and each sample's `native.lowLatency` the one that ran (always
     false before Android 11, which has no low-latency hint). A hinted start
     that fails for any reason is retried once without the hints, and a
     hinted decoder that fails before its first picture leaves them off for
     its successor, so a false `lowLatency` on the hints-on arm needs
     logcat's `PbDesktopVideo` warning to say why.
   - G: UAC prompt, lock screen and Win+L through the helper.
   - H: RustDesk side by side.
   - I: `video_bench --pace 60,30,15,5` and `video_bench 60 60` on each host
     GPU.
2. Windows chrome: at 100, 125 and 150 % scaling, maximised and restored, the
   close button sits flush in the window's top-right corner, as tall as the
   page's title bar; its hover red reaches both edges with no fringe, no
   backdrop shows around the three buttons, and the glyphs are crisp. With a
   dialog open the buttons stay undimmed and still respond; switching pages
   never moves or fades them, and neither does finishing first-run setup or
   moving the window to a monitor of another scale; their glyphs dim while
   another window is active. At the narrowest window (720 px) while viewed,
   the capsule's dot menu opens over the buttons, no hover grey paints over
   it, and Disconnect viewer responds right up to its top edge. A restored
   window resizes from its top edge, over the buttons too, and still drags
   just below it. Win+Z opens Snap Layouts for the window (hovering Maximize
   does not; that is a known gap). The icons look right on every page.
3. Navigation: six rail entries; five bar entries on the phone; Logs is
   reachable from Settings, and its back button returns.
4. Host (Windows):
   - on the Remote desktop page, the round button at the end of the title
     bar opens its orbit (Share this computer, AI agents, Add computer, each
     with its state); Escape, the barrier and the lit orb close it;
   - from **Share this computer**, enable remote control, through UAC and
     the helper; the button then wears its green ring;
   - view only versus view and control;
   - copy the invite; the QR shows and hides, and hides when you close the
     card;
   - Make view-only takes effect live;
   - the sharing capsule (Disconnect viewer, Stop sharing) appears while
     viewed and stays reachable over a dialog and in a full-screen viewer;
     the tray offers both;
   - hide the window to the tray and connect from the phone: the tray shows
     the active icon and "Someone is viewing this computer", and the window
     comes back without taking focus, showing the capsule;
   - while the phone is on "Back to list", the capsule, tray and host card say
     "Connected · paused"; after 10 min the phone ends the session and a
     second viewer can connect;
   - with the background host configured, the display picker and rename are
     disabled with "Stop background sharing to change this";
   - an outdated helper offers "Update".
5. Add a computer:
   - phone: scan the QR; deny the camera once (paste still works);
   - desktop: paste; a setup string is rejected with its message;
   - Remember is on; connect, disconnect (the thumbnail is written), restart
     the app: the computer is still listed with its online dot and thumbnail,
     on Android and on Windows;
   - Forget removes it and its thumbnail;
   - Android backup excludes the secrets: with the local transport
     (`adb shell bmgr transport com.android.localtransport/.LocalTransport`),
     `adb shell bmgr backupnow com.pb_mapper.ui`, then uninstall, reinstall and
     restore (`adb shell bmgr restore`): the restored app has no relay
     credential, no tunnels and no remembered computers.
6. Desktop viewer:
   - the toolbar pins, and unpinned it collapses 2 s after the pointer leaves;
   - full screen, entered from a restored window and from a maximised one:
     the viewer's title bar and the caption buttons hide together, and come
     back together on leaving it. `window_manager` 0.5.1 on Windows reports
     entering full screen only from a maximised window (`WM_SIZE` with
     `SIZE_MAXIMIZED`), so from a restored one both may stay over the
     picture; if they do, record it, and the fix is one full-screen state
     that the viewer sets after `setFullScreen` and the title bar, the
     caption buttons and the fallback layer all read;
   - Display: fit or original, quality presets live, no reconnect;
   - Shortcuts: Win+D, Alt+Tab, Ctrl+Shift+Esc, Win; Win+L locks;
     Ctrl+Alt+Del is shown as unsupported;
   - the six overlays: Wi-Fi off gives reconnecting; a host lock gives the
     secure desktop;
   - a German keyboard layout keeps AltGr characters; Ctrl+S, Alt+F and Win+E
     work;
   - with a Russian host layout, Ctrl+C, Ctrl+V and Win+E still work and type
     no stray letters; the same for a latched Ctrl+C from the phone's
     modifier bar.
7. Mobile viewer:
   - landscape lock; on a tablet, a rotation keeps the zoom and the point at
     the centre;
   - over a white page, fitted and zoomed in, the gutter controls, the dark
     strips, the trackpad ring and the joystick's ring and ball stay legible,
     the ring and ball as clearly over a strip as over the picture; zoomed
     in, every edge of the picture (the Start button's corner included) pans
     clear of the strips; direct touch ignores a finger landing on a strip;
   - trackpad mode by default: a tap clicks at once; a long press (500 ms)
     gives a haptic and a ring, and lifted inside the dead zone it
     right-clicks on release; a long press then a push scrolls at the pointer
     on both axes, the ball pushed up scrolling the page up as autoscroll
     does, slowly just past the dead zone and fast at the ring, and the lift
     ends it without a click; in direct touch the same push scrolls the
     window under the press point; a second finger ends the burst and pans;
     double-tap-and-hold drags (an Explorer icon moves, it does not open);
     three fingers still scroll, as a fallback; two fingers pinch and pan
     locally;
   - modifier bar: Ctrl one-shot, lock and release; the latches clear when the
     app goes to the background;
   - the soft keyboard keeps zoom and offset;
   - the minimap shows; the virtual mouse works in direct mode; the gesture
     sheet shows once;
   - the IME works on Samsung and Gboard; deleting a long word or a selection,
     and pasting a paragraph, keep control.
8. Compatibility (ALPN `pb-mapper/desktop/2`): the new viewer against a PR #51
   host ends on the "update pb-mapper" message; a PR #51 viewer against the
   new host fails at the TLS handshake, never mid-session.
9. Picture size and remote resolution. These change the host's display mode:
   run them on a VM or a host whose owner agreed, never on a computer you do
   not own.
   - Default: with no resolution chosen, the quality panel shows the host
     display's own size (a 2560×1440 host is sent 2560×1440, not 1080p); on
     a phone whose H.265 decoder stops at 1080p, the codec stays H.265 and the
     picture is 1080p; the Display menu says how large the default goes.
   - The phone viewer has no Remote resolution. On the desktop viewer it
     appears only while controlling a Windows host, and lists that display's
     modes and Fit local.
   - Fit local changes the host's display within 3 s, without a reconnect;
     the host card says the resolution was changed and offers Restore, which
     works without control. Original puts it back.
   - Disconnect, Stop sharing and Make view-only each put it back; Release
     control, Back to list (paused) and a fresh grant keep it.
   - Change the host's resolution in Windows Settings while fitted, then
     disconnect: the owner's choice stays.
   - With Fit local chosen on a remembered computer, reconnect: it is applied
     again once control is gained. A chosen fixed size is not remembered.
   - End the host app from Task Manager while fitted, then start it again:
     the display is back at its own mode once the app is open again.
   - `display_mode_probe <config.json>` (built with
     `cargo build --release -p pb-mapper-desktop --example display_mode_probe`,
     against a local relay with a throwaway key) first replays a journal an
     interrupted run left, then records every display's mode, runs Fit local
     with Original, disconnect, revoke and a killed host, checks each display
     is back after each, and prints the modes before and after, the input
     messages it sent (0) and `display_mode_probe passed`. Fit local always
     changes the mode (on a 1920x1080 display, the largest smaller mode). On
     a failure or Ctrl-C it kills its child host and waits for the ordinary
     desktop to put every display back. `--list` only prints the modes, and
     `--restore` puts every display back. Add
     `--owner-change --fullscreen-check` only in the VM, and record the
     `CDS_FULLSCREEN` line.

Secure-desktop and UAC acceptance of the helper is a separate matrix in
[windows-helper-acceptance.md](windows-helper-acceptance.md).

## Recorded evidence and its limits

The older Windows revision's 89.58 FPS direct 1080p run and the reviewed 85.19 FPS
run retain their counters and binary hashes under `docs/validation/`; neither
certifies the current package. Build 922's recent 69–77 FPS self-view observation
was not a controlled 90 FPS benchmark.

The approximately 120-second Android 36 x86_64 / 60 Hz / RTX 5070 Ti host-OpenGL
baselines are `target/issue50-922/direct-window8-ack33.json` and
`target/issue50-922/relay-window8-ack33.json`. They measured 17.78 / 15.94 native
presented FPS, zero reconnects, SDK drops or native recoveries, and mean Surface
release-to-consume times of 48.42 / 50.53 ms. These used the eight-frame window
and 33 ms ACK interval before the later congestion-mean revision, so a final
revision needs its own measurements. They establish neither physical-phone
60 FPS nor a fixed emulator FPS limit.

Separate build 922 checks passed installed-UI exit/relaunch and Stop/Enable with
the service still Running/Automatic and the same freshly copied invitation.
The final protected installation subsequently passed hash matching, upgrade
restart, normal-UI direct/relay viewing and persistent Stop across UI restart.
A separate FFI viewer received direct/relay video while the test UIs were absent;
it used a TCP relay carrier and simulated H264 ACKs, not native presentation.
Build 922's Android VM run of the PR #51 touch and trackpad gestures, since
replaced, reached an owned Windows input target; text and scrolling also
passed. The current gestures are Stage 3, item 7. OS reboot, standalone SCM
restart, physical-phone and secure-desktop/UAC control remain unverified. See
[the current evidence summary](../../docs/remote-desktop.md#measurements-and-remaining-acceptance)
for the environment, provenance and remaining acceptance boundaries.
