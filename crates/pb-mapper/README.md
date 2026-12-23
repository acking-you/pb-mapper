# pb-mapper

Client SDK for [pb-mapper](https://github.com/acking-you/pb-mapper): publish a
private TCP/UDP service with `register` and reach it on a local port with
`connect`. Every connection goes peer to peer over QUIC when the networks allow
it and falls back to the relay before any byte is sent when they do not.
Reconnection, DNS refresh and recovery after network changes are automatic.
With the `desktop` feature it also shares and views a remote desktop over the
same relay ([Remote desktop](#remote-desktop)).

```toml
[dependencies]
pb-mapper = "0.22"
tokio = { version = "1", features = ["full"] }
```

```rust,no_run
use pb_mapper::{Client, ClientConfig, ConnectRequest, RegisterRequest, Transport};

# async fn example() -> pb_mapper::Result<()> {
let client = Client::new(ClientConfig {
    server: "relay.example.com:7666".into(),
    credential: "pbmt1_...".into(),
    keep_alive: true,
    namespace: None,
})?;

// Publish a local service...
let registration = client
    .register(RegisterRequest {
        key: "web".into(),
        local_addr: "127.0.0.1:8080".into(),
        transport: Transport::Tcp,
        codec: false,
        force_namespace: false,
    })
    .await?;
registration.wait_ready().await?;

// ...and reach it on a local port, direct first.
let connection = client
    .connect(ConnectRequest {
        key: "web".into(),
        local_addr: "127.0.0.1:9090".into(),
        transport: Transport::Tcp,
    })
    .await?;
connection.wait_ready().await?;

connection.stop().await?;
registration.stop().await?;
# Ok(())
# }
```

Requires a Tokio runtime. The `pb-mapper` CLI and relay live in the
`pb-mapper-cli` package.

## What the SDK covers

| Need | API |
| --- | --- |
| Publish / reach a TCP or UDP service | `Client::register`, `Client::connect`, `Transport::{Tcp, Udp}` |
| Choose the path | `RegisterOptions { allow_direct }`, `ConnectOptions { path: PathPolicy::{Auto, RelayOnly} }` |
| Ask the router to map the direct port | `port_mapping: PortMapping::{Auto, Always, Off}` in either options; `Auto`, once punching fails, by default |
| Try a shared Wi-Fi or LAN first | `lan_first` in either options, `true` by default; `false` probes in the peer's order and waits for nothing, while the LAN is still reported |
| Carry a LAN path over TCP | `ConnectOptions { lan_transport: LanTransport::Tcp }`, `LanTransport::Quic` by default; the publisher serves it unless `RegisterOptions { lan_tcp: false }`; a path across the internet is always QUIC |
| Reclaim abandoned TCP data connections | `register_with_idle_timeout`, `RegisterOptions { idle_timeout }` |
| Listen to a tunnel | `subscribe()` for status, `subscribe_events()` for every event as it happens, `subscribe_metrics(every)` for sessions, bytes per path and round trips as they change, `diagnostics()` for a snapshot |
| Watch the relay carrier | `Client::relay_diagnostics`, `Client::subscribe_relay_metrics(every)` |
| Wake recovery after a network change or resume | `Client::notify_network_change` |
| Inspect a namespace | `list_keys`, `service_status`, `sessions`, `remote_id` |
| Manage credentials (administrator key) | `admin()`: `issue_key`, `show_key`, `reveal_key`, `renew_key`, `revoke_key`, `list_keys_all`, `gc_keys`, `auth_status` |
| Operate the relay | `admin()`: `list_services_all`, `list_connections_all`, `retire_connections`, `set_legacy_protocol`, `rotate_root_key_to_file` |
| Operate a computer or serve agents | [Computer use](#computer-use) |
| Share or view a remote desktop | the `desktop` feature: [Remote desktop](#remote-desktop) |

Each row has a runnable example in
[`examples/`](https://github.com/acking-you/pb-mapper/tree/master/crates/pb-mapper/examples);
`cargo run -p pb-mapper --example quickstart` runs a relay in-process, so it
needs no setup.

| Example | Shows |
| --- | --- |
| [`quickstart`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/quickstart.rs) | An embedded relay, a published echo service, a direct round trip, and the path it took |
| [`register_tcp`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/register_tcp.rs) / [`connect_tcp`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/connect_tcp.rs) | The two ends of a TCP tunnel, with the live direct/relay split |
| [`udp`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/udp.rs) | Both ends of a UDP tunnel, such as a game server |
| [`path_options`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/path_options.rs) | `allow_direct: false`, `PathPolicy::RelayOnly`, idle deadlines |
| [`port_mapping`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/port_mapping.rs) | `PortMapping::{Auto, Always, Off}`: the punch that failed, the router found, the lease and its renewals |
| [`watch_events`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/watch_events.rs) | Status stream, event history, live direct stage, JSON diagnostics |
| [`status`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/status.rs) | Services, control connections and sessions in a namespace |
| [`admin_credentials`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/admin_credentials.rs) | Issue, show, reveal, renew, list, revoke and collect credentials |
| [`admin_inventory`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/admin_inventory.rs) | Every tenant's services and connections, retiring stuck ones, root-key rotation |
| [`remote_control`](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/remote_control.rs) | The agent-harness pattern: one credential per session, isolated, revoked at the end |

The remote desktop's examples are [below](#remote-desktop).

## Paths

When hole punching fails, a tunnel asks this network's router to map its
direct UDP port, with PCP, NAT-PMP or UPnP, and offers the mapped address to
later sessions: `PortMapping::Auto`, the default in `RegisterOptions` and
`ConnectOptions`. Where punching works the router is never asked. `Always`
asks from the first direct session on, and `Off` never does. A mapping never
holds a session up, is renewed while the tunnel runs and released when it
stops, and is ignored while the tunnel keeps to the relay; a router that maps
nothing leaves direct and the relay fallback as they were. It needs the
`port-mapping` Cargo feature, on by default: without it `Auto` never asks and
`Always` is refused. `diagnostics().port_mapping` says where it stands
(`standby` until a punch fails); `active` stays true while a renewal is pending
or has failed, until the lease expires. `cargo run -p pb-mapper --example
port_mapping -- connect web 127.0.0.1:9090` prints each step, through the
release when it stops.

`subscribe_events()` yields the outcomes the tunnel kept
(`diagnostics().events`), then every event as it happens, until the tunnel
stops and its cleanup, the mapping's release included, has reported:

```rust,ignore
let mut events = connection.subscribe_events();
while let Some(event) = events.recv().await {
    match event {
        Ok(event) => println!("{}", serde_json::to_string(&event)?),
        // Fell more than 128 events behind; the snapshot is current.
        Err(lagged) => eprintln!("{lagged}: {:?}", connection.diagnostics()),
    }
}
```

Besides the outcomes, a stream carries the steps that lead to them: relay
phases, direct stages and attempts given up, sessions opening and closing
(each closing with its duration and bytes), a LAN found and a LAN missed,
and each change of the port mapping. `release_sent` is a PCP or NAT-PMP deletion the router does not
acknowledge; `released` is one UPnP confirmed. Each subscriber reads at its
own pace, and none keeps the tunnel alive. `TunnelEventKind` is
`#[non_exhaustive]`: a `match` needs a wildcard arm.

The figures that keep changing are `metrics()`: sessions open and in all on
each path, the application bytes each path carried (`traffic.relay`,
`traffic.direct`, of which `traffic.lan`; sent is what this end's local side
sent), the relay's health with the smoothed round trip of the tunnel's
control exchanges, and the newest direct link with QUIC's figures.
`subscribe_metrics(every)` samples them at once, then every period and
whenever a session opens or closes, never twice within 100 ms, and once more
after the tunnel stops:

```rust,ignore
let mut metrics = connection.subscribe_metrics(Duration::from_secs(1));
while let Some(sample) = metrics.recv().await {
    let relay = sample.traffic.relay;
    println!("{} open, relay {}/{} bytes", sample.sessions.active_relay, relay.sent, relay.received);
}
```

Nothing samples in the background and nothing queues: each sample is taken
when `recv()` returns it, so a slow reader gets fewer, fresher ones. One
second suits a panel on screen; lists and logs need five or more. Both ends
count every session, a share's relayed ones and a relay-only connection's
included. `LinkStats` bytes are QUIC's on the wire, more than `traffic`.

The relay carrier defaults to TCP. Select QUIC with
`client.with_relay_transport(RelayTransport::Quic)?` before registering or
connecting, and inspect `client.relay_diagnostics().await` for connection reuse,
RTT, loss, bandwidth and byte counters, or follow it with
`client.subscribe_relay_metrics(every)`; `control_rtt_ms` is the smoothed
round trip of every tunnel's control exchanges, over TCP as over QUIC. Clients of the same relay and carrier in one
process share one pool, so every tunnel rides one QUIC connection per
credential; a connection left without streams closes after 30 seconds.
`client.relay_quic_port().await?` asks, over TCP, whether the relay offers QUIC
before you switch. The relay needs `--quic-listen IP:UDPPORT`; authenticated
discovery still requires its TCP port. Against a relay without it, QUIC fails
with `Error::Remote { code: QUIC_UNAVAILABLE, retryable: false, .. }`, and a
tunnel ends as failed rather than retrying — unless this process has reached
that relay over QUIC before, when the refusal is retryable and running tunnels
wait for QUIC to come back. The `relay-quic` feature is
independent of `p2p`; disabling both removes QUIC dependencies.

With the default `p2p` feature, `register` allows direct sessions and `connect`
uses `PathPolicy::Auto`. A connection goes direct when the relay serves hole
punching (its default), both ends allow it, and the NATs can be punched;
otherwise it uses the relay. The fallback happens before the publisher opens its
local service, so nothing is replayed. After a fallback the tunnel sends its
next connections straight to the relay for a while (10 s doubling to 5 min,
cleared by a direct success or `notify_network_change`). `connect_tcp` calls
through one `Client`, its clones and its `with_relay_transport` siblings share
that pause per service, so a fallback in one sends the next to the relay too.
Since each of those streams keeps the path it started on, only a fallback the
relay then carried and that says the path cannot be punched (a failed punch,
negotiation past its budget, or a relay without direct) pauses the next; one
that found the publisher away or without direct, or no relay, does not.

Established direct sessions survive coordinator loss and credential revocation;
the local handle's `stop()` closes them. `client.sessions()` returns
namespace-scoped observations, never authorization.

To stay on the relay, pass `RegisterOptions { allow_direct: false, .. }` or
`ConnectOptions { path: PathPolicy::RelayOnly }`, or build with
`default-features = false`, which also drops quinn, rcgen and stun-proto.

## Computer use

Enable the `computer-use` feature. It includes `desktop` and `p2p` and exposes
`pb_mapper::computer`. The ordinary tunnel client keeps its original defaults.
No desktop or computer service starts automatically.

Run the [synthetic desktop](https://github.com/acking-you/pb-mapper/blob/master/crates/pb-mapper/examples/computer_loopback.rs)
with `cargo run -p pb-mapper --features computer-use --example computer_loopback`.
The agent subscribes to stills before the owner connects over H.264.
The example waits for an actual click in its synthetic backend, transfers
control and verifies that the agent can no longer obtain pictures.

1. On the host, start `desktop::Host` with `HostIdentity::generate_paired()`
   and control allowed. The ordinary invitation is view-only. Call
   `host.issue_invitation(Role::Agent)` and `host.issue_invitation(Role::Owner)`
   separately. Deliver each privately to its intended recipient.
2. For native access, start `computer::ComputerHost` with the running
   `host.identity()` and a matching service name (`desktop:work` and
   `computer:work`). Use `computer::computer_from_desktop` on the agent
   invitation to connect to both. Stop the computer service before
   disabling desktop control. Only enable the services you intend to share.
3. Use `computer::Driver` for one machine or `computer::Fleet` for several.
   `Via::Auto` prefers the native service when configured. Pass the returned
   `Shot::capture` to pixel actions. `Driver::session_state` is passive.
   Call `Driver::close` when finished.
4. Only the owner uses `desktop::Viewer::manage` with the owner invitation
   and `desktop::access::Command`. Read the revision with `Status` before
   submitting `TakeOver` with a unique request number. If the response
   is lost, query again and verify the participant and phase before typing.

### Sequences and shared items

Build a `computer::steps::Script` from its typed steps or deserialize a
`steps` array inside an object. Call `script.run(&driver).await` to take
a new observation, or `script.run_on(&driver, Some(shot.capture)).await`
to use the same caller's observation. `run_reporting` also reports
step progress. Each call stays on one observed display and stops at the
first failure.

For an app-hosted desktop call `host.enable_exchange(cache_directory, allow_ssh)`
while control is allowed. To include the associated native service, call
`computer_host.follow_exchange(host.exchange_source())`. On the controller,
`driver.exchange()` or `viewer.exchange()` provides an endpoint. Use
`snapshot(None)`, bind the returned session with `in_session` and call
`publish`, `send_file` or `save_file`. A host can end the exchange without
ending desktop sharing with `host.disable_exchange()`.

If the owner allows SSH, `room.suggest_ssh_login(Some(name))` shares a
login hint. `endpoint.open_ssh().await?` returns the same loopback port for
subsequent calls during this exchange. Use
`endpoint.map_ssh(std::num::NonZeroU16::new(2222)).await?` to choose the
local port and get both the tunnel and profile. `connect_within_secs` is
zero for a port with no connection deadline. The desktop app and agents
use `pb-mapper-ssh` to render the command. `endpoint.ssh_profile()` checks
the service and the login hint without opening a port, and
`room.allow_ssh(false)` withholds SSH again and ends its streams while the
shared items stay.
See the [protocol and examples](https://github.com/acking-you/pb-mapper/blob/master/docs/agent-remote-control.md).

### Several operators on one device

```rust,ignore
use pb_mapper::desktop::access::{ControlLimits, Outcome, Role};

host.set_control_limits(ControlLimits { total: 3, humans: 1, agents: 2 })?;
let (id, first) = host.issue_numbered(Role::Agent)?;
let (_, second) = host.issue_numbered(Role::Agent)?;
// Deliver each invitation separately. Never put either in the roster.
let roster = host.operators();
assert_eq!(roster.limits, host.control_limits());
assert_eq!(host.revoke_agent(id).await?, Outcome::Applied);
```

Set `HostOptions.control_limits` before starting. The defaults are four total,
four humans and four agents. All three bounds apply, with ranges 1–8, 1–4
and 0–8 respectively. A reduction below existing reservations fails.
Each paired agent invitation reserves a place until revocation, expiry or
host shutdown. Its native, desktop and standby connections count once.
An owner reserves a place on takeover or sharing. Only one owner can
lead a paired session. The four desktop seats remain a separate resource.
Legacy credentials count each controlling connection separately. Use
paired invitations to enforce distinct operator identities.

Use `Driver::operators().await` to observe the host. `Viewer::operators()`
and `Viewer::watch` read a negotiated `operator_cursors` stream.
On a change of `DesktopView.operator_seq`, resolve that exact snapshot
using `viewer.operators_at(view.generation, seq)`. If a newer delivery has
superseded it, read the next view.
Map each member's display pixel to the displayed image. Keep its position
between actions and remove the action hint after 2400 ms minus its age.
`session_state().operators` is passive. Check its age, particularly on a
native-only connection where only an explicit query refreshes the roster.

A native-only `ComputerHost` offers `operators()` and `set_control_limits`.
Use the running desktop's `host.identity()` to share the operator pool.
For an independent unpaired phone credential, call
`agents.share_operators(host.identity())` before starting the native host.
The two token and certificate checks remain independent.

Each agent should take a fresh picture before acting. All pointers share
one OS focus. A native call conflicting with another gesture returns
`Busy`. A desktop queue remains bounded and authorization and focus are
checked again on use. On a partial or uncertain result, inspect the screen
before continuing.

### Drawing operator pointers

The local renderer returns a transparent SVG for a full display. Use a
current roster and picture from the same session. Resized full displays
work too. For a crop, render at full size and clip the layer with the
same transform as the picture.

```rust,ignore
use pb_mapper::desktop::cursors::Overlay;

let picture = driver.screenshot(Default::default(), Via::Auto).await?;
let view = driver.operators().await?;
let svg = picture.full_display.and_then(|display| {
    let mut layer = Overlay::new(display, picture.width, picture.height);
    layer.show_self = false;
    layer.coordinates = true;
    layer.render(&view)
});
```

Draw over the image only while current. Clear an old layer on `None`,
display changes, a stale picture, a protected desktop or disconnect.
`labels` and `activity` are independently configurable. Set `elapsed` to
the time since receiving this view when redrawing to expire click rings
and action hints. The SDK never modifies a frame or opens a connection
to render the SVG.

### Administering a paired device remotely

Use `Viewer::administer(&client, &owner, connect, AdminCommand::STATUS).await`
to read the current roster and `access.revision` without a video seat.
`AdminCommand` and `AdminAction` are in `desktop::access`. A paired owner
can use `RevokeAgent { participant }`. Only the local host can issue a
manager credential with `host.issue_manager_invitation()`. It is an owner
invitation with two extra permissions, `SetLimits { limits }` and
`InviteAgent`, and lasts at most one hour. The manager cannot create another
owner or manager. Ordinary owners keep their existing permissions to take
over, supervise input and release control.

For a mutation, pass `expected` from the observed revision and a unique
nonzero `request` number. Check `outcome`. A stale revision returns
`Conflict`. A successful invitation appears only in that reply. If the
reply is lost, inspect the list and revoke any unused grant before
issuing another. Never log an owner, manager or agent credential.
Calls through `computer::Fleet::owner` additionally pin the selected
fleet entry and inherit its relay-only policy.

### Supervised input

To alternate input, keep the owner viewer connected and use
`desktop::access::Action::SharedStatus` to read the revision. Send
`Share { seconds: 300 }` with that revision and a fresh command number.
Switching turns stops the previous turn’s commands, background jobs
and port forwards. Save work first. Owner input pauses the agent.
Check any partially entered input before using `Resume`. Renew an
expired turn with `Share`.

An `Applied` receipt can arrive while the previous turn is releasing
input. After `Share` or `Resume`, wait for `ViewerStatus.access` to show
the receipt's revision with `collaboration.paused` unset and
`collaboration.draining` false. Take a fresh screenshot before input.

`HandOver` restores independent agent access and `TakeOver`
revokes it. Only the owner invitation can authorize these commands.
The agent can inspect `Driver::session_state().agent_control` passively.

A new native host retains six capture targets for at most 30 seconds.
This includes a single agent. Typing and key chords follow the last
native screenshot. If clicking changes the foreground window, take a
new picture and check the target before typing. On `Stale`, observe
again and decide whether the action is still appropriate.

Give each SDK client its own `Driver::for_caller(Caller::new())`.
Pass the original input future to `driver.submit("select-row", driver.click(...))`.
Its `Submitted` holds a receipt and, only on the original call, the result.
Use an opaque, unique ID for each intended action. Read a lost reply with
`driver.action_result("select-row")`. Never retry a write with an uncertain
outcome. For custom verification use `begin_action`, record acceptance
before awaiting `fresh_screenshot` and call `verified` only after checking
the requested application state. See the [loopback example](examples/computer_loopback.rs).

`Fleet::inventory()` and `Driver::session_state()` read local observations.
The gateway reports separate idle estimates and the last picture’s age.
`report_application(Some(ApplicationState::Timeout))` records a caller’s
report without changing network state or storing request details.
Action receipts last ten minutes on the same running driver, including
after it releases idle connections. Keep a separate durable record if
your application needs to reconcile a restart.

For live feedback read `Viewer::view().agent_activity` or subscribe via
`Viewer::watch`. An optional `position` identifies a physical pixel on one
display. Use its width and height to map the point onto the picture.
Discard the marker as soon as the sample disappears. `Driver::session_state`
also exposes the latest activity without opening a connection. A marker
records applied input, without any typed contents.

To embed the local REST and MCP servers, enable `computer-gateway`. It
includes `computer-use`, `computer::gateway` and `computer::mcp`.
The [Node client](https://github.com/acking-you/pb-mapper/blob/master/js/README.md#computer-use)
uses this same loopback gateway. Keep the gateway token out of logs.

## Remote desktop

```toml
pb-mapper = { version = "0.22", features = ["desktop"] }
```

The `desktop` feature exposes `pb_mapper::desktop`: a host shares a display,
and a viewer watches it and, when allowed, controls it, over the `Client` both
already have. A host grants viewing through a secret `pbd1.` invitation, which
names its service, pins its certificate's fingerprint for TLS 1.3 and carries
a bearer token; control is a separate permission the host allows and the viewer
asks for. Hosting is Windows, with GPU H.264 and H.265 and an opt-in
privileged helper for UAC and the lock screen, and macOS 12.3 or later, with
ScreenCaptureKit and VideoToolbox once the owner granted Screen Recording (and
Accessibility for control; compiled and unit-tested in CI, never run on a real
Mac); viewing runs anywhere. A Mac binary that should still start below macOS
12.3 links ScreenCaptureKit weakly, as this crate's examples do:
`-C link-arg=-Wl,-weak_framework,ScreenCaptureKit`. Both ends
take the tunnel defaults: LAN first, then direct, then the relay. Nothing
captures or injects until a host is started and an authorized viewer connects,
and an SDK built without the feature carries none of it. The helper's real UAC
acceptance and the 60+ FPS end-to-end UI target are still unverified. See the
[setup, measurements and support matrix](../../docs/remote-desktop.md).

| Need | API |
| --- | --- |
| Host this computer | `Host::builder(HostOptions::new("desktop:office")).start(&client)`; refused before registering where `host_support().host` is false (on neither Windows nor macOS 12.3 or later, Windows without Media Foundation, or a Mac without Screen Recording), `host_support().reason` saying why; on macOS `host_support().permissions` and `request_permission(Permission)` |
| Choose what is shared | `HostOptions { display: DisplaySelection::{Primary, Id, Device}, access: Access::{Ordinary, Privileged}, allow_control }`, `displays()` |
| Capture with your own code | `HostBuilder::backend(\|\| Ok(backend))` with a `Backend`, built and used on its session's thread, so it need not be `Send` |
| Keep an invitation valid across restarts | `Host::identity()` and `HostBuilder::identity`; `trust::TrustFile` seals one with a `trust::Sealer` (`trust::CurrentUser` DPAPI on Windows, `trust::Keychain` on macOS); `restart`, `switch_display` and `rename` keep it |
| Run a host | `status()`, `watch(every)`, `changes()` (a wake after anything `status()` shows changed, so an idle host needs no clock), `end_session()`, `set_control_allowed()`, `stop()`, `stop_with(StopReason)`, `metrics()` |
| View | `Viewer::connect(&client, &invitation, ConnectOptions::default(), config)`, a typed `ConnectError`; `config` from `ViewerConfig::for_decoders(decoders, resolution, refresh_hz, max_fps)`, the display's own size by default, or `ViewerConfig::new(codecs)` |
| Take the picture | `viewer.video_sink().attach()` → `VideoConsumer`: see [Decoding](#decoding) |
| Control | `request_control(true)`, then `input(generation, &[Input])` in the host display's pixels and a typed `InputError`; `Input::PhysicalKey { usage, down }` (a USB HID usage) only to a host whose capabilities list `physical_keys`, and `Input::Scroll { horizontal, vertical, continuous }` (1/120 of a notch, at most 12 000 each way; a lone scroll adds itself to one still queued) only to a host whose capabilities list `wheel_hires`, else `InputError::NotOffered`; an own `Backend` sets `BackendCaps::hires_wheel` to list it and then takes `Input::Scroll`; `view().display_point(nx, ny)` for normalized points or `view().display_pixel(x, y, width, height)` for full-picture pixels, `Input::text_chunks(text)`, `release_input()` |
| Follow a viewer | `status()`, `watch(every)`, the allocation-free `view()` per frame, `metrics()`, `subscribe_metrics(every)`; `cursor_shape(view().cursor_shape)` for the pointer's `CursorShape` (kind, hotspot, straight RGBA) from a host that sends shapes; an own `Backend` reports them through `cursor_shape` and `BackendCaps::cursor_shapes` |
| Change a session live | `set_quality(QualityPreset)`, `pause()`, `resume()`, `request_keyframe(reason)` |
| Change the host display's mode | `Viewer::set_display_mode(ModeTarget::{FitLocal(Mode), Size(Mode), Original})` while controlling, a typed `DisplayModeError`; `ViewerStatus.modes` (`ModeList::fit_local`), `HostStatus.display_mode`, `Host::restore_display_mode()`. The host puts the mode back when its viewer leaves or loses control, and `recover_display_modes(state_dir)` after a crash; an own `Backend` implements `display_modes`, `set_display_mode` and `restore_display_mode` |
| Stay connected | `supervisor::Supervisor`, the app's policy: backoff of 1 to 15 s within 120 s, a stall after 5 s without video, H.265 → H.264 after a decoder failure, keeping the preset and the app's control choice; or the pure `supervisor::Reconnect` under your own timers |
| Share control with your own input | `HostBuilder::admission` with a `ControlAdmission`, whose lease is held only while a viewer controls |
| Drive the privileged helper (Windows) | `privileged::{support, status, request_installation}`, `privileged::background` |

| Example | Runs where | Shows |
| --- | --- | --- |
| `desktop_loopback` | any OS, no setup | A relay, a host of an example-defined `Backend` and a viewer in one process: control, a move, a click and chunked text the backend records, a preset change, pause and resume, a display fitted to the viewer and put back when it leaves, status and metrics. `--serve` hosts the synthetic desktop for the examples below |
| `desktop_host` | Windows, and macOS 12.3 or later (never run on a real Mac); elsewhere it prints `host_support().reason` | `HostOptions::new`, `--display`, `--allow-control`, `--relay-only`, `--privileged`, `--identity DIR` (a `TrustFile`); the invitation; a `watch()` loop; Ctrl+C stops |
| `desktop_viewer` | any OS | `ViewerConfig::for_decoders` for an H.264 decoder; every `ConnectError`; a thread recording Annex B to `remote.h264` for `ffplay`; status and metrics; `--resolution`, `--quality`, `--relay-only`, `--lan-transport` |
| `desktop_control` | any OS, against a host you own | Taking control, `display_point`, batches, `text_chunks`, every `InputError`, `release_input` on the way out |
| `desktop_supervised` | any OS, no setup | `Supervisor` through an H.265 decoder failure, a host restart, a stall and a stop |
| `desktop_display_mode` | any OS, against a host you own; `desktop_loopback --serve` is the safe one | The host display's `ModeList`; `--fit WxH`, `--mode WxH`, `--original`; a `DisplayModeError` the viewer refuses with, and the host's refusal notice; the mode put back at the disconnect |
| `desktop_ui_host` | any OS, with a recorded H.264 clip | A host whose desktop is the clip, never this computer's: a pointer shape per sixth of the display (arrow, I-beam, resize, hand, custom, busy), every input and shape it applies logged, `--no-shapes`, `--macos`, `--view-only`, `--wander`, `--relay-only`; for checking the viewer apps on a real screen (`scripts/test/desktop-ui-acceptance.md`) |

`cargo run -p pb-mapper --features desktop --example desktop_loopback` needs no
relay of your own and runs in CI.

### Decoding

The SDK carries video and ships no decoder. Each `VideoUnit` is one Annex B
access unit of H.264 or H.265, or one JPEG picture, with its codec, size,
`keyframe`, `discontinuity`, `generation`, `frame_id` and `pts_us`. Offer only
what you decode: `ViewerConfig::for_decoders(Decoders { h264, h265 }, ..)`
makes the offer and fits the picture inside each decoder's largest size; by
hand, `ViewerConfig.codecs` lists H.264 or JPEG or both, and H.265 beside them
when you decode it too. The host picks one for the session.
Decode with what the platform has (Media Foundation, VideoToolbox, MediaCodec,
openh264, FFmpeg) on the consumer's own thread: `VideoConsumer::next` blocks,
and never on Tokio. The sink keeps only the newest decodable units: when the
consumer falls behind it asks for an IDR and keeps the queue for the consumer
to drain until that IDR supersedes it (an overflow still drops to the next
IDR), and it caps the host's frame rate below what the consumer can decode.

- After a `discontinuity`, drop what the decoder holds and start again at the
  keyframe the sink hands out next.
- Call `presented(generation, frame_id)` for each frame actually shown. Input
  is authorised only by a recent presentation, never by transport receipts:
  a viewer that never presents cannot control, by design.
- Report a decoder error with `failed(message)`, which also asks for an IDR,
  and ask for one alone with `keyframe(reason)`. Requests are rate-limited;
  five errors in 30 s with nothing shown end the session with
  `decoder_failed`, which `Supervisor` answers by connecting again without
  H.265.
- `Pull::NeedCapacity(n)` asks for a buffer of `n` bytes, `Pull::Paused` means
  the viewer is paused (stop counting stalls), and `Pull::Closed` ends the
  consumer.

The host's identity is a private key and a bearer grant: whoever holds it can
be the host its invitations name. Storing and revoking it belong to the
embedding application; `trust::TrustFile` keeps one sealed per directory,
bound to the relay and namespace it was made for, and deleting the file
revokes it.
