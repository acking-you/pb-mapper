# Computer Use alongside a live viewer

Measured on an Apple M6, arm64 macOS 27.0, Rust 1.99.1 in release mode.
The loopback relay, host and viewers share a process. The synthetic host
returns one 4 KiB H.264 unit per capture at 1920 × 1080 and 60 Hz. The
viewer presents immediately. A pointer move is due every 4 ms. Each
measured window lasts five seconds. Each active still subscriber requests
a picture every 500 ms. The shared run starts with the agent moving,
then switches to the owner halfway through.

```sh
cargo run --release --locked -p pb-mapper-desktop --example host_send_bench
```

The [before](before.txt) run includes the agent activity indicator.
The [after](after.txt) run adds timed collaboration and focus validation.
Both show 60.0 video units per second throughout the cases they share.

| Case | Before, inputs/s | After, inputs/s | After, captures / pictures delivered |
| --- | ---: | ---: | ---: |
| Video | 0.0 | 0.0 | — |
| Video and pointer | 249.9 | 249.8 | — |
| Also an idle subscriber | 250.0 | 249.9 | 0 / 0 |
| Also a subscriber requesting stills | 250.1 | 250.1 | 10 / 10 |
| Shared input with stills | — | 249.7 | 10 / 10 |

The owner interrupted the agent with pause reason `Input`. An earlier
run exposed a false foreground change when a newer picture had been
produced while the viewer still presented the previous one. The host
now tracks the first picture of each uninterrupted foreground interval.

The counts measure scheduling with synthetic frames. They do not measure
GPU readback, hardware encoding, a physical Windows desktop or a wide
area network. The allocation totals include both viewers and the relay.

## Independent operator cursors

The same release command and synthetic setup measured the roster change
[before](operators-before.txt) and [after](operators-after.txt). Both
controllers in the two-viewer run send moves every 4 ms. A new viewer
also receives a coalesced roster, including the latest position for
each controller, up to once every 33 ms.

| Case | Before, units/s | After, units/s | Before, inputs/s | After, inputs/s |
| --- | ---: | ---: | ---: | ---: |
| Video | 60.0 | 60.0 | 0.0 | 0.0 |
| Video and pointer | 60.0 | 60.0 | 249.2 | 249.9 |
| Idle observer | 60.0 | 60.0 | 249.9 | 249.9 |
| Requested stills | 60.0 | 60.0 | 247.1 | 250.1 |
| Two controllers | 60.0 | 60.0 | 499.0 | 499.5 |
| Shared input | 59.8 | 60.0 | 248.6 | 249.7 |

Each run delivered ten of ten requested stills, made none for an idle
observer and paused the agent on owner input. The additional roster
costs processing. Across the entire two-controller harness, allocations
rose from 166.73 to 194.65 per video unit. These are single runs on
one machine. Small differences in throughput are within run-to-run noise.

## Optional file, chat and clipboard sharing

On the same Apple M6, arm64 macOS 27.0 and Rust 1.99.1, we ran the
release command above at `1c8f00e1` and again with sharing implemented
but switched off. Each cell gives the baseline followed by the new
measurement. The [full second run](exchange-disabled.txt) includes the
other workloads. These are single runs of the synthetic desktop path.

| Workload | Video units/s | Allocations/unit | Allocated bytes/unit |
| --- | ---: | ---: | ---: |
| Video | 60.0 → 60.0 | 18.89 → 18.88 | 40,256 → 40,256 |
| Video and pointer | 60.0 → 60.0 | 69.00 → 68.79 | 50,307 → 50,306 |
| Requested stills | 60.0 → 60.0 | 105.74 → 105.81 | 60,186 → 60,187 |
| Two controllers | 60.0 → 60.0 | 195.09 → 194.98 | 111,429 → 111,421 |

Median peer cursor latency was 160 µs before and 163 µs after. The
four workloads sustained the target frame rate in both runs. Active file
transfer throughput and performance over a wide area network were outside
this measurement.

## Active exchange, 2026-12-15

