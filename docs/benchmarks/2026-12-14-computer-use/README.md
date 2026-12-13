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