Measured on Apple M6, arm64 macOS 27.0 with Rust 1.99.1 in release mode.
The benchmark warms each case once, then counts allocations and reallocations
across the entire process. The remote path includes the loopback relay,
authenticated TLS connection, temporary files and both endpoints. Video
stays off. Each local snapshot contains 32 messages of 512 bytes each.
Each file case uploads and downloads 8 MiB with SHA-256 verification.

```sh
cargo run --release --locked -p pb-mapper-desktop --example exchange_bench
```

The same harness ran three times in alternating order on the initial
[PR implementation](exchange-before.txt) and [the revised implementation](exchange-after.txt).
The table reports the median of the three per-run means.

| Workload | Iterations per run | Allocations per operation before | After |
| --- | ---: | ---: | ---: |
| Host snapshot | 1,000 | 79.0 | 34.0 |
| Unchanged remote snapshot | 256 | 21.0 | 10.0 |
| Host file round trip | 8 | 126.2 | 87.2 |
| Remote file round trip | 8 | 2,813.9 | 2,538.4 |

The host returns a typed snapshot. Network calls reuse the header buffer
and borrow request strings. The bytes allocated during remote file transfers
remained similar. The loopback measurements do not predict internet throughput.

The [first-write rollback comparison](exchange-reservation.txt) uses the
same setup, with the two builds taking turns going first in seven pairs.
The baseline used the exchange code from `c3ebed94`. The revised build
releases the reservation if the first write fails or is cancelled. The
median host file round trip took 8.105 ms before and 8.115 ms after, with
87.2 allocations in both builds. The remote median was 32.024 ms before
and 32.670 ms after. Remote times ranged from 30.475 to 33.289 ms before
and 29.371 to 33.536 ms after. These runs show overlapping timings.

### Exchange with SSH unused

The [SSH profile comparison](exchange-ssh.txt) uses the machine, release
settings and workload above. Both v0.21.1 (baseline, 232014b6) and the build
with the OpenSSH proxy (current) ran three times with SSH disabled. Each
unchanged remote poll made 10 allocations totalling 1,135 bytes. The median
allocations per host snapshot (34) and per local file round trip (87.2)
also stayed the same. Remote file round trips averaged 2,538.1 to 2,546.4
allocations per run on the baseline and 2,541.1 to 2,553.6 on the current
build. This comparison covers the cost of sharing when SSH is disabled.

The second comparison in the same log repeats those six runs from the
proxy build (`proxy-37cb1fe0`) to the reusable local port build (`mapped`).
With SSH off, both still used 10 allocations and 1,135 bytes on unchanged
remote polls. The median remote file round trip was 37.085 ms before
and 36.930 ms after. The observed ranges overlap. Neither comparison
measures the speed of an SSH transfer.

## JavaScript upload memory, 2026-12-15

On the same Apple M6 and macOS 27.0, a fresh client process sends a
128 MiB zero-filled file with three trailing bytes to the synthetic desktop.
The gateway runs separately, built with Rust 1.99.1 using
`cargo build --release --locked -p pb-mapper --features computer-gateway --example computer_loopback`.
Each client reads the file back and verifies the SHA-256 digest.

The table shows the median of three alternating runs per implementation.
Sample `process.memoryUsage().rss` every 5 ms during `sendFile` and subtract
the reading just before the upload. The values are rounded to MiB. Sampling
can miss brief peaks, and the runtime can reuse or retain heap pages.

| Client | Original upload, MiB | Streamed upload, MiB |
| --- | ---: | ---: |
| Node.js 26.13.1 | 67 | 1 |
| Bun 1.3.9 | 316 | 22 |
| Bun 1.4.5 | 29 | 19 |

Node reuses a 1 MiB buffer after each write callback. Bun pulls separate
chunks from a Web stream because older implementations of `node:http`
can retain chunks after the callback has run. These figures describe the
client process only.

## Workbench activity, 2026-12-15

Apple M6, arm64 macOS 27.0, Rust 1.99.1 in release mode. The same example
ran on [2fa96f0b](https://github.com/acking-you/pb-mapper/commit/2fa96f0b9fc970ced506f5f8646195997494fd68)
and the revised implementation. Copy the example to the older checkout
before running it. [Raw measurements](activity.txt) include seven pairs of
runs, alternating which checkout ran first. Each value is the median of
the per-run means. Times cover the in-memory log and receipt operations
only. They exclude the tools themselves, serialization and network traffic.

```sh
cargo run --release --locked -p pb-mapper-computer-actions --example activity_bench
```

| Workload | Operations per run | Before, ns/op | Revised, ns/op |
| --- | ---: | ---: | ---: |
| Begin and finish one tool | 400,000 | 32.1 | 33.1 |
| Record one script with eight progress updates | 120,000 | 52.9 | 44.6 |
| Read a page of 64 events | 100,000 | 249.4 | 72.6 |
| Submit, update eight times, accept, finish and read a receipt | 102,400 | 733.7 | 570.9 |
| Four writers, two progress updates and one read per 100 tools per writer | 200,000 | 180.9 | 74.1 |

The last row divides wall time by the total number of tools across four
threads. Each writer has its own caller. A fresh ledger holds 128 distinct
IDs in each of 800 rounds of the receipt workload.

The driver previously embedded a 40-byte log. Its first event allocated
128 bytes in two allocations. The revised driver holds a 16-byte `OnceLock`
and allocates the shared 64-entry `ArrayDeque` on first use (5,680 bytes
including the `Arc` header). This costs more for a short history. After
warm-up, tool and script logging dropped from one allocation per event to
zero. The single-tool path took 1 ns longer in these runs. Reading a page
still allocates one output vector. Storing receipt IDs inline with
`ArrayString` reduced allocations from 1,746,400 to 210,400 across the
receipt workload, including map growth and two owned result strings.

Allocation counts came from separate runs with the workspace's
[allocator counter](../../../crates/pb-mapper-desktop/examples/video_bench/counting.rs).
Subtract `counting::now()` immediately before each workload from its value
immediately after. The final two lines report `size_of` and the separately
counted first use, wrapping each log in an `Arc` for the measurement.

[Three more runs of the exchange benchmark](exchange-ring.txt) compare
the same revisions after switching the chat history to a bounded ring.
Median host snapshot, unchanged peer snapshot and host file allocations
held at 34.0, 10.0 and 87.2 per operation. The remote file round trip
moved from 2,538.1 to 2,539.1 allocations per operation.

## Android accessibility snapshots, 2026-12-15

Apple M6, arm64 macOS 27.0, Rust 1.99.1 in release mode. This compares the
Rust backend at [c3ebed94](https://github.com/acking-you/pb-mapper/commit/c3ebed949187eb6a790d8d5e6d7a54899ff7722e)
with the shared snapshot store. No Android calls, JSON conversion, tree
traversal or UI rendering are timed. [Raw measurements](accessibility.txt)
give seven pairs of runs with alternating order. The table reports
medians of the per-run means and separate allocation counts.

| Retain actions for 300 nodes | Before | Revised |
| --- | ---: | ---: |
| Time per tree, ns | 3,430 | 344 |
| Allocations per tree | 301 | 1 |
| Bytes allocated per tree | 8,400 | 600 |
| Inline backend history, bytes | 40 | 152 |
| Controller machine, bytes before first tree | 1,912 | 2,248 |

Build a `DeviceTree` with 300 default nodes offering `Click`, `LongClick`,
`Select` and `ShowOnScreen`. Reserve a snapshot number, retain all nodes'
actions in order, and pass a reference to the store to `black_box`.
Warm up with eight trees, then repeat 20,000 times using the same input
tree through `black_box`. Count separately with the allocator above.
The original code cloned each list. The revised code collects one
`EnumSet<NodeAction>` per node into a single vector. Node positions and
the order in which the backend prefers actions stay the same.

The four-entry ring stores its slots inline, including the controller's
cached element bounds. This increases idle storage. Screenshot history
keeps its growable backing store because six empty capture slots alone
would reserve another 1,248 bytes per controller on this target.

## Viewer input checks, 2026-12-15

Apple M6, arm64 macOS 27.0, Rust 1.99.1 in release mode. The synthetic
H.264 desktop described above runs through a loopback relay. After a
presentation under control, wait two seconds for the video to settle and
alternate the order of the two reads over seven pairs.

```sh
cargo run --release --locked -p pb-mapper-desktop --example host_send_bench -- --input-state
```

[Raw measurements](input-state.txt) report process-wide allocation counts
and mean read times with the counting allocator enabled. Background video
and relay allocations can fall in either window. Each row below gives the
median of seven windows of 200,000 reads each.

| Call | ns/read | Allocations per window |
| --- | ---: | ---: |
| `Viewer::status` | 489.2 | 3,000,112 |
| `Viewer::input_state` | 23.4 | 0 |

For the controller measurement, use the first desktop capture from
`a_secure_desktop_falls_back_to_the_remote_desktop` in the computer-agent
integration suite. Warm up `Driver::capture_size` 100 times and time 100,000
calls with the same ID, passing the ID and result to `black_box`. A fresh
process starts the synthetic session for each run. Across seven alternating
pairs with the default allocator, the median cost fell from 697 ns on
[0cec2211](https://github.com/acking-you/pb-mapper/commit/0cec221170021cabf9bf27f2d3cd2a1c29ff11b0)
to 159 ns with the lightweight revocation check. These are local reads.
They exclude capturing the screen and transmitting an input.

## Waiting for a desktop screenshot, 2026-12-15

On the same Apple M6, arm64 macOS 27.0 and Rust 1.99.1, the release
build used the synthetic desktop, relay and controller from
`a_secure_desktop_falls_back_to_the_remote_desktop`. Both builds used
`Viewer::input_state` for control. The first checked for a new frame
every 25 ms. The second receives the latest frame from a Tokio watch
channel as soon as the picture thread reports presentation.

For each process, warm up with the initial fallback capture. Time eight
`Driver::screenshot(Default::default(), Via::Desktop)` calls with a
300 ms pause before each call, excluding the pause from the measurement.
Then time eight back-to-back calls. Check that each capture has a new ID
and is a 1600 × 900 JPEG. Run the builds in [alternating order](picture-wake.txt)
over seven pairs. Each number below is the median of seven per-process
means, in milliseconds per request.

| Request pattern | Poll | Watch |
| --- | ---: | ---: |
| Spaced | 26.782 | 12.758 |
| Back-to-back | 250.319 | 249.987 |

The host still coalesces requests for 12 ms and spaces capture batches
by 250 ms. Waking the reader early saves time between batches. The test
excludes real screen capture and internet latency.

## Command pipes, 2026-12-15

A temporary `shell_bench` example compared [the parent](https://github.com/acking-you/pb-mapper/commit/da078e3bd0484da68fffb1d5e2e9e56e90cc7c63) and the revised command runner in the same release binary. Apple M6, macOS 27.0 arm64, Rust 1.99.1, Tokio current-thread runtime. [Raw measurements](command-pipes.txt) contain seven pairs per workload, with the first implementation alternating after two warmups per implementation. Each cell is the median of the per-command means.

| Workload | Version | Wall time, µs | Allocation calls | Bytes requested |
| --- | --- | ---: | ---: | ---: |
| Small | Before | 1,566 | 382 | 74,395 |
| Small | Revised | 1,539 | 373 | 73,270 |
| Full pipes | Before | 2,020 | 407 | 2,328,235 |
| Full pipes | Revised | 2,054 | 383 | 2,216,171 |

Run 60 sequential `Shell::Sh` requests per small sample with `printf ok; printf err >&2`. For full pipes, run 12 direct requests per sample. The child reads 2,097,166 bytes from stdin and uses two threads to write 1,048,583 bytes to stdout and 1,048,587 bytes to stderr. Each stream repeats a different ASCII letter. Keep 8,192 bytes per output and check the retained content, omitted counts and exit status each time.

Count `System` allocations and reallocations in the parent process, including the cloned request, process setup and reply handling. Counts depend on the inherited environment. Bytes requested are cumulative, including the full new size of each reallocation. The child has its own allocator. Process startup and scheduling dominate these short runs. Both workloads used fewer allocations, and the full-pipe sample took slightly longer.
