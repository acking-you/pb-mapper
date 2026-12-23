# Architecture

This page maps the code. The rules for changing it — subagent models,
invariants, the Rust guide, verification — are in [AGENTS.md](../AGENTS.md)
and apply to every task.

## Project Overview

This is a Rust-based network tunneling/proxy system called `pb-mapper` that allows exposing local services to clients over a public network. The project enables users to access their home services (like file transfer servers) from anywhere by creating secure tunnels through a public server.

The system uses one **pb-mapper** binary (`crates/pb-mapper-cli/src/bin/pb-mapper.rs`) with explicit role commands:

1. **`pb-mapper server`**: Central server that manages connections between local services and clients
   - Runs on port 7666 by default
   - Supports IPv4/IPv6 configuration
   - Manages service registration and client subscription mappings
   - Handles connection forwarding and keep-alive mechanisms

2. **`pb-mapper register`**: Registers local services with the central server
   - Exposes local TCP/UDP services to the public server
   - Supports encryption codec for secure communication
   - Configurable via environment variables and command-line arguments

3. **`pb-mapper connect`**: Connects to registered services through the central server
   - Subscribes to remote services and creates local listening endpoints
   - Supports both TCP and UDP protocols

4. **`pb-mapper status`**: Queries remote IDs and registered service keys

5. **`pb-mapper admin`**: Administrator operations against a running server —
   issuing, listing, and revoking temporary credentials, rotating the
   administrator key, and listing services and connections

6. **UI Module** (`ui/`): Flutter graphical interface
   - Replaces all CLI functionality with a user-friendly GUI
   - Calls into Rust through raw `dart:ffi` against the `pb-mapper-ffi` crate
   - Provides comprehensive service management interface

The system works by creating a bridge between local services and remote clients through a public server, enabling access to services behind NAT/firewalls.

## Code Architecture

### Project Structure

The root `Cargo.toml` is a virtual manifest; every crate lives under `crates/`,
except the FFI cdylib, which sits next to the Flutter code that loads it.

```
pb-mapper/
├── crates/
│   ├── pb-mapper-core/     # Bottom layer: checksum, config, conn_id, error,
│   │                       # addr, codec, timeout, time, durable_file, listener,
│   │                       # paging, DataLenType
│   ├── pb-mapper-auth/     # Credential lifecycle, persistence
│   ├── pb-mapper-timing-wheel/ # The hierarchical timer wheel auth schedules on
│   ├── pb-mapper-protocol/ # Message framing, v2 secure sessions, forwarding
│   ├── pb-mapper-server/   # Central relay server, plus the task manager
│   ├── pb-mapper-client/   # Both tunnel ends: `register` and `connect`
│   ├── pb-mapper-network-hints/ # Process-wide hints that the addresses
│   │                            # changed, which tunnels wait on
│   ├── pb-mapper-desktop/  # Remote desktop facade: re-exports the crates below
│   ├── pb-mapper-desktop-access/    # Per-run grants, takeover and shared turns
│   ├── pb-mapper-desktop-activity/  # Monotonic, content-free input feedback
│   ├── pb-mapper-desktop-cursors/   # Local SVG overlays for SDK viewers
│   ├── pb-mapper-desktop-operators/ # Device limits, held input and positions across GUI services
│   ├── pb-mapper-desktop-proto/     # What host and viewer say; no I/O
│   ├── pb-mapper-desktop-codec/     # Annex B, encoder rules, scaling
│   ├── pb-mapper-desktop-sps/       # H.264/H.265 SPS: read, rewritten,
│   │                                # cropped
│   ├── pb-mapper-desktop-qos/       # Receipt credit and the QoS controller
│   ├── pb-mapper-desktop-transport/ # Records over TLS, certificate pinning
│   ├── pb-mapper-desktop-host/      # The host; its Windows platform in
│   │                                # platform/windows/
│   ├── pb-mapper-desktop-still/     # Lazy, bounded readback for independent still pictures
│   ├── pb-mapper-desktop-platform/  # The seam each OS fills: platform
│   │                                # traits, failures, the mode journal,
│   │                                # thread C's wait
│   ├── pb-mapper-desktop-mac/       # The macOS platform
│   ├── pb-mapper-desktop-android/   # The Android platform, over the bridge
│   ├── pb-mapper-desktop-viewer/    # The viewer and its supervisor
│   ├── pb-mapper-desktop-video-ffi/ # The app's native video hand-off: C
│   │                                # exports and JNI natives the FFI
│   │                                # re-exports
│   ├── pb-mapper-disk-log/          # The app's runtime log on disk
│   ├── pb-mapper-android-bridge/    # Pull-only queues the app's Android
│   │                                # services drain; no OS API, no JNI
│   ├── pb-mapper-android-jni/       # Those queues as the services' JNI
│   │                                # natives (`PhoneNative.kt`)
│   ├── pb-mapper-phone-probe/       # The emulator job's probe: a viewer and
│   │                                # an agent played inside the app
│   ├── pb-mapper-computer-proto/    # Computer use: requests, replies, keys,
│   │                                # geometry, the pbc1 invitation; no I/O
│   ├── pb-mapper-computer-elements/ # Accessibility snapshot IDs and retention
│   ├── pb-mapper-computer-backend/  # The seam an OS fills: ComputerBackend
│   ├── pb-mapper-computer-mac/      # The macOS backend: AX, CGEvent, SCK
│   ├── pb-mapper-computer-win/      # The Windows backend: UIA, SendInput
│   ├── pb-mapper-computer-android/  # The Android backend: plans for the
│   │                                # app's accessibility service, over the
│   │                                # bridge; no OS API
│   ├── pb-mapper-computer-shell/    # Commands, jobs, files, process trees
│   ├── pb-mapper-computer-host/     # The served machine: service, GUI thread
│   ├── pb-mapper-computer-ocr/      # Text recognition (Vision on macOS)
│   ├── pb-mapper-computer-actions/  # Caller-scoped action receipts
│   ├── pb-mapper-exchange-proto/    # Shared files, text and SSH messages
│   ├── pb-mapper-exchange/          # Temporary storage and authenticated streams
│   ├── pb-mapper-computer-steps/    # Input sequences on one observed display
│   ├── pb-mapper-computer-agent/    # The controller: the fallback chain
│   ├── pb-mapper-computer-sessions/ # Local path observations shared by the viewer and agents
│   ├── pb-mapper-computer-fleet/    # The computers agents may use, each
│   │                                # with its driver
│   ├── pb-mapper-computer-mcp/      # The agent's MCP tools, any transport
│   ├── pb-mapper-computer-gateway/  # A fleet for local agents: MCP over
│   │                                # HTTP and REST on loopback
│   ├── pb-mapper-computer-cli/      # The `pb-mapper-computer` binary
│   ├── pb-mapper/          # The published SDK facade over pb-mapper-client;
│   │                       # feature `desktop` re-exports pb-mapper-desktop
│   ├── pb-mapper-node/     # Node-API bindings for the client SDK, built by js/
│   ├── pb-mapper-testkit/  # Test support: a complete e2e tunnel, for any test file
│   └── pb-mapper-cli/      # The `pb-mapper` binary, integration tests, examples
├── ui/                    # Flutter UI, talking to Rust over dart:ffi
│   ├── lib/               # Flutter application code
│   │   ├── l10n/          # ARB sources and generated AppLocalizations
│   │   └── src/ffi/       # The Dart side of the FFI boundary
│   ├── native/pb_mapper_ffi/     # C ABI crate (a workspace member)
│   ├── native/pb_mapper_galaxy/  # Galaxy view geometry; no dependencies
│   ├── shaders/           # The galaxy's nebula backdrop
│   └── test/              # Widget tests
├── docker/                # Docker deployment configuration
└── services/              # Systemd service files
```

The dependency graph is a DAG, and the layering is what the crate split
encodes:

```
pb-mapper-cli          pb-mapper-ffi
      │                      │
      └────┬─────────────────┤
           ▼                 ▼
    pb-mapper-server   pb-mapper-client ──▶ pb-mapper-network-hints
           └──────┬──────────┘
                  ▼
          pb-mapper-protocol
                  ▼
            pb-mapper-auth ──▶ pb-mapper-timing-wheel
                  ▼
            pb-mapper-core
```

The server and the client are peers, with no reference either way.

The remote desktop sits above `pb-mapper-client` and reaches the FFI through
the SDK facade:

```
pb-mapper-ffi ─▶ pb-mapper (feature desktop) ─▶ pb-mapper-desktop
pb-mapper-ffi ─▶ pb-mapper-desktop-video-ffi ─▶ pb-mapper-desktop-viewer
pb-mapper-ffi ─▶ pb-mapper-disk-log ─▶ pb-mapper-core
pb-mapper-ffi ─▶ pb-mapper-android-jni ─▶ pb-mapper-android-bridge (Android)
pb-mapper-ffi ─▶ pb-mapper-phone-probe (Android, feature phone-probe)
pb-mapper-desktop ─▶ pb-mapper-desktop-host, pb-mapper-desktop-viewer
pb-mapper-desktop-host ─▶ pb-mapper-desktop-{codec,qos,transport,platform,still,access},
                          pb-mapper-client, pb-mapper-desktop-mac (macOS),
                          pb-mapper-desktop-android (Android)
pb-mapper-desktop-{mac,android} ─▶ pb-mapper-desktop-{platform,codec,qos}
pb-mapper-desktop-android ─▶ pb-mapper-android-bridge
pb-mapper-desktop-access ─▶ pb-mapper-desktop-operators ─▶ pb-mapper-desktop-proto
pb-mapper-desktop-cursors ─▶ pb-mapper-desktop-proto
pb-mapper-desktop-still ─▶ pb-mapper-desktop-proto ─▶ pb-mapper-desktop-activity
pb-mapper-desktop-platform ─▶ pb-mapper-desktop-proto, pb-mapper-core
pb-mapper-desktop-viewer ─▶ pb-mapper-desktop-{qos,transport}, pb-mapper-client
pb-mapper-desktop-{codec,qos,transport} ─▶ pb-mapper-desktop-proto
pb-mapper-desktop-transport ─▶ pb-mapper-desktop-{access,activity}
pb-mapper-desktop-{host,viewer} ─▶ pb-mapper-exchange
pb-mapper-exchange ─▶ pb-mapper-exchange-proto, pb-mapper-desktop-transport, pb-mapper-client
pb-mapper-desktop-codec ─▶ pb-mapper-desktop-sps ─▶ pb-mapper-desktop-proto
```

`pb-mapper` is the published SDK facade over `pb-mapper-client`. Its optional
`desktop` feature re-exports `pb-mapper-desktop` as `pb_mapper::desktop`, and
only the FFI enables it, so no CLI, relay or plain SDK build links capture,
codec or input code. The host and the viewer never depend on each other
outside tests, and `pb-mapper-desktop` re-exports both, with the protocol,
at the paths they always had. The host, the viewer and the QoS crate use
`pb-mapper-core` on every target, for `durable_file` (the trust file and
the display-mode journal), `time`, `RetryBackoff` and `watch::sampled`
(the host's and the viewer's status watch).

The host's platforms are crates of their own over `pb-mapper-desktop-platform`,
the seam each one fills, as computer use's are over
`pb-mapper-computer-backend`: the host depends on `pb-mapper-desktop-mac` on
macOS and `pb-mapper-desktop-android` on Android, and chooses one at compile
time. Windows' stays in the host (`platform/windows/`): its privileged helper
launches workers through the host's `oop` and runs a whole host itself.

`pb-mapper-android-bridge` depends on nothing of pb-mapper. It is where the
Rust hosts meet the app's Android services: the desktop host's Android
platform (`pb-mapper-desktop-android`) and `pb-mapper-computer-android` both
sit on it, and
`pb-mapper-android-jni` forwards the services' JNI calls to it. It names no OS API
and no JNI, so it builds and is tested on every platform, and it is
published with the SDK because the host is.

Note that the binary is still named `pb-mapper`, discovered from
`src/bin/pb-mapper.rs` inside `pb-mapper-cli`. The release workflows, both
Dockerfiles, and the install scripts hardcode that name, and `cargo build --bin
pb-mapper` resolves it from the workspace root regardless of the crate name.
Likewise `pb-mapper-ffi` keeps its package name, because it determines the
`libpb_mapper_ffi.{so,dylib,a}` / `pb_mapper_ffi.dll` filenames that the Dart
loader, the native video decoders of the Windows, Apple and Linux runners
(which find the library Dart loaded by name), two CMakeLists, three
xcconfigs, and the release-ui hash checks expect.

Computer use sits beside the remote desktop, above `pb-mapper-client`. It
ships as its own binary, never through the relay CLI, and in the app
through the FFI (the computer-use host beside the app's desktop host, and
the gateway; on Android the phone's computer-use host over the app's
accessibility service, under the identity it shares with the phone's
desktop host):

```
pb-mapper-computer-cli ─▶ pb-mapper-computer-{host,agent,mcp,gateway}, pb-mapper-desktop-host
pb-mapper-ffi ─▶ pb-mapper-computer-{gateway,proto} (macOS, Windows, Linux),
                 pb-mapper-computer-host (macOS, Windows, Android),
                 pb-mapper-computer-android (Android)
pb-mapper-computer-gateway ─▶ pb-mapper-computer-{mcp,fleet,proto}
pb-mapper-computer-{gateway,mcp,host,agent} ─▶ pb-mapper-exchange
pb-mapper-ffi, pb-mapper-computer-mcp ─▶ pb-mapper-ssh ─▶ pb-mapper-exchange
pb-mapper-computer-mcp ─▶ pb-mapper-computer-steps ─▶ pb-mapper-computer-{agent,proto}
pb-mapper-computer-host ─▶ pb-mapper-computer-{backend,shell}, pb-mapper-computer-{mac,win,android} (per OS),
                           pb-mapper-desktop-transport, pb-mapper-client
pb-mapper-computer-{mac,win,android} ─▶ pb-mapper-computer-backend ─▶ pb-mapper-computer-proto
pb-mapper-computer-{mac,win,android,agent} ─▶ pb-mapper-computer-elements ─▶ pb-mapper-computer-proto
pb-mapper-computer-android ─▶ pb-mapper-android-bridge
pb-mapper-computer-shell ─▶ pb-mapper-computer-proto
pb-mapper-computer-mcp ─▶ pb-mapper-computer-fleet ─▶ pb-mapper-computer-agent,
                           pb-mapper-desktop-proto, pb-mapper-client
pb-mapper-computer-{fleet,agent} ─▶ pb-mapper-computer-sessions ─▶ pb-mapper-desktop-viewer, pb-mapper-client
pb-mapper-computer-agent ─▶ pb-mapper-computer-{actions,ocr,proto,sessions},
                            pb-mapper-desktop-{transport,viewer}, pb-mapper-client
```

The host and the agent never depend on each other outside tests. The
computer service shares the desktop host's `HostIdentity` under its own ALPN
(`pb-mapper/computer/1`, through `security::client_for` and
`HostIdentity::acceptor_for`), except on a phone, whose agents answer under
an identity of their own, and the agent's fallback is an ordinary desktop
viewer that asks for JPEG. The design, what it borrows from cua and
its limits are in [computer-use.zh-CN.md](computer-use.zh-CN.md).

`pb-mapper-galaxy` sits outside that graph: a leaf with no dependencies that
only `pb-mapper-ffi` uses, for the UI's galaxy view (see `docs/ui-design.md`).
Nothing in the SDK crates knows it exists.

### Core Modules

#### Rust Backend (`crates/`)
- **`pb-mapper-core/`**: The bottom layer; depends on no other crate here
  - `checksum.rs` and `checksum/`: Credentials and the frame checksum they
    key, all named as `checksum::…` — `credential.rs` parses and encodes an
    administrator key or a temporary credential, `process.rs` holds the
    process credential (read once from `MSG_HEADER_KEY`, replaceable at
    runtime) and the checksum over `datalen`, `machine_key.rs` the legacy
    machine-derived key
  - `config.rs`: Environment configuration — each `PB_MAPPER_*` name and the
    accessor that reads it — and address resolution entry points
  - `conn_id.rs`: Connection ID types
  - `error.rs`: The shared error type, plus the `snafu_error_*` macros
  - `addr.rs`: Address resolution; custom DNS servers on the async path
  - `codec.rs`: AES-256-GCM encrypt/decrypt
  - `timeout.rs`: `RetryBackoff`
  - `time.rs`: Wall-clock time and durations in the whole units the wire,
    state files and diagnostics carry, saturating rather than wrapping
  - `durable_file.rs`: Atomic replace of a state file (`replace_contents`: a
    temporary beside the target, its mode, write, sync, rename, directory
    sync) and its last two steps; the auth state, the protocol's replay log,
    the desktop's trust file and display-mode journal, and the app's config
    files all write through it
  - `listener.rs`: The TCP listeners every role binds for its peers (relay,
    connect tunnel, direct LAN acceptor, desktop host): address reuse as
    Tokio sets it, and `ACCEPT_BACKLOG`, the accept queue 0.11.0 had under
    mio 1.1 rather than whatever the locked mio asks for
  - `paging.rs`: One page out of a fully materialised listing, and the
    page-size ceiling the relay, the credential actor and the SDK share
  - `test_support.rs`: What the tests of this crate and the crates above it
    share: `TEST_ADMIN_KEY`, `TempPath`, `PROCESS_CREDENTIAL_TEST_LOCK`
  - `lib.rs`: `DataLenType`, which lives here so `checksum` and `error` can name it

- **`pb-mapper-auth/`**: The credential subsystem, and the largest one
  - `lib.rs`: The constants and the module map; `codes.rs`: every
    `AuthFailure::code`, each spelled once
  - `types.rs`: `AuthConfig`, `AuthFailure` and the administrator wire types;
    `lease.rs`: `AuthLease`, `AuthContext`; `ids.rs`: `KeyId`, its generation
    and its slot
  - `state.rs`: The shared state — the slot table and what hangs off it — and
    its restore from persisted state
  - `runtime.rs`: `AuthRuntime`, the facade: start-up, and the hot-path
    authentication of a presented key
  - `actor/`: The lifecycle actor, the one writer — `command.rs` its
    requests, `lifecycle.rs` issue, renew, revoke and collect, `epoch.rs` root
    rotation and reset, `replay.rs` the administrator replay window
  - `persistence/`: `format.rs`, `snapshot.rs`, `wal.rs`, `blob.rs`,
    `admin_key.rs`, `instance_id.rs`, `fs.rs`, `namespaces.rs`
  - `leases.rs`: Temporary-key lifetimes, scheduled on the hierarchical
    wheel of `pb-mapper-timing-wheel` that drives credential expiry
- **`pb-mapper-timing-wheel/`**: The hierarchical timer wheel: rotating
  bucket queues whose links are the timers' routes, no per-entry arithmetic
  on a tick
  - `keys.rs`, `config.rs`: Which administrator credential a relay starts
    with, and temporary-key derivation; configuration and platform dirs
  - `examples/`: `auth_bench` (derivation, authentication, and how long each
    administrator command, compaction and start takes and holds up the
    runtime's other tasks) and `snapshot_bench` (what an idle store writes)

- **`pb-mapper-protocol/`**: Framing and the authenticated session
  - `lib.rs`: The module list, the crate-wide frame limits and the root re-exports
  - `framing.rs`: The checksum + length framing, and the reader/writer traits
  - `frame_read.rs`: Frame progress kept by the reader, not by a cancellable
    read future
  - `command.rs`: Request/response types (`PbConnRequest`, `LocalServer`,
    `AdminRequest`, …), and the refusal codes and audit actions both ends name
  - `secure.rs`: Protocol-v2 single-flight sessions, client and server
  - `secure/`: `frame.rs`, `first_flight.rs`, `replay.rs` (the first-flight
    replay log, and the one writer thread per relay, `pb-mapper-replay-log`,
    that appends to it), `limiter.rs`
  - `data.rs`: Optional data encryption, negotiated on each relay leg
  - `forward.rs`: Stream and datagram forwarding
  - `buffer.rs`: Read buffers for the framing
  - `transport.rs`, `quic.rs`: The relay carriers, TCP or QUIC, and the pinned
    TLS QUIC primitives relay clients and servers share
  - `direct.rs`: Direct coordination messages, and the control timings both
    ends share
  - `examples/`: `data_codec_bench`, `framing_bench` and `handshake_bench`
    (first flights admitted against the replay log, one to 256 at once)

- **`pb-mapper-server/`**: The central relay
  - `lib.rs`: Module wiring, the public configuration types and re-exports
  - `task.rs`: `ManagerTask` / `ConnTask`, the work between the connections
    and the routing manager
  - `routing.rs`, `service_key.rs`: The routing domain model (registered
    control connections by service, pending streams, namespace quotas and
    rate limits, registration leases), and namespaced service keys
  - `runtime/`: Relay orchestration (`mod.rs`) and the `Router` that
    serialises the global routing maps and quotas, one method per task:
    `router.rs` dispatch, `lease.rs` registration leases, `subscribe.rs`
    subscriptions and their streams, `inventory.rs` the status and
    administrator views
  - `manager.rs`: The routing manager's work queue, and the registry of
    connection IDs and the mailboxes they are reached through
  - `connection.rs`: Per-socket authentication and dispatch
  - `tcp_tuning.rs`: How a Linux relay's TCP connections send: the congestion
    control `--tcp-congestion` sets once on the listener, which Linux hands to
    every connection it accepts, and the startup notice while
    `net.ipv4.tcp_slow_start_after_idle` is on
  - `server.rs`, `client.rs`: The service-side and subscriber-side loops
  - `guard.rs`: The one deregistration every connection kind owes the routing
    manager, sent exactly once
  - `direct/`: Direct coordination — `mod.rs` its configuration
    (`DirectServerConfig`), its bind and `DirectTask`, `state.rs` the
    setup state machine the manager drives (`state/observe.rs`: session
    observations, never authorization), `control.rs` one coordination
    connection's socket loop, `stun.rs` the STUN Binding service (`p2p`)
  - `quic/` (feature `relay-quic`): The optional QUIC listener — `mod.rs` the
    accept loop, `admission.rs` its handshake and connection limits
  - `admin.rs`: Administrator request handling
  - `status.rs`, `error.rs`: Status replies, errors

- **`pb-mapper-client/`**: Both ends of a tunnel
  - `sdk/`: The library API the `pb-mapper` facade re-exports — `client.rs`
    (`Client`), `handle.rs` (`Registration`, `Connection`), `worker.rs` (the
    lifecycle every tunnel worker shares), `types.rs`, `error.rs`, and
    `admin/` (the administrator RPCs, their owned response types, and the
    one-shot session each request runs over)
  - `server/`: `register` — publishes a local service: `mod.rs` the entry
    points, `worker.rs` the control pool and each worker's reconnect loop,
    `attempt.rs` one registration attempt and holding it (its deadlines and
    the control watchdog), `control.rs` a registered control connection's
    messages and lease, `probe.rs`, `status.rs` the pool's one status,
    `stream.rs` one forwarded session, `error.rs`
  - `client/`: `connect` — subscribes and listens locally (`mod.rs`,
    `health.rs` the remote probes, `stream.rs`, `listener.rs` the tunnel's
    local listeners, TCP bound through core's `listener` and UDP, each able to
    say where it is bound), plus `status.rs` and `fetch_status_scoped`
  - `worker_status.rs`: What a tunnel worker reports about itself, and the
    one place the text of the public status callbacks is written
  - `relay.rs`, `relay/quic.rs`, `endpoint.rs`: The relay carrier and its
    pooled QUIC connections; relay resolution and bounded setup admission.
    `addr.rs` resolves a tunnel endpoint to every address it names,
    `network` is `pb-mapper-network-hints` (below) at the path the crate
    has always named it by, `udp_timeout.rs`
    orders uni-stream's process-wide UDP session timeout before any UDP
    stream reads it, and `recovery.rs` the short, bounded setup attempts
  - `test_relay.rs`: This crate's own loopback relay
    (it cannot use the testkit, which depends on it)
  - `direct/` (feature `p2p`): direct sessions. `lan.rs` ranks interfaces
    (netdev, read in the background; on iOS, where netdev does not build,
    by names and address ranges alone) and judges from a peer's candidates
    whether it shares a LAN; `candidates.rs` orders what is offered, LAN
    first; `socket.rs` and `endpoint/` (STUN discovery in `discovery.rs`,
    the dialing race in `dial.rs`) probe and dial each path as it answers;
    `consumer.rs` is the dialing end, up to the commit point or the relay
    fallback, over `control.rs`'s control connection, and `provider.rs` is
    the publishing end. `memory.rs` holds the pauses after a fallback: a
    connect tunnel's own, or the client's `DirectMemory`, which its
    `connect_tcp` calls share per service and which only an unpunchable
    path the relay carried pauses (`PauseScope`). `identity.rs` carries
    the exact certificates and the QUIC transport, which sends under Cubic
    except on a publishing end that asked for another `CongestionControl`
    (the hidden `Client::register_with_sender_congestion`, carried in
    `DirectPolicy`), `mapping.rs` the gateway port mapping (feature
    `port-mapping`), `reports.rs` the coalesced observations, and `link.rs`
    what a committed session's path is. LAN-first (on by default,
    `lan_first` in the options, carried as the crate-private
    `DirectPolicy` of `direct_policy.rs`)
    only orders probes and holds other paths back while a LAN is known to
    be there (`Assessment::holds`); off, the LAN is still detected and
    reported. A committed session's `DirectLink` lives in
    `diagnostics/link.rs`. `tcp.rs` is the TCP half of a LAN path, which the
    dialing end chooses (`ConnectOptions::lan_transport`, QUIC by default)
    and the publisher permits (`RegisterOptions::lan_tcp`, on by default):
    the provider's lazily opened acceptors (on every interface for a
    consumer with LAN evidence, wherever the relay is; on loopback alone for
    one on this computer under a loopback relay; admitting only LAN or
    loopback sources while a TCP-asking session is pending), the consumer's
    dialer and the head-start race (`TCP_HEAD_START`, 300 ms, while LAN-first
    is on), and `WriteThrough` (tokio-rustls leaves records buffered when the
    socket is full; the forward loop never flushes). `DirectConn` in
    `conn.rs` is the committed connection on either carrier, and the
    forwarding both ends run over it; `binding.rs`'s `Exporter` gives each
    carrier its own binding label. A path across the internet, punched or
    not, is always QUIC
  - `diagnostics.rs` (the `Diagnostics` handle) and `diagnostics/` —
    `events.rs` (event kinds, their history and stream), `report.rs`
    (`TunnelDiagnostics`, `PathDiagnostics`), `state.rs` (the recording
    state), `guards.rs` (`SessionGuard` and the other drop guards),
    `metrics.rs`, `link.rs`, `port_mapping.rs`: a tunnel's diagnostics, its
    event stream and its `TunnelMetrics` (sessions and bytes per path, the
    relay round trip, the live link), all read from one state; each session
    holds a `SessionGuard` whose `ByteMeter` the forwarding fills

- **`pb-mapper-network-hints/`**: `NetworkHints`, the process-wide
  generation that rises when the interface addresses change, which the
  relay endpoint, direct discovery and the gateway port mapping wait on to
  set up, discover or map again; one watcher for every tunnel and runtime.
  Linux and Windows hear of changes through `if-watch`; on macOS and iOS
  `routes.rs` reads the kernel's routing socket to learn when to read the
  addresses; elsewhere, or without that socket, they are read every 2 s.
  Windows also coalesces IP Helper route notifications. Each half of IPv4
  uses its /1 route if present, otherwise the IPv4 default. IPv6 uses its
  default. A change of winning interface or gateway wakes waiting direct
  setups and invalidates discovery and cooldowns. Reordering rows, changes
  in cost with the same winner and host routes leave them alone. A route
  hint preserves the active relay and never declares a tunnel healthy.

- **The remote desktop** (`pb-mapper-desktop*/`): Endpoint-owned, reached as
  `pb_mapper::desktop`; how it works is in `docs/remote-desktop.md`. Twelve
  crates, whose graph is under Project Structure; each path below is under
  its crate's `src/`
  - **`pb-mapper-desktop-proto/`**: What both ends say to each other, with
    no I/O and nothing else of pb-mapper
    - `protocol.rs`, `invite.rs`: Protocol v2 (ALPN `pb-mapper/desktop/2`),
      the timeouts and bounds both ends keep, `HostOs`, and invitations,
      which keep their own copy of the relay's temporary-credential prefix
      (a host test pins it to `pb-mapper-core`'s)
    - `video.rs`: What a session's video is (`VideoCodec`,
      `QualityPreset`, `VideoLimits`, `Resolution`, the encoded units) and the
      bounds they share
    - `input/`: the input vocabulary a controlling viewer sends (`Input`,
      `Button`, `Key`, `InputEvent`, `DoubleClickGuard`; `Input` and `Key` are
      `#[non_exhaustive]`, and `Input::PhysicalKey` carries a USB HID usage,
      0x04 to 0xE7, sent only to a host that listed `physical_keys`, and
      `Input::Scroll` 1/120 of a notch, sent only to one that listed
      `wheel_hires`) and the neutral rules every platform's injector follows:
      held-input release (`held.rs`, physical keys included), text as runs
      with one Enter or Tab per line break or tab (`Input::typed`), whole
      steps out of scroll units (`ScrollCarry`), and cursor confinement, the
      pointer's shape and the pointer a posted move leaves (`cursor.rs`:
      `CursorShape`, `CursorKind`, the scale-down to 256 a side; `Pointer`,
      the injected pixel until the OS shows it, which the Windows and macOS
      hosts share)
    - `modes.rs`: display modes as the protocol carries them — `Mode`,
      `ModeList` (`fit_local`: the local size if listed, else the largest
      inside it within 2 % of its shape), `ModeTarget`, `DisplayModeError`
  - **`pb-mapper-desktop-codec/`**: The bitstream and the encoder rules both
    platforms share, pure and tested on every platform
    - Neutral Annex B scanning and keyframe detection (`annexb.rs`, which
      keeps the parameter sets and sends an H.264 SPS rewritten when it
      leaves picture reordering open), `sps`, which is
      `pb-mapper-desktop-sps` at the path it always had,
      length-prefixed (AVCC/HVCC) samples to Annex B (`avcc.rs`, for
      VideoToolbox), and the encoder rules both platforms share
      (`pipeline.rs`: late output, first-submit and output waits, liveness,
      what an H.265 failure is), when a picture the encoder dropped is sent
      again and which unit is a duplicate (`resubmit.rs`, used by the macOS
      encoder); `refine.rs`, when a still picture is repeated (a refinement
      burst at the capture pace after a picture its budget limited stops
      changing, on an encoder that earned it, then liveness); `rate_fit.rs`,
      hidden from the docs, fits a pace sweep to a rate model for the macOS
      encoder's measurement and `video_bench --pace`
    - `scale.rs`: How a captured picture becomes the encoded one, pure: the
      quarter turn that stands a rotated
      display's picture upright, the size a turned display is captured at
      given its mode, the region of the capture each turn keeps, and whether
      the encoded size is a crop of an odd edge or a scaling
  - **`pb-mapper-desktop-sps/`**: The H.264 SPS reader and writer that
    the codec's rewrite uses, which also crops an H.264 or H.265 SPS to the
    top left of a padded picture for the macOS encoder (`lib.rs`; `avc.rs`
    and `hevc.rs` each codec's SPS, `bits.rs` the RBSP's bits); pure
  - **`pb-mapper-desktop-qos/`**: `credit.rs` (receipt credit), the
    delay-based QoS controller at the crate root (`presets.rs`,
    `receipts.rs`, `probes.rs`, `tick.rs`), `receipt_rate.rs` (the
    receipt-driven rate control that cuts bits per frame within a round
    trip; `receipt_rate/measure.rs` what the receipts show of the link,
    `receipt_rate/raise.rs` the raises), `oneway.rs` (the queue toward the
    viewer from its arrival times), `outgoing.rs` (what the controller reads
    of the hand-off to B-send) and `sim.rs`, a test-only closed loop of it
  - **`pb-mapper-desktop-transport/`**: `wire.rs`, `security.rs`: A
    session's records over TLS, and the host's certificate identity
    (`HostIdentity`) and its pinning
  - **`pb-mapper-desktop-host/`**: The host
    - `host.rs` (`host/builder.rs` its options and builder, `host/acceptor.rs`
      each connection's handshake and session, `host/room.rs` the sessions that
      share one thread C, a slot each, with a slot's standby), `session.rs`
      (B-recv; `session/sender.rs` B-send; `session/shapes.rs` the host's table
      of the 64 pointer-shape slots the viewer holds, in B-send, so a definition
      is never lost to a newer report), `shared.rs`: The host, its room of up to
      four concurrent viewers (`MAX_VIEWERS = 4`), and each session's network
      side, B-recv and B-send over TLS; `shared.rs` states the lock discipline
      and holds the lock-free room epoch and `PeerCursorSnapshot`
    - `worker.rs` (`worker/`: capture, the viewers' slots, per-viewer input
      lanes and control grants, the pointer reports and the other viewers'
      pointers, the drag-start hold, display modes, the host's displays
      and a viewer's switch between them, the one-second
      statistics window and the pace cap at the encoder's throughput),
      `pacer.rs`, `scheduler.rs`, `lane.rs`: Thread C, the
      one desktop-bound thread (one capture and encode fanned out across active
      viewers as `FrameBytes::Owned` for one or zero-copy `FrameBytes::Shared`
      for several, plus input), its pacing, its one wait, and the input lanes
      from B-recv
    - `timer.rs`: Fine process timers, held while a session captures; on
      Windows `platform/windows/timer.rs` (the power-throttling opt-out and
      `timeBeginPeriod`), on macOS `pb-mapper-desktop-mac`'s `timer.rs` (App
      Nap held off, and the declaration that lit a sleeping display given
      back; the kernel still coalesces the process's timers, which thread C's
      own wait, `pb-mapper-desktop-platform`'s, avoids)
    - `auth.rs`, `idr.rs`, `outgoing.rs`, `status.rs`: The input
      authorisation ledger, on-demand IDRs, the hand-off from thread C to
      B-send, and `HostStatus` and what it holds
    - `backend.rs`: The public seam between thread C and what captures and
      injects for it: `Backend` (object-safe, not `Send`; `Box<B>` forwards
      every method under `#[deny(clippy::missing_trait_methods)]`, as every
      forwarding impl does), `Description`, `BackendCaps`, and, re-exported
      from `pb-mapper-desktop-platform`, what the platforms share with it:
      `CursorMode`, `Presented`, `Waker`, and typed failures — `BackendError`
      carries a `FailureKind` inside the `io::Error`, and `failure_kind`
      reads it back; match kinds, never text
    - `launch.rs`: `Launch` and `Launcher<B, F>`. One `Launch::prepare` per
      admitted session is the only dynamic call on a host's session path;
      thread C is `Engine<B: Backend>` on a concrete backend
    - `native.rs`: `PlatformBackend<P>`, the neutral glue that drives any
      platform's parts with static calls (desktop checks, held-input release,
      input validation, the video source's lifetime, the display-mode guard),
      and the opaque public `NativeBackend` / `native_backend()` that benches
      and decorators compose
    - `platform/`: `Platform` and its parts (`pb-mapper-desktop-platform`'s,
      re-exported crate-privately), chosen once at compile time: `Current` is
      `windows::Windows` on Windows, `macos::Macos` (`pb-mapper-desktop-mac`)
      on macOS, `android::Android` (`pb-mapper-desktop-android`) on Android
      and the uninhabited `unsupported::Unsupported` elsewhere (Linux). No
      platform `cfg` above this module, except the viewer's
      Android 60 fps rule, the `windows` re-export and the macOS Keychain
      sealer in `trust.rs`. `host_support()` replaces the old `capabilities()`,
      and on macOS and Android carries `permissions` (`HostPermissions`), which
      `request_permission(Permission)` asks the owner for on macOS and only
      reads on Android; `displays()` lists
      displays, chosen by `DisplaySelection` with the device name
      (`\\.\DISPLAYn`, or a Mac display's UUID) as the stable key.
      `CursorSource` reads the pointer and, where `SHAPES`, its shape;
      `Injector` takes keys, text (never `\n`, `\r` or `\t`: the neutral
      `Input::typed` taps Enter and Tab) and, where `PHYSICAL_KEYS`, keys by
      place. `synthetic.rs` is the test platform (pulled or pushed encoder,
      shapes, a log of what it typed). `login.rs`, pure, says what the Windows background service's tick asks about
      its owner's login: the token and SID in full, a session query every
      5 s, or nothing. `awake.rs`, pure too, is
      when the Windows host keeps the display and the system awake, and the
      watchdog's loop that decides it: from the first capture after an idle
      spell until 2 s after the last. How to add Linux is "Platforms" in
      `docs/remote-desktop.md`
    - `platform/windows/`: the ordinary desktop, `video/` (Desktop Duplication →
      D3D11 → Media Foundation H.265 or H.264, the fused `VideoSource`: the
      `Encoder` in `mod.rs`, opened in `open.rs`, fed in `submit.rs` and drained
      in `drain.rs`, its capture thread in `capture_thread.rs`, which thread C
      arms when its tick finds nothing new and which waits for DXGI's next
      present, converts it and wakes thread C (on `codec/present_waiter.rs`,
      neutral), the Media Foundation encoder in
      `codec.rs`, which `codec/open.rs` finds and sets up and whose watcher
      thread (`codec/events.rs`) waits for the MFT's events and wakes thread C,
      the D3D11 video processor in `converter.rs`, which turns, crops or scales
      each picture into its NV12 sample, the HDR tone map in `tonemap.rs`, which
      draws each picture of an FP16 (Windows HDR) desktop as SDR at the
      display's SDR white level before the video processor converts it and,
      failing alike each time, turns FP16 duplication off for the process, the
      per-adapter H.265 probe in `probe.rs`; H.265 only for a viewer that lists
      `h265`, on a GPU whose hardware HEVC encoder passes a probe kept per
      adapter, and one encoder failure turns it off for the process; H.264 in a
      High profile with CABAC, Baseline where the encoder refuses High or may
      reorder in it, and for the process once a High encoder failed or reordered
      in it), `gpu_priority` (the capture device's GPU thread priority and the
      process's GPU scheduling class, raised while an encoder that asks for it
      lives), `input` (enigo, and `SendInput` for absolute moves and physical
      keys' scancodes), `pointer` (what `input` and `cursor` share of a move:
      the injected pixel until it shows, the move's absolute coordinate, and
      placing the pointer while a window that UIPI keeps moves from, or that was
      in front when `SendInput` refused one, stays there), `cursor` (the shape
      once per new `HCURSOR`: kinds from the `LoadCursorW` handles, bitmaps from
      `GetIconInfo`/`GetDIBits`), `still`, `timer`, `power` (the
      display and system power request a watchdog thread holds while capture
      calls and pointer reads touch it, and the wake of a dark display), `mf`,
      `dpapi` (the one DPAPI call every Windows store uses), `win32` (the Win32
      glue the host and the helper share), `modes.rs` and `helper/`
    - `platform/android.rs` and `platform/android/tests.rs`: the Android
      platform at the path it had, and its tests, which drive it on every
      platform through `PlatformBackend` and a whole host over a real relay,
      against a phone played by threads
    - `platform/windows/helper/`: The opt-in UAC/Winlogon service —
      `service.rs`; the workers it starts (`worker.rs`, `child.rs`) and a
      worker's binding to the input desktop (`binding.rs`); `pipe.rs`, and
      `transfer.rs` (the pipes' quotas and the service's relay buffers);
      `install.rs` and `readiness.rs` (whether the installed helper can be used
      or is offered Update); `background.rs` and `background/`, its own host and
      that host's grant at rest; `os/`, its Win32 glue by concern. The service
      side and the `pb-mapper-desktop-helper` binary need `--features
      windows-helper`. `HELPER_PROTOCOL` (now 17) and the `.v<n>` pipe names
      change together; an installed helper of another protocol, or of another
      build (its executable differs from the one bundled with the app), is
      offered Update. Protocol 17 adds live operators, saved limits,
      scoped revocation and manager invitations to the local pipe.
      Protocol 13 adds the background host’s keep-awake setting
      and an operation to change it during sharing. Starting with protocol 12,
      the worker pushes between its answers, every record tagged by `kind`
      (`oop/proto.rs`'s `Record`: `reply`, `unit` with its bytes, `failed`,
      `pending`, `fresh`, `pointer`); `Request::Stream` turns the pushes for a
      streaming host on and off; `Request::Video` lost `submit` and `wait_ms`,
      and its answer dates the picture it submitted (`presented_ago_us`,
      `presented_count`); `Input::Scroll` inside `Request::Input`, and
      `StartCaps.hires_wheel`, whether the worker injects it. The worker's loop
      (`oop/server.rs`'s `work`) waits on the wake its encoder and capture
      thread share with the exchange, and the app's `RemoteBackend` keeps one
      I/O thread that demultiplexes answers and pushes in order, so thread C
      neither polls nor long-polls the worker; a pushed pointer that changed
      wakes thread C, which samples it at once (`Backend::cursor_changed`).
      Protocol 11: `Request::Adapter` and `Response.adapter`, the GPU and driver
      that drive the worker's display (`AdapterKey`, named by the platform
      through `oop/server.rs`'s `NamedAdapter`), asked only for a viewer that
      decodes H.265; the `H265` answer names the GPU only when it is that GPU's
      probe, and `oop/client.rs` keeps it under that GPU for the host's process,
      so a later worker on it is not asked again. Protocol 10:
      `Response.submitted`, `false` only in the answer to a capture whose source
      had no new picture, so thread C keeps its tick armed and polls; absent
      means the tick was spent. Protocol 9: `HostStatus.viewers` across the
      background host's status pipe (`HostStatus.viewer` remains the primary
      entry). Protocol 8: `Request::CursorShape`, `shape_serial` on every answer
      that observed the pointer once shapes were asked for, the shape's
      `ShapeHeader` with its bitmap as the byte record (one round trip per new
      shape), `Input::PhysicalKey` inside `Request::Input`, and
      `StartCaps.{cursor_shapes, physical_keys}`. Protocol 7: `Start`/`Attach`
      carry `display_device`; `DisplayModes`, `SetDisplayMode`,
      `RestoreDisplayMode`; responses carry `failure` (a `FailureKind`), `caps`,
      `modes`, `restored`. A worker exits 3 with modes outstanding, and the
      service then runs `helper restore <session>` (10 min), as it does at its
      start for any journal left; it ends that run only once a new worker in the
      session has attached. `Start` and the display-mode calls are bounded by 20
      s (`MODE_TIMEOUT`), every other call by 3 s
    - `oop/`: the out-of-process backend over any byte transport: `proto`,
      `ipc` framing, `RemoteBackend` (`client.rs`, with the I/O thread in
      `client/link.rs` that owns the transport and keeps what the worker
      pushed) and `serve<B>`, the
      worker's loop `work` and `exchange` (worker), tested on every target
      over `tokio::io::duplex` against the same loop on the synthetic
      platform. Both ends validate input; neither check may go
    - `privileged/`: the public helper facade on every target —
      `support()`, and on Windows `status`, `request_installation`,
      `background::{configure, adopt, Options::resume, …}` (the app's
      hand-off to the service) and `background::{readiness, status_of}` (a
      status read that checks the helper once)
    - `codec/`: The codec crate's modules where the Windows platform names
      them, the seam's `codec_error`, and `present_waiter.rs`, the thread a
      push capture source's pictures come from while thread C's tick wants
      one (the Windows host's DXGI capture), with thread C's rule for when it
      needs that source again
    - `modes`: the display-mode journal, `pb-mapper-desktop-platform`'s, at
      the path it had
    - `platform/windows/modes.rs`: `WinModes` over `EnumDisplaySettingsExW` /
      `ChangeDisplaySettingsExW` — `CDS_TEST`, then dynamic (`dwFlags` 0),
      never `CDS_UPDATEREGISTRY` or `CDS_GLOBAL`; a NULL `DEVMODE` puts the
      registry mode back. `filter_modes` is the pure filter (depth,
      orientation, ≥ 800×600, 64 at most)
    - A mode change (远程分辨率, Remote resolution) needs the `display_mode`
      capability on both ends and control; the owner's
      `Host::restore_display_mode` needs neither. The host restores at session
      end, on revoke and on the owner's Restore — never on release, pause or a
      fresh grant — and never fights a mode the owner set meanwhile.
      `recover_display_modes(state_dir)` replays a journal a crashed host
      left; every `Host` start does it too, and after each session, backing
      off from 2 s to a minute
    - A display switch (远程显示器, Remote display) needs the `display_switch`
      capability on both ends and control. Only a `PlatformBackend` built by
      `open` lists it (the app's own host on macOS, Windows and Android,
      where a phone has one display to list); the helper's
      worker, `RemoteBackend` and the fallback caps do not.
      `worker/displays.rs` keeps the room's `DisplayList` (16 at most), read
      on context changes and every 2 s, only while a viewer reads it, and runs
      `select_display`: a changed mode goes back, `Backend::select_display`
      opens the platform's parts again for the new display, and the context
      check that follows gives every viewer a new generation from an IDR. A
      new room shares the host's configured display again
    - Hosts start with `Host::builder` / `Host::start(client, HostOptions::new
      (service))`, whose defaults are the tunnel's: LAN first, then direct,
      then the relay, and `lan_tcp` on. `Host::{identity, restart_on,
      switch_display, rename}` and `privileged::background::adopt` hold what
      the FFI used to
    - `trust.rs`: `Sealer`, `CurrentUser` (current-user DPAPI under the app's
      constants), `Keychain` (macOS: AES-256-GCM under a key the login Keychain
      keeps), `KeyFile` (AES-256-GCM under a key in a file only its user
      reads, mode 0600, made at the first seal: what Linux, with no keychain
      to count on, has; it keeps what it seals from the machine's other users
      and no further), `RelayScope`, `Remembered<T>`, `TrustFile<S, T>` — the app's
      `desktop-trust.dpapi` format plus `display_device` — and `write_durably`
      (`pb-mapper-desktop-platform`'s, which the display-mode journal writes
      through); `F/desktop/trust.rs`
      is a thin wrapper over `TrustFile<CurrentUser, Settings>`
    - `watch.rs` (and the viewer's): `Host::watch`, `Viewer::watch` — status as
      a `tokio::sync::watch` (`pb_mapper_core::watch::sampled`), sent when it
      changes, per-frame fields aside, ending with the host or viewer; and
      `Host::changes` (`HostChanges`), a wake with no status that the host and
      its sessions bump where what the status shows changes, so nothing samples
      an idle host
  - **`pb-mapper-desktop-platform/`**: The seam between the host and an
    operating system, which each platform fills, as computer use's
    `pb-mapper-computer-backend` is: `parts.rs` (`Platform` and its parts,
    `Desktop`, `VideoSource`, `Injector`, `CursorSource`, `DisplayModes` and
    `StillCapture`, with `ShapeReads`, `NoModes`, `Presented`, `CursorMode`
    and `DisplaySelection`), `failure.rs` (`BackendError`, which carries a
    `FailureKind` inside the `io::Error`, `Permission`, `failure_kind` and
    `codec_error`), `support.rs` (`HostSupport`, `HostPermissions`,
    `UnsupportedReason`), `modes.rs` (display modes, platform-neutral: the
    journal, `display-modes.json` in the host's state directory, written
    durably before any change; the per-display claims of one process, the
    first original and the latest mode set, the last holder restoring;
    `recover`, which replays an entry only in the scope it was made in,
    `DisplayModes::scope`: the login and the monitor, and drops one for a
    display that is gone; and `SETTLE`, 3 s after a change,
    `display_changing`), `wait.rs` (thread C's one wait and the `Waker` a push
    source wakes it by: on macOS a kqueue timer marked `NOTE_CRITICAL`, which
    the kernel does not coalesce, and a user event for the wake,
    `wait/macos.rs`; on Windows a high-resolution waitable timer,
    `wait/windows.rs`; elsewhere a condition variable) and `write_durably`.
    The `#[non_exhaustive]` types the platforms build or the host matches have
    `#[doc(hidden)]` `Exhaustive*` mirrors, so a new kind or field does not
    compile until each decides. The host re-exports all of it at the paths it
    had.
  - **`pb-mapper-desktop-mac/`**: The host's macOS platform (macOS 12.3 or
    later; compiled, linked and unit-tested in CI, with capture and streaming
    verified on an M3 Pro): `lib.rs` (`Macos`, its `support()` and the Screen
    Recording and Accessibility permissions), `capture.rs` (ScreenCaptureKit,
    its minimum interval changed live, and the display's refresh;
    `capture/content.rs` the shareable content, a display's filter and the
    failures a session reads) and `encoder.rs` (`VTCompressionSession`, its
    properties in `encoder/session.rs`, every call on its own submit thread
    (`encoder/submit.rs`), which thread C hands pictures, bitrates and
    expected frame rates through a one-slot mailbox; low-latency rate control
    with QP up to 51, its dropped pictures counted, and its output callback in
    `encoder/output.rs`) fused in `video.rs`, which pushes, holds VideoToolbox
    to two units in flight and keeps both for a new frame-rate limit;
    `frame.rs` (a size not a multiple of 16 coded padded to one, the capture
    drawn into its top left and the SPS cropping the rest); `cadence.rs` (the
    interval between pictures from the refresh and the pace, and when it
    changes); `desktop.rs` (displays by UUID, the lock and console check),
    `geometry.rs` (points and pixels), `input.rs` (`CGEvent`), `clicks.rs`,
    `keys.rs` (`Key` and HID usages to `kVK_*`), `cursor.rs` (position, and
    the shape when the cursor seed moves), `pointer.rs` (the move `input.rs`
    and `cursor.rs` share), `pixels.rs`, `modes.rs` and `mode_list.rs`
    (app-only Core Graphics modes), `still.rs` (`SCScreenshotManager`),
    `timer.rs` (App Nap held off), `power.rs` (a sleeping display lit by a
    declaration of local user activity, not the built-in panel behind a closed
    lid) and `wake.rs` (its pure rules: at most once every 2 s, and a display
    that turns off under capture only after 1 s), `keychain.rs` (the host's
    sealer), `cf.rs` (Core Foundation glue, symbols looked up at run time).
    Its pure modules build and are tested everywhere; `tests.rs` runs only on
    macOS
  - **`pb-mapper-desktop-android/`**: The host's Android platform (Android 11
    or later, `MIN_SDK` 30; built everywhere, and tested on every platform by
    the host's `platform/android/tests.rs`, run on no phone yet): the phone
    shared as a desktop, over `pb-mapper-android-bridge`, naming no Android
    API but a system property (`sdk_level`). `lib.rs` (`Android`, whose
    `Grant` is the owner's consent: `acquire` claims the screen share the
    app's screen-share service attached, and fails `PermissionMissing` without
    one; `support()` with `permissions`, the screen shared now and the
    accessibility service on; `AndroidDesktop`, the default display in its
    rotation, another consent under a running host being another desktop;
    `NoCursor`; `AndroidStill`, one JPEG read back from the share), `video.rs`
    (`AndroidVideo`, the fused source: thread C paces each submit, and the
    service draws the mirrored display into a video encoder, hardware first,
    on the GPU; a liveness repeat on a still screen, one more submit for a
    unit an encoder keeps back (`NUDGE_PERIODS`), dropped and late units, and
    the stall rule judged by the unit after the oldest; `sizes`, the encoded
    sizes tried in turn; `retune`, which keeps an encoder the new limits leave
    at its size), `input.rs` (`AndroidInput`: the left button a finger, the
    right Back, the middle Home, a scroll a finger that lands, travels and
    lifts once scrolling stops (`NOTCH_DP`, `CONTINUOUS_NOTCH_DP`, `EDGE`,
    `SCROLL_IDLE`, `LIFT_REST_MS`, `MOVE_MAX_MS`), on whole pixels, and the
    queue cut when the controller loses the phone), `keys.rs` (key codes under
    a meta state, and Android's system shortcuts as global actions: Esc and
    Meta+Backspace Back, Meta+H and Meta+Enter Home, Alt+Tab and Meta+Tab
    Recent apps, Meta+N Notifications). How it works is "An Android phone as a
    host" in `docs/remote-desktop.md`
  - **`pb-mapper-desktop-viewer/`**: The viewer
    - `lib.rs` connects (`calls.rs` holds what an app asks of a running
      viewer, `shared.rs` the state the API, the reader, the writer and the
      sink share), `session.rs` runs its network session, `standby.rs` the
      standby on the other path, `config.rs` is what it offers, `outbound.rs`
      what it sends in priority order, `recovery.rs` and `fps_cap.rs` its
      keyframe recovery and frame-rate cap, which the window's display bounds
      (`Viewer::set_display_refresh`), `stats.rs` and `status.rs` what it
      reports, and `sink.rs` its one hand-off to a native consumer, which is
      also where a presentation is validated. A direct path's `ViewerLink`
      carries its `transport`; over TCP its round trips are only the
      handshake's
    - `Resolution::default()` is `Native` (the display's own size, up to
      3840×2160); `ViewerConfig::for_decoders(Decoders, …)` makes the offer —
      H.265 wherever its decoder exists, then H.264, else JPEG — and
      `VideoLimits::clamped` fits the limits inside the first decoder's largest
      picture, long edge against long edge
    - `supervisor.rs`: `RetryPolicy`, the pure `Reconnect` (the app's Dart
      policy: backoff 1, 2, 4, 8, 15 s within 120 s; `protocol` at most 3 in a
      row; a 5 s stall; one H.265 → H.264 fallback) and `Supervisor`, which
      connects, waits on each viewer and keeps the control choice and preset.
      The app keeps its own Dart policy; this serves SDK integrators
    - `Viewer::input_state` gives the agent a copy of the control state
      and the current presentation's freshness. The full `ViewerStatus`
      uses the same fields. `Viewer::matches_target` compares the display,
      desktop and access revision while the state is locked.
    - `mapping.rs`: `DesktopView::display_point`, `Input::text_chunks`
  - **`pb-mapper-desktop/`**: Every item of the host, the viewer and the
    protocol at the path it always had, the `pb-mapper-desktop-helper` binary
    (`src/bin/helper.rs`, with `--features windows-helper`), the end to end
    session tests and the examples
    - `tests/session.rs` here and `tests.rs` in the host and the viewer: tests
      over a real relay and TLS, the first end to end; the host's `test_util.rs`
      and the viewer's `test_support.rs`: what their tests share (`until`,
      `Presenting`, the `Pixel` backend). The host and the viewer each list
      the other as a path-only dev-dependency, which publishing drops, so
      a test can run both ends. Their larger modules keep their own
      `tests.rs` or `tests/`
    - `examples/`: Capture, transport and viewer probes, `video_bench` (the
      Windows capture and encode benchmark, which also counts the encoder's
      calls: allocations, time and thread cycles per unit), `host_send_bench`
      (a relay, a host with a synthetic encoder and a viewer in one process,
      counting allocations per video unit), `direct_cc_bench` (Cubic against
      BBR for synthetic video under the host's credit window, over two quinn
      endpoints with the direct transport joined by the testkit's
      `lossy_quic_pair`),
      `pipe_relay_bench` (the helper's
      unit path through two named pipes and a service-style relay, on Windows:
      time per unit, pushed as protocol 12 sends it or answered as protocol 11
      did, and the writes and reads each took), `deployed` (the selftest, native
      size by default), `input_acceptance/` (native input into a window of its
      own, on Windows: Unicode text, line breaks, physical keys and an input
      method's composition, and the pointer's shapes over it) and
      `display_mode_probe/`, the hardware acceptance of
      display modes, which changes the display it runs on; `probe_support/`
      holds what the probes share (their relay configuration, `--name value`
      options and SDK clients)

- **`pb-mapper-android-bridge/`**: The seam between the Rust hosts and the
  app's Android services, with no OS API and no JNI, built and tested on
  every platform; `lib.rs` draws it, and `shared()` is the process's set of
  queues, which the services and the hosts both reach. Every queue is
  pull-only: a service's thread asks for its next piece of work and reports
  back, and a service that goes away detaches its session. `calls.rs`
  (computer use's answered JSON calls, with an answer's binary data, one
  service session at a time), `input.rs` (a controller's input, never
  answered: a finger as one stroke Android continues piece by piece, moves
  waiting behind a busy service merged into one piece, global actions,
  keys and text, one deferred op, the scroll finger's lift, and `cut`,
  after which what waited is dropped and what the service already took is
  no longer `wanted`),
  `capture.rs` (the screen-share service's capture and encoder: open,
  submit, rate, pause and close, one slot each, so nothing queues per
  picture, and stills, a few waiting in turn and each answered by its id;
  pictures, units, a rotation and failures reported back unasked; an
  encoder is an epoch; a host claims the session and keeps its number,
  letting go releases only a claimed one, one no host claimed detaches
  after `CLAIM_WAIT`, and the ended hook hears when the consent ends under
  a host or another takes its place; tests in `capture/tests.rs`),
  `keycodes.rs` (Android's `KEYCODE_*`, `META_*` and `GLOBAL_ACTION_*`
  numbers)
- **`pb-mapper-computer-proto/`**: What a computer host and its controller
  say: `message.rs` (`Header`, the `op`-tagged `Request`, every reply,
  `Failure` and `FailureKind`, the limits), `geometry.rs` (screen space,
  `CaptureMeta::to_screen`, `fit_within`), `keys.rs` (`Chord::parse` of
  `"cmd+s"`, HID usages), `invite.rs` (`pbc1.`)
- **`pb-mapper-computer-elements/`** keeps the last four accessibility trees.
  `Snapshots<T>` resolves each `s<snapshot>:<index>` against the original
  nodes. Windows retains UI Automation handles, macOS retains AX elements
  and Android stores a set of available actions per node. Android's
  `PhoneTree` retains the actual nodes. The controller uses the same
  `TreeHistory` limit for click fallback.
- **`pb-mapper-computer-backend/`**: `ComputerBackend`, `Picture`,
  `BackendInfo`; `picture.rs`: `plan_capture` (what part of which display,
  at what size); `unsupported.rs`: no GUI elsewhere
- **`pb-mapper-computer-mac/`**: ScreenCaptureKit stills through ImageIO,
  CGEvent input, the window server's list, the AX tree (`ax.rs`, snapshots
  of retained elements)
- **`pb-mapper-computer-win/`**: xcap stills (`encode.rs`: PNG, else
  JPEG), `SendInput`, `EnumWindows`, UI Automation (`uia.rs`, one
  `BuildUpdatedCache` per tree)
- **`pb-mapper-computer-android/`**: The Android backend over the bridge's
  `calls`, which names no OS API and tests on every OS: `device.rs` (the
  calls and answers the Kotlin service, `PhoneCalls.kt`, speaks), `input.rs`
  (clicks as taps, right clicks as long presses, drags that rest before
  they lift, scrolls as swipes kept off the edges, and a button pressed,
  moved and released within one request as one finger; a press without its
  release is refused), `keys.rs` (bare `back`, `home`, `recents`,
  `notifications`, `quick_settings`, `power` and `lock` as global actions,
  other chords as key events), `tree.rs` (the window's nodes flattened as
  every host serves them, and the snapshots `ui_act` resolves). `lib.rs`
  takes a screenshot the accessibility service cannot take from the screen
  share instead, as a JPEG, while the owner shares the screen, never for a
  secure window; the pointer is remembered per action performed
- **`pb-mapper-computer-shell/`**: `exec.rs` (`exec`, its output read
  while the child runs, `Capture` keeping both ends), `jobs.rs`
  (background jobs, a ring addressed by absolute offsets, the tree finished
  when its first process exits), `files.rs`; `process/`: process groups
  on Unix, suspended children put in job objects on Windows, the host name
- **`pb-mapper-computer-host/`**: The served machine
  - `service.rs`: `ComputerHost` — the loopback listener it registers, TLS
    under the shared identity, the token, handshakes bounded apart from the
    controllers' places, dispatch, `forward`
  - `backend.rs`: the one GUI thread that owns the native backend
- **`pb-mapper-computer-ocr/`**: `Match`, `TextBox`, `pick` (a click
  takes only one best exact or whole-word match); `vision.rs`: Vision on a
  macOS controller
- **`pb-mapper-computer-actions/`** owns a bounded in-memory receipt ledger
  per driver. A caller and opaque action ID reserve a single submission.
  The record survives a cancelled wait and contains no input or image data.
  The local activity view reads up to 64 recent tools from a lazily created
  ring. Calls borrow the history. Streamed responses keep it alive until
  completion. An evicted tool cannot update a reused slot.
- **`pb-mapper-exchange-proto/`** defines the bounded headers and limits for
  the [shared workspace](agent-remote-control.md). An outgoing request can
  borrow a filename, file ID and session ID. The receiver owns its strings.
- **`pb-mapper-exchange/`** serves one host-selected `Room`. The desktop
  and computer hosts check control and reserve capacity before accepting an
  upgrade. The room holds temporary files, chat and explicitly shared text.
  An SSH upgrade releases its request slot and takes one of four SSH
  slots until disconnect. A full list response can echo the session to
  advertise `SshInfo`. Only a new mapping requests a watch on that
  pipe. A second echo confirms that the host has reserved one of eight
  observer slots. Profile checks and port changes use ordinary request
  slots even when every observer is in use. Only observer connections
  accept single-byte keepalives. On older hosts the controller checks
  the pinned room revision instead.
  Each viewer or driver peer owns at most one loopback SSH listener.
  Rebinding swaps the listening socket after a successful bind and keeps
  established streams alive. Ending the grant closes the listener and
  all its streams. A listener keeps only a weak `Route<C>`, which checks
  the certificate and room on every dial. The owner can withhold SSH from a
  running room (`allow_ssh`): its streams and watches end, and files and
  messages stay. It can withhold the clipboard as well (`allow_clipboard`):
  the shared text is dropped and the other ends' is refused, while an
  incremental list response echoes the session only as long as it is taken,
  so a viewer stops before it sends a copy. `Endpoint<C>` uses the viewer's or driver's `Connector`
  for the authenticated handshake. `Channel<S>` keeps
  one reusable header buffer per stream. Only reads on a stale pooled
  connection can be repeated. File transfers check size and SHA-256.
- **`pb-mapper-ssh/`** renders the one SSH command over that loopback port.
  The system SSH client authenticates the user and verifies the SSH host
  key.
- **`pb-mapper-computer-steps/`** validates a complete script before sending
  input. A script holds the driver's input turn and reports progress to a
  caller-provided callback. The app and gateway share the same interpreter.
- **`pb-mapper-computer-agent/`**: The controller
  - `remote.rs`: `Remote`, the pinned connections (one for the GUI, up to
    four for work), resend only what changes nothing; `desktop.rs`:
    `DesktopLink`, a JPEG viewer that presents every picture and sends the
    desktop's input. A Tokio watch channel keeps only the latest JPEG.
    The picture thread reports presentation before waking readers. They
    check the frame's generation, request ID and arrival time before use.
  - `driver.rs` holds the fallback chain and caller handles.
    `driver/screen.rs` binds captures to the caller, connection and frame.
    In the fallback chain a computer service only a desktop invitation
    implies (`implied`) falls back when it refuses. `driver/service.rs`:
    what only the computer service answers (windows, commands, jobs,
    files). `driver/session.rs`: its connections over time, the remote
    desktop session opened when needed, let go of when idle
    (`release_idle`) and for good with the driver (`close`, after which it
    connects nothing more)
  - `tests/computer.rs`: a scripted computer and a synthetic desktop over a
    real relay — the native path, the secure-desktop fallback, a forged
    token, the MCP loop
- **`pb-mapper-computer-sessions/`** keeps weak references to the app's
  viewer and agent connections for one invitation. It samples only the
  active path, names a standby separately and keeps the last 64 observed
  changes. The allowlist excludes addresses and service names. A driver
  also exposes the last picture's age, idle and native retry estimates,
  and an optional caller report about application availability. None of
  these observations renews an idle connection.
- **`pb-mapper-computer-fleet/`**: `Fleet`, the computers agents may use
  (this one, remembered, added), each with a `Driver` made when first
  worked and kept while it is reached the same way, and let go of when its
  computer leaves or the relay changes. The idle sweep drops connections
  and invalidates their input context while retaining action receipts.
  The fleet runs `check` and `preview` on a driver of their own, a
  preview bounded by what its bytes decode to; `Reach`, an invitation of
  either kind as a computer; `computer_from_desktop`, the computer service
  a `pbd1.` implies
- **`pb-mapper-computer-mcp/`**: the agent's tools apart from what carries
  them: the catalogue (`tools.rs`; a fleet's adds `computer` to every tool
  and `list_computers`, and has pixels name their capture), each call's
  structured answer (`call.rs`, `reply.rs`: JSON for programs, text and
  pictures for a model), how results read (`format.rs`), and the JSON-RPC
  handler (`rpc.rs`) that serves one computer over stdio (`lib.rs`) and a
  fleet over HTTP
- **`pb-mapper-computer-gateway/`**: a fleet for agents on this machine
  - `server.rs`: `Gateway`, HTTP/1.1 on both loopback addresses
    (127.0.0.1 and ::1, one port, so nothing else can take ::1 and the
    token sent to `localhost`; hyper), bounded calls, bodies and MCP
    sessions, a slot only for a call that drives a computer, and a sweep
    that lets go of what no agent used for three minutes;
    `conn.rs`: one connection, whose client is closed when it sends no
    first request in time or takes nothing of an answer for a minute;
    `places.rs`: the connection places, where one with no request under
    way and nothing left to send gives way to a new connection; `guard.rs`: loopback
    Host and Origin only (DNS rebinding), the bearer token compared in
    constant time; `routes.rs`: REST under `/v1`, a call that waited
    refused once the token was reset; `mcp_http.rs`: MCP Streamable HTTP,
    JSON answers, no event stream
  - `tests/gateway.rs`: REST and MCP over a real relay, the guards, and
    a desktop-only machine worked through its remote desktop
- **`pb-mapper-computer-cli/`**: `pb-mapper-computer` (`serve`, `mcp`,
  `gateway`, `exec`, `proxy`, `screenshot`, `status`); on macOS its
  main thread serves the main dispatch queue, which Vision needs

- **`pb-mapper/`**: The published SDK facade; `desktop` re-exports the
  remote desktop. `examples/desktop_{loopback,host,viewer,control,
  supervised,display_mode}.rs` with `examples/desktop_support/` (in-process
  relay, synthetic `Backend`, renderer thread); `desktop_loopback` runs on
  any OS and in the Linux CI job. `desktop_ui_host` is the safe host for
  checking the viewer apps on a real screen: a recorded clip as the desktop,
  a pointer shape per band, every input logged, and `controller.json` for
  the acceptance entry (`scripts/test/desktop-ui-acceptance.md`). The FFI
  takes this crate with `desktop`, `p2p` and `relay-quic`, and with
  `port-mapping` everywhere but iOS; the workspace dependency on it has its
  default features off. `tests/default_path.rs` pins LAN → direct
  → relay as every entry point's default; `pb-mapper-client` alone is
  relay-only, as its crate docs say

- **`pb-mapper-node/`**: The Node-API bindings over the client SDK, which
  `js/` builds. `lib.rs` states the boundary's three rules (numbers narrow,
  enums cross as strings, errors flatten); `client.rs`, `tunnel.rs` and
  `admin.rs` are the `Client`, `Registration` / `Connection` and `Admin`
  classes, `readers.rs` the events and metrics JS pulls one at a time,
  `diagnostics.rs` the SDK's diagnostics as JS objects, and `convert.rs` the
  conversions at the boundary

- **`pb-mapper-testkit/`**: Test support only; nothing shipped depends on it
  - `relay.rs`: `Relay` — a live server on a loopback port with its own auth
    state, which retains its `AuthRuntime`, so a case can issue, renew, and
    revoke credentials without the admin wire protocol; `loopback_direct` /
    `loopback_quic` put direct coordination and the QUIC carrier on loopback
  - `tunnel.rs`: `TunnelSpec` / `Tunnel` / `TunnelHarness` — echo server plus
    `register` plus `connect`, on loopback ports
  - `sdk.rs`: `admin_client` / `publish` / `subscribe` — the SDK side of a
    case, each ready before it is handed back
  - `echo.rs`, `traffic.rs`: `tcp_echo` / `udp_echo`, each stopped by
    dropping the `Echo` it returns, and the framed and raw traffic drivers
  - `control.rs`: A protocol-v2 control connection registered by hand
  - `shaped.rs`: `Shape` / `shaped_link` — a TCP hop with delay and rate
    adjustable while connections run, owned by the `ShapedLink` it returns,
    shared by the remote desktop's tests
  - `lossy.rs`: `LossyShape` / `lossy_udp` — a UDP hop that loses
    datagrams from a fixed seed, delays them in one ordered queue each way
    and polices them to a rate, for QUIC over a lossy long path;
    `lossy_quic_pair` builds both ends of one QUIC connection across it,
    under the transports the caller passes
  - `poll.rs`: The one readiness loop every probe polls with
  - Tests log as the binary does: the crate includes the CLI's
    `src/bin/pb-mapper/logging.rs` by path. `TEST_ADMIN_KEY` is
    `pb_mapper_core::test_support`'s
  - A crate rather than `tests/common/mod.rs`: that module is compiled separately
    into every test binary, and whatever a binary does not use is reported as
    dead code — fatal under `-D warnings`

- **`pb-mapper-cli/`**: The binary, integration tests, and examples
  - `src/bin/pb-mapper.rs`: Argument parsing, dispatch, and `status`
  - `src/bin/pb-mapper/server.rs`: The `server` role — its flags, its
    authentication settings and where direct coordination listens
  - `src/bin/pb-mapper/tunnel.rs`: The `register` and `connect` roles, and the
    log kept of a running tunnel; its tests pin the flags' defaults
  - `src/bin/pb-mapper/admin.rs`: The `admin` subcommand
  - `src/bin/pb-mapper/logging.rs`: Where `tracing` goes (`RUST_LOG`,
    `PB_MAPPER_LOG_FORMAT`); `pb-mapper-testkit` includes it by path, so it
    names nothing else in this crate
  - `tests/e2e/`: One binary for the cases that can share a process —
    `tunnel_matrix.rs` (a UDP tunnel over the whole path),
    `key_namespaces.rs`
    (several keys in one allocated namespace, over TCP), `sdk.rs` (the
    client SDK's tunnels and administrator RPCs),
    `direct.rs` (direct sessions end to end) and `data_compatibility.rs`
    (mixed data formats on a real relay)
  - `tests/regression/`, `tests/regression_cli/`:
    Protocol-level cases in two binaries, each setting the process
    credential once (`regression/credential.rs`, which the other
    includes by path). `regression` is the relay against hand-rolled frames
    (`relay.rs`; `regression_cli` shares its `fixtures.rs`); it writes no
    environment and starts no
    process, so a relay closing a connection is seen to close it.
    `regression_cli` runs the
    `pb-mapper` binary. It is separate because a Windows child inherited every Tokio
    socket of the test process under mio 1.1, which mio 1.2.4 no longer
    allows
  - `tests/quic_relay.rs`: The QUIC relay carrier, in a binary of its own
  - `examples/`: `compatibility_relay`, the loopback relay
    `scripts/test_version_compatibility.py` builds at each revision;
    `relay_transport_bench`, TCP against QUIC relay on loopback;
    `resubscribe_bench`, what subscribes waiting for a publisher's
    replacement cost the relay; and `buffer_retention_bench`, the memory
    idle tunnels hold after a burst

#### Flutter UI (`ui/`)

The design and its rules are in `docs/ui-design.md`.

- **`lib/src/app.dart`**: The root — owns the store, the preferences, the
  galaxy's state and the remote desktop's (`ViewerHost`, `RemoteDesktop`,
  `SharingChrome`); chooses first-run setup, the six pages, or the remote
  viewer in their place while `ViewerHost.showing`; runs the tray, which
  also says when this computer is being viewed

- **`lib/src/pages/`**: One file per place
  - `overview_page.dart`: The galaxy, with a floating summary and details panel
  - `tunnels_page.dart`: Shares and connections, and a count leading to Relay
  - `relay_page.dart`: The relay as a whole — whether it answers, who this
    computer is to it, and its sections, which live in `relay/`: services,
    connections, and (administrator key only) credentials and security, plus
    the relay this computer can run itself
  - `logs_page.dart`: The log stream, filtered by level and word
  - `settings_page.dart`: Relay, credential, setup string, *Try the local
    network first* and *LAN transport* QUIC / TCP (both saved at once,
    outside the relay form, and serialised in `AppStore`), theme, language;
    Test says what the relay answered, or why it did not
  - `setup_flow.dart`: First run — relay, then what to do, then that tunnel
  - `tunnel_editor.dart`: The one share/connect form, and `followTunnel`
  - `tunnel_actions.dart`: Start/stop, delete, copy — shared by list and panel
  - `remote/`: The Remote desktop page — `remote_page.dart` lays out the
    remembered computers (`computer_list.dart`, or
    `computer_list_compact.dart` on a phone) and, where this device cannot
    be shared, the note that says why; `device_orbit.dart` is the orb in
    its title bar (`DeviceOrb`, ringed while shared, with a dot while
    agents may use the device), its orbit of planets (share, AI agents,
    add) and each planet's panel, routes that carry the page's scope
    (`AppScope.around`). The sharing panel is `host_card.dart`: one button
    until the device is shared (on Android through its consent each time
    over the `pb_mapper/phone` channel), then `host_sharing.dart` with the
    invitation and `invite_qr.dart`, `host_tiles.dart` with a tile for each
    thing the invitation opens, `host_viewer_panel.dart` with who is there
    and `host_more.dart` with what is set once; `host_parts.dart` holds
    what they share. `exchange_panel.dart` is the conversation of files and
    messages and `exchange_ssh.dart` the SSH panels. `add_computer.dart` and
    `invite_scanner.dart` recognise a pasted or scanned invitation before
    connecting; `remote_actions.dart` holds the confirmations
  - `remote/agents/`: The AI agents panel (`agents_section.dart`) —
    `agent_access_card.dart` (one button that turns the local endpoint on
    and shows what to paste; addresses, token and port folded) with
    `connect_agent_sheet.dart` and `agent_snippets.dart` (Claude Code,
    other MCP clients and curl), `agent_computers_card.dart` (the devices,
    their workbench, and a menu to test, look, rename and remove) with
    `add_agent_computer.dart`; on Android only `agent_host_card.dart`, the
    phone's own switch for agents; `agent_widgets.dart` holds what they
    share
  - `remote/viewer/`: The viewer, shown by `viewer_screen.dart` in place of
    the shell. `viewer_stage.dart` (picture, remote cursor, overlays) is
    shared by `desktop_viewer.dart` (title bar, floating toolbar, menus) and
    `touch_viewer.dart` (gutters, modifier bar, minimap, virtual mouse,
    gesture sheet). Input leaves through one door, `remote_input.dart`
    (which holds waiting modifiers back until what they modify, and swaps
    Ctrl and Cmd between an Apple and another side); touch is decided by the
    pure `touch_gestures.dart`, modifiers by `modifier_latch.dart`, hardware
    keys by the pure `KeyRouting.route` of `remote_keys.dart` (this
    computer's input method or the remote one's), the soft keyboard by
    `remote_text_input.dart`, which `desktop_keyboard.dart` also attaches on
    a desktop while the picture has the keyboard, with the composition
    overlay at the remote pointer (`RemoteComposition`) and, on Windows, the
    `pb_mapper/ime` channel (`ui/windows/runner/desktop_ime.cpp`,
    `ImmAssociateContextEx` on the Flutter view's window) that turns the
    window's input method off in the remote mode.
    `remote_cursor_layer.dart` decides how the pointer looks
    (`RemotePointerLook`: the local pointer in the host's shape, as a system
    pointer or the host's bitmap, a painted bitmap, or the generic arrow for
    an older host), `RemotePointerRegion` sets the local pointer over the
    picture and `RemotePointer` carries the choice. While this viewer
    controls, that pointer is `RemotePointer.shapeCursor`, a
    `RemoteShapeCursor` whose session switches the shape itself, with no
    rebuild: system kinds through the engine, bitmaps through the runners'
    `pb_mapper/desktop_pointer` channel (`lib/src/ffi/desktop_pointer.dart`;
    `windows/runner/desktop_pointer.cpp`, `darwin/DesktopPointer.swift` in
    the macOS runner only, `linux/runner/desktop_pointer.cc`).
    `remote_scroll.dart` turns a wheel's distance back into the notches this
    computer's embedder made of it (on Windows with the lines a notch
    scrolls, the Windows runner's `wheel_lines` on the same channel), keeps
    what falls short of a step, and carries a touchpad's fling on with this
    platform's scroll physics (`ScrollFling`), which `remote_surface.dart`
    drives from a ticker.
    `tool/pointer_latency.dart` times both paths against the rebuild they
    replace, and the painted pointer the bitmap path replaces, in a release
    build. `decoder_hint.dart` says, in the quality panel and under the
    codec choices, when an install would add a decoder here (the HEVC Video
    Extensions on Windows, GStreamer's decoders on Linux). The gestures and
    key rules are in `docs/remote-desktop.md`

- **`lib/src/shell/`**: Navigation and window chrome
  - `app_scope.dart`: `AppPage` (six places; the phone bar has five, Logs
    opening from Settings) and the `AppScope` every page reads;
    `AppScope.around` gives it again to what a route shows, which lies
    beside the page that opened it and not under it
  - `app_shell.dart`: Rail on the backdrop and a sheet, or a bottom bar
  - `navigation.dart`: The rail (with the relay's state at its foot and a
    dot on Remote desktop while sharing), the bar
  - `page_frame.dart`: A page's title bar, which is also the window's
  - `window_chrome.dart`: Drag areas and the Windows/Linux caption buttons
  - `sharing_indicator.dart`: While this computer is viewed, Disconnect
    viewer and Stop sharing — a capsule in the title bar, or a pill above
    every route where no capsule can be reached; a popup route that shows
    them itself (`ShowsSharingControls`, the Remote page's sharing panel)
    does not count as covering the capsule
  - `app_prefs.dart`: Theme, language, last page

- **`lib/src/state/`**: `AppStore` (every read and write, kept fresh by the
  change stream), `RelayStore` (the Relay page's reads and the administrator's
  changes, polled only while that page is on screen) and the `Tunnel` model.
  `ComputerUseStore` (`computer_use_store.dart`: `computer_use_restore`
  once at start, read again on the `computerUse` and `desktopHost` events,
  and every ten seconds only while the page shows it; writes queued so each
  keeps what the one before it left).
  The remote desktop: `DesktopStore` (`desktop_store.dart`; its views —
  host, session, stats, the native decoder's stats — each notify only their
  own listeners, never `AppStore`), `RemoteDesktop` (`remote_desktop.dart`: which computer is
  open, Back pausing it, remembering at the first picture),
  `RemoteComputerStore` (`remote_computers.dart`: the remembered list and
  its thumbnails), `ExchangeStore` (`exchange_store.dart`: the files,
  messages, clipboard and SSH of one share, one each for this device's own,
  the viewed one and the workbench's; `DesktopStore` opens the host's as
  `SharingPrefs`, `sharing_prefs.dart`, say, and joins the viewed one) and
  `ViewerPrefs` (`viewer_prefs.dart`, which also keeps
  each computer's keyboard setting, `viewer_keyboard`: the input method and
  the Ctrl/Cmd swap, by remembered computer, at most 64, and the decoder
  install hints dismissed on this device). `DesktopStore`
  fetches the pointer-shape definition each time the view's number changes
  and keeps the last 16 decoded by content, since a number names another
  definition once the viewer's counter has gone round; on a Mac it shares
  from the app alone and re-reads the capabilities when the app comes back
  to the front with the page open and, while the page shows a missing
  permission or no display, every 10 s. It reads
  the host when the app's own host sends `desktopHost`, and on a clock only
  while a viewer is connected or the Windows service hosts (a 30 s backstop
  otherwise)

- **`lib/src/galaxy/`**: The galaxy view — scene model, camera, frame buffer
  over `pb_mapper_galaxy_frame_v1` with its Dart mirror, painter, details panel

- **`lib/src/theme/`**: POCOX's design system — colours, type, glass layers,
  motion, Lucide icons (`app_icons.dart`: weight 400, four sizes; no
  Material `Icons.*`, which CI greps for), and the viewer's dark palette
  (`viewer_palette.dart`)

- **`lib/src/updates/`**: The self-update, after proxy-everything's — find the
  newest `vX.Y.Z-ui` release, check its Ed25519-signed manifest, download and
  hash the one package, apply it per platform. See "Updates" in
  `docs/ui-design.md`; `ui/pubspec.yaml`'s version must be bumped with the
  workspace's at every release. On macOS the app mounts the verified DMG
  quietly, checks the staged `.app` against the Developer ID team and
  Gatekeeper, swaps the running `.app` after quitting and reopens it; portable
  Windows and Linux builds unpack and verify their `.zip` and replace their
  folder on exit; on installed Windows builds the app starts the installer
  itself with `/UPDATEPID` and quits once its log exists; the installer is
  `ui/windows/packaging/exe/inno_setup.iss`, checked in so that it names
  `pb_mapper_ui.exe` (fastforge would take the first `.exe` of the bundle,
  the desktop helper), waits for the app and opens it again
  (`docs/ui-updates.md`)

- **`lib/src/common/`**: Shared utilities
  - `polling.dart`: `waitUntilSettled` and `firstWhereOrNull`
  - `state_change.dart`: The change stream's events, and `ChangeSubscription`
  - `log_manager.dart`: Log collection
  - `app_toast.dart`: Toasts, as glass, raisable without a live context

- **`lib/src/ffi/`**: The Dart side of the boundary
  - `pb_mapper_ffi.dart`: Raw `dart:ffi` symbol lookups and library loading
  - `pb_mapper_service.dart`: FFI dispatch on a background isolate
  - `pb_mapper_api.dart`: `PbMapperApiClient`, the interface the views take,
    and `PbMapperApi`, the real implementation over the FFI
  - `relay_models.dart`: What the relay calls return, and `RelayCallException`
  - `computer_use_api.dart`: `ComputerUseApi` and its wire types, the
    `computer_use_*` ops through the desktop export, which
    `DesktopApiClient` implements
  - `desktop_api.dart`: `DesktopApiClient`, the remote desktop's interface,
    and `DesktopApi` over the FFI: lifecycle calls on a background isolate,
    the hot ops and the per-frame view on the UI isolate. Its failures carry
    the FFI `ErrorCode`; never match their text
  - `desktop_video.dart`: The native decoder's Flutter texture, over the
    `pb_mapper/desktop_video` channel, on every platform the app runs on
    (`nativeDesktopVideo`); in a macOS app built with
    `--dart-define=presenter=layer`, its own Core Animation layer instead,
    which the viewer shows through the platform view its `platformViewType`
    names; in a Linux app built with `--dart-define=presenter=plane`, the
    runner's video plane under the Flutter view when the runner gives it
    (`plane`), which the viewer places with `place` from the transparent
    hole it leaves (`pages/remote/viewer/native_video_hole.dart`). Dart
    binds it to a video source; the decoder
    pulls the video from Rust itself. The channel's `decoders` method says,
    without creating a decoder, how large H.264 and H.265 this device
    decodes and its fastest refresh, and on Windows what an install would
    add (`installable`); the store offers H.265 and the frame-rate choices
    from it. A probe that fails or does not answer is no decoder (JPEG)
    except on Android (`unprobedDesktopDecoders`); a Linux answer without a
    codec, from an app bundling its decoder module, is that codec's decoder
    missing (`DesktopDecoders.missing`)
  - `display_refresh.dart`: `DisplayRefresh`, the refresh rate of the
    display the window is on, which a viewer on macOS, Windows and Linux
    sends as `display_refresh` once connected and whenever it changes:
    Flutter's view display on macOS, and on Windows and Linux the runner's
    `refresh_hz` on the `pb_mapper/desktop_video` channel, where its
    `decoders` answer says `window_refresh`, read again when the runner
    calls `display_changed`
  - `remote_computer_vault.dart`: `RemoteComputerVault`, the `computers_*`
    ops below, and on Android the `pb_mapper/keystore` channel that unlocks
    them; records cross without their invitations

- **`native/pb_mapper_ffi/`**: The Rust C ABI crate (a workspace member)
  - Every call returns a JSON envelope: `{"success": bool, "message": …, "data": …}`
    — except the calls that return a plain integer:
    - `pb_mapper_galaxy_frame_v1`, made once per frame, and
      `pb_mapper_ed25519_verify_v1`, the update manifest's signature check,
      both leaf calls over caller-owned buffers (the Windows update's
      `pb_mapper_spawn_hidden_powershell_v1` is gone: the app now starts the
      installer itself, see `docs/ui-updates.md`);
    - The per-frame desktop view has two ABI versions. Existing callers use the
      56-byte `pb_mapper_desktop_view_v1`. The current app prefers
      `pb_mapper_desktop_view_v2` and reads the common prefix from older libraries.
      The v2 function fills a caller-owned 96-byte `PbDesktopViewV2` (mirrored in
      `pb_mapper_ffi.dart`; `size_of` and `offset_of` asserts guard it, as
      they guard `PbDesktopVideoMetaV1` on both sides; `cursor_shape`, a
      `u16` at offset 54, is the number of the pointer's shape, and offsets
      56..96 carry `peer_cursor_seq` plus up to three other controlling
      viewers' coloured pointer positions) and returns
      1, 0 without a viewer, or -1;
    - the desktop video exports and their JNI twins, below
  - `desktop.rs`: The remote desktop. `pb_mapper_desktop_call_json` takes
    the lifecycle ops (sharing, the helper and background host, trust,
    `inspect_invitation`, `connect`, `disconnect`) under `block_on`, so only
    a background isolate calls it. `pb_mapper_desktop_viewer_call_json`
    takes the viewer's closed set of hot ops (`viewer_status`, `control`,
    `release`, `input`, `keyframe`, `quality`, `display_refresh`, which
    takes the hertz of the display the viewer window is on, `pause`,
    `resume`, `display_mode`, `select_display`, `cursor_shape`, which returns
    a shape's kind, hotspot, size and base64 RGBA when the number changes): it
    never enters the
    runtime, awaits or takes a tokio lock, so the UI isolate calls it, as it calls
    the view leaf. Errors are typed `ErrorCode`s (`error.rs`), never text to
    match; a physical key toward a host that does not take them is
    `INVALID_ARGUMENT`, and a host start without a macOS permission, or on
    a phone whose screen share has not started, `PERMISSION_MISSING`.
    `capabilities` answers `background_service` (the Windows service
    exists), `permissions` (macOS and Android) and, on Android,
    `default_service`, the name the phone is shared under unless renamed
    (`desktop:android-` and eight hex digits of its fingerprint; a host
    started under no name takes it from the identity it starts with);
    `host_request_permission` asks macOS for one. `connect` takes
    `decoders` (`{h264, h265}`, each `[w, h]` or null) and an optional
    `resolution` (absent: the display's own size), and dials with the app
    config's `lan_first` and `lan_transport`; `viewer_status{local}`
    answers `modes.fit_local`, the size Fit local would pick;
    `display_mode` takes `{target}`; `select_display` takes `{id}`, one of
    the status's `displays`; `host_restore_display_mode` is the
    host card's Restore. `desktop.rs` dispatches; `desktop/viewer.rs` holds
    `connect`, the viewer's state and the two hot exports, `desktop/host.rs`
    this app's own host, whose `Host::changes` it forwards as `desktopHost`
    change events (`events.rs`, at most one per 100 ms),
    `desktop/background.rs` the Windows service's host
    as the app sees it, and `desktop/trust.rs` the remembered host grant.
    `desktop/phone.rs` (built and tested everywhere) holds what only a
    phone's hosts need: its two identities, one for the shared screen and
    one for the agents (an invitation to watch must not open what agents
    may do), kept in `phone-identity.bin` beside the remembered computers'
    vault and sealed under its Keystore-wrapped data key (the process's own
    while that vault is locked), the default name `android-<8 hex of the
    screen's fingerprint>`, the screen share released when the host goes,
    and the host stopped, and the window told, when Android ends the share;
    on Android `desktop/host.rs` starts every host under the screen's
    identity and remembers no grant
  - `pb-mapper-desktop-video-ffi` (a crate of its own, whose C exports and,
    on Android, JNI natives the FFI re-exports as its own; `lib.rs`): Video
    goes from the viewer's `VideoSink` straight to its consumer. That is
    the native decoder: the runner's decoder thread
    (`windows/runner/desktop_video.cpp` with Media Foundation;
    `darwin/DesktopVideo.swift`, which the macOS and iOS runners both
    compile, with VideoToolbox; `linux/runner/desktop_video.cc` with the
    GStreamer module `linux/runner/desktop_video_gst.cc`, behind the C
    interface `desktop_video_module.h` and loaded with `dlopen`, which
    places its decoders on GPUs with `linux/runner/desktop_video_device.cc`,
    the GPU conversion and the plane's drawing and scaling
    `linux/runner/desktop_video_gl.cc`, and the opt-in video plane under
    the Flutter view `linux/runner/desktop_video_plane.cc`), or the
    Android feeder; so H.264 and H.265 never pass through Dart. Where there
    is no decoder (Windows without Media Foundation, Linux without
    GStreamer's decoders) it is Dart's JPEG isolate. A unit's
    `PbDesktopVideoMetaV1.flags` say its codec (`FLAG_H265`, bit 4). The runner and this DLL delay-load
    `mfplat.dll`, so the app starts without it. `connect` returns a
    `video_source`; a consumer attaches to it and pulls with
    `pb_mapper_desktop_video_{attach,next,presented,keyframe,failed,report,detach}_v1`;
    `failed` reports a decoder failure with its text.
    Ids, never pointers, cross; no id is reused, so a stale one reads as
    closed. The return codes are one space (`PbVideo` in Dart). Only `next`
    blocks, never on a UI thread. `pb_mapper_desktop_instance_token_v1`
    proves a native consumer loaded the library Dart loaded. The
    `desktop-test-source` feature adds a clip player (`test_source.rs`)
    for device runs; no release enables it. `android.rs` has the same
    exports as the static natives of `DesktopVideoNative.kt`, through
    which `VideoFeeder.kt` feeds `MediaCodec`. A JNI failure returns a
    code, never a throw
  - `pb-mapper-android-jni` (a crate of its own, built and linted
    everywhere, whose natives the FFI re-exports on Android):
    `pb-mapper-android-bridge` as the static natives of `PhoneNative.kt`,
    which the app's two services pull through: the accessibility service's
    two workers (`CallsWorker.kt`, computer use's calls, done by
    `PhoneCalls.kt` and `PhoneTree.kt`; `InputWorker.kt`, a controller's
    input, played by `PhoneInput.kt`, with `PhoneTyping.kt` for text and
    keys) and the screen-share service's capture and encoder
    (`ScreenCapture.kt` and its `CaptureLoop.kt`, `ScreenGl.kt`,
    `ScreenEncoder.kt`). Pull-only, as the video natives are: no `JNI_OnLoad`,
    no cached `JavaVM`, and Rust never calls into Java. What is hot crosses
    as primitives (a command or an input op as a code with its numbers in a
    caller-owned array, an encoded unit copied once out of the codec's
    buffer), what is rare as JSON or a string. An input op comes with the
    count of cuts it was taken under, and `inputWanted` says, right before
    it is played, whether the controller still has the phone. A JNI failure or a panic
    clears its exception and answers as if nothing happened. The services
    are `ScreenShareService.kt`, a foreground service of type
    `mediaProjection` holding the owner's consent, whose notification
    carries Stop, and `PhoneAccessibilityService.kt`, both enabled from
    Android 11 by the manifest's `@bool/phone_services`. `PhoneScreen.kt`
    lights a dark screen (a wake lock, and `WakeActivity.kt`, an activity
    that turns the screen on and finishes, which Android 15 and later still
    honour while the accessibility service is bound), `ScreenAwake.kt`
    keeps a shared screen on (a wake lock, the app's own window, and a
    one-pixel window of the accessibility service's), `EncoderPlan.kt`
    orders the encoders tried (hardware first,
    each with its hints and then plain, H.265 on hardware only, the
    software encoder only up to 1280 on the longer side), `PhoneText.kt`
    edits a field's text
    where there is no keyboard connection, and `PhoneChannel.kt` is the
    `pb_mapper/phone` method channel: the services' state, Accessibility
    settings and App info, Android's consent to share, the notification
    permission and the battery exemption
  - `pb-mapper-phone-probe` (a crate of its own, linked through the FFI's
    `phone-probe` feature, which only CI's `android-emulator` job builds
    with): `PhoneProbe`'s natives, a viewer
    and an agent against this phone played inside the app. `session` runs a
    relay on loopback, the phone's own desktop host on the screen share
    already started, a viewer that watches as H.264, takes control, taps
    and may type (it stays until `leave`, which the test calls once the
    phone played that: nothing a controller asked for plays after it left),
    and one sent JPEG stills; `computer` makes one call on the
    computer-use backend with the wire's JSON. `PhoneProbe.kt` and
    `ProbeActivity.kt` (the screen that test shares and works) are in the
    app's debug source set alone (`ui/android/app/src/debug/`)
  - `pb-mapper-disk-log` (a crate of its own): the runtime log on disk,
    which `logging.rs` writes every `tracing` record to once
    `pb_mapper_set_app_dir` names the config directory: rolling per-minute
    files under its `logs`, in one of four writer slots so that several
    app processes can log at once, kept for an hour and bounded in size.
    Producers never wait for the disk; a failure to persist goes to
    standard error and to Dart's live log, never back into the file
  - `desktop_computers.rs`: Remembered computers, the `computers_*` ops of
    `pb_mapper_desktop_call_json`. One vault per profile, resting on the
    system's own sealer where a computer has one: current-user DPAPI on
    Windows (`desktop-computers.dpapi`), a key in the login Keychain on
    macOS and a `trust::KeyFile` beside the vault on Linux
    (`desktop-computers.sealed`, the key in `desktop-computers.secret`); a
    sealer that refuses for now leaves the vault `VAULT_UNAVAILABLE` and is
    not asked again for 30 s, and a file it will never open is `PROTOCOL`;
    on Android AES-256-GCM under a data key that an Android Keystore key
    wraps, which Dart unwraps through the `pb_mapper/keystore` channel
    (`ComputerKeystore.kt`) to unlock the vault once per process;
    `BesideVault` lends that data key to what is kept beside the vault
    under a purpose of its own (the phone's identities).
    Invitations never return to Dart: a computer is remembered from the
    live, pinned session, and `connect` takes its `computer_id`. The vault
    is version 2: a resolution only when chosen (a version-1 `1080p`
    follows the native default), and `display_mode: "fit_local"`.
    `desktop/trust.rs` keeps the sharing side's remembered identity
  - `computer_use.rs` and `computer_use/`: the `computer_use_*` ops of
    `pb_mapper_desktop_call_json` (macOS, Windows and Linux; `phone.rs` on
    Android, tested on macOS and Windows: the phone's host under the
    identity it shares with the phone's desktop host, following its own
    switch, alone as `computer:android-<8 hex>` through the app's relay
    while the screen is not shared and beside the desktop host, under its
    name and relay session, while it is, its invitation carrying the
    desktop's `pbd1.` while that host allows control; started again only
    when what it serves changes; STATUS saying whether the accessibility
    service is on; no gateway and no added computers; `absent.rs` answers
    `UNSUPPORTED` on iOS). `host.rs`: the
    computer-use host, `computer:<name>` under the app's desktop host's
    identity, which every op that moves that host or its control
    reconciles (`desktop::DesktopShare`), so it runs only beside it with
    control allowed, stops before an op that withdraws it, and gives up
    a start under way for one. `gateway.rs`: the gateway, saved on only
    once it listens, its token in a file only this user reads.
    `added.rs`: the computers added for agents, sealed in
    `computer-use-computers.sealed` (Keychain on macOS, DPAPI on Windows,
    a `trust::KeyFile` in `computer-use-computers.key` beside it on Linux,
    the session alone elsewhere), left as they are while what seals them
    refuses. `computers.rs`: the fleet as the app keeps it (this
    computer, the vault's remembered ones, the added ones), its relay,
    check and preview.
    Settings are `AppConfig::computer_use`; changes emit `computerUse`
  - `relay.rs`: `pb_mapper_relay_call_json`, one export for every question
    and administrator request to the relay, dispatched on the request's
    `"op"` and answered with the SDK's `Client`/`Admin`. A new relay
    operation is a new `op` here, not a new export
  - `state/`: tunnels run on the SDK's `Registration`/`Connection` handles,
    built with `p2p` — the same workers the CLI runs, direct first. A
    tunnel's status and its `path` (`PathInfo`: sessions on each path, the
    attempt in flight, how the last one ended) are read from its handle,
    not probed; `watch_tunnel` emits the change events. Dropping a handle
    stops its tunnel. `pb_mapper_register_service` and
    `pb_mapper_connect_service` take `allow_direct` and `port_mapping`
    (0 off, 1 auto: once a punch fails, the default, 2 always), saved with
    the tunnel. By concern: `stored.rs` is what is saved (`config.json`,
    `services.json`, `clients.json`, as the bytes on disk, keeping at each
    level the keys a later build wrote), `configuration.rs` loads and saves
    it (atomically through core's `durable_file` where the file can be
    replaced; in place, as 0.11.0 did, for a file with other names, and on
    unix another user's or one in a group a replacement would not be in, a
    directory that takes no new file and a file the rename may not replace;
    a tunnel's entry is written only when it changed; refusing a
    file this user may not write; a store that cannot be read or parsed is
    an error, never an empty list, and one that holds nothing, empty or
    zero-filled, is an empty list), `tunnel.rs` is a tunnel's setup, SDK
    handle and view (a share or connection whose list cannot be read is
    refused before it starts), `views.rs` the JSON the window reads
    (`PathInfo` among it), `runtime.rs` the embedded relay and committing
    and stopping tunnels (a connection whose changed entry cannot be saved
    is refused, as a share is; stopping the embedded relay stops only the
    tunnels dialling its port at this computer's addresses), and
    `status.rs` the window's reads and its questions to the relay
  - `tunnel_events.rs`: `pb_mapper_tunnel_events_call_json`, the window's
    readers of a running tunnel's events (`subscribe`/`next`/`close`), each
    event carrying the tunnel's diagnostics and metrics as they are by then;
    with `metrics_ms`, `next` also answers `{type:"metrics"}` samples alone
  - The relay carrier (TCP or QUIC, `relay-quic`), LAN-first and the LAN
    transport (QUIC, or TCP for what this computer dials) are app config,
    set by `pb_mapper_update_config` with the address and credential; a
    tunnel keeps what it started with and reports its carrier as
    `relayTransport`. A change of any answers with the tunnels it reaches
    (`move`, `lanFirst`, `lanTransport`), only those on the saved relay
    under the saved credential, and the window offers to restart exactly
    those; a remote-desktop connection takes the new value when it next
    connects. Only
    a change of the relay settings
    (`AppConfig::same_relay`) makes the relay client again or asks the relay
    again about QUIC; the embedded relay's own status is kept.
    `pb_mapper_start_server` takes a `quic_port` (0: none). The window's
    own relay questions, and the remote desktop's connects and host starts,
    go through `relay_client()`, cached per config,
    which shares the process's QUIC connection with the tunnels. See
    "How this computer reaches the relay" in `docs/ui-design.md`
  - On Linux the library builds mimalloc with `local_dynamic_tls` (a
    Linux-only target dependency in its `Cargo.toml`): with initial-exec TLS
    its static TLS block is larger than glibc 2.39 keeps for a late
    `dlopen`, and the app could not load it. The iOS app links the static
    library whole and keeps its symbols (`ui/ios/Flutter/PbMapperFfi.xcconfig`,
    included by both xcconfigs), since everything is looked up by name at
    run time. For iOS the library is built without netdev, which does not
    compile there: `port-mapping` comes only from a
    `cfg(not(target_os = "ios"))` table, so an iOS app maps no router port
    (`Auto` never asks, `Always` is refused). The macOS dylib links
    ScreenCaptureKit weakly (`build.rs`)
  - `unwrap_used` and `expect_used` are `deny` here — see its `Cargo.toml`

- **`native/pb_mapper_galaxy/`**: The galaxy's per-frame geometry. Its
  arithmetic is mirrored step for step by `computeFrameInDart`
  (`lib/src/galaxy/galaxy_frame.dart`); change both together

### Key Components

1. **Message Protocol** (`crates/pb-mapper-protocol/`):
   - **Command Protocol** (`command.rs`): Defines request/response types:
     - `PbConnStatusReq`/`PbConnStatusResp`: Status checking
     - `PbConnRequest`/`PbConnResponse`: Connection management
     - `PbServerRequest`: Server operation requests
     - `LocalServer`: Service type definitions (TCP/UDP)
     - `AdminRequest`/`AdminResponse`: Administrator operations
   - **Secure sessions** (`secure.rs`): Protocol-v2 first flight — the initial
     frame carries a clear-text routing prefix plus an authenticated encrypted
     request, adding no extra round trip, and later frames on the connection use
     directional keys with monotonic counters
   - **Forward Protocol** (`forward.rs`): Data forwarding mechanisms
   - Uses JSON serialization with custom framing (checksum + length header)
   - Supports encryption/decryption for secure communication via ring crate

2. **Connection Management**:
   - Central server maintains mappings between service keys and connection IDs
   - Handles registration, subscription, and stream forwarding
   - Implements keep-alive and timeout mechanisms
   - Uses actor model for concurrent connection handling

3. **Stream Abstractions**: `StreamProvider` and `ListenerProvider` give TCP and
   UDP one interface. These live in the external `uni-stream` crate, not in this
   repository.

4. **Authentication** (`crates/pb-mapper-auth/`): An administrator key plus
   derived temporary credentials, persisted through a write-ahead log and
   snapshots, with expiry driven by a hierarchical timing wheel. See
   `docs/authentication-v2.md`.

5. **Configuration System**:
   - Environment variables (see Environment Variables below)
   - Command-line argument parsing with clap
   - Workspace-based dependency management

## UI Module Implementation

The UI module provides a complete graphical interface that replaces all CLI
functionality. It is Flutter calling into Rust over raw `dart:ffi`.

> The project used the Rinf framework — signals, actors, generated bindings —
> and no longer does. If you find a document, comment or memory describing
> `DartSignal`, `RustSignal`, `Notifiable` or `PbMapperActor` in this repo,
> it is describing an architecture that was removed. See `ui/README.md` for
> why the FFI layer returns a JSON envelope instead.

### How the UI talks to Rust

1. A view holds a `PbMapperApiClient` — an interface, taken as a constructor
   parameter and defaulting to the real `PbMapperApi()`.
2. `PbMapperApi` calls `PbMapperService`, which dispatches the FFI call on a
   background isolate so the UI thread stays responsive.
3. `pb_mapper_ffi.dart` looks the symbol up in the loaded library and passes
   JSON across the boundary.
4. Rust logs are pushed back through a `NativeCallable` and surface as
   `PbMapperService.logStream`.

**When adding a call**, change all four in step: the Rust export, the Dart
symbol lookup, `PbMapperApiClient`, and `PbMapperApi`. The interface is what
makes a missing implementation a compile error rather than a runtime crash,
and it is what lets a widget test substitute `FakePbMapperApi`
(`ui/test/fake_pb_mapper_api.dart`) instead of loading the native library.

### What the UI does

Six pages, a first-run flow and the remote viewer (`docs/ui-design.md` has
the reasoning):

- **Overview**: the galaxy — this computer and the relay as two stars, each
  tunnel and each service on the relay as a planet, live tunnels as arcs:
  into the relay's star, or for a direct path past it to the service's
  planet; click a body to start, stop, edit or connect, and its panel draws
  the route and says why when it is the relay
- **Tunnels**: what this computer shares and what it connects to, each
  running one with a chip for its path (`widgets/path.dart`), and a count of
  the relay's other services that leads to Relay. `desktop:` services are
  not tunnels: Tunnels and the galaxy leave them out
- **Remote desktop** (the **Remote** tab on a phone): this computer as a
  host — turn remote control on, the masked invitation with Copy and a QR
  code on request, who is connected, view-only or control, Stop sharing,
  the helper; on an Android phone the phone itself, shared with Android's
  consent each time, control needing the accessibility service — and the
  computers it views, remembered in Rust's encrypted
  vault and opened by id, added by pasting or scanning an invitation. The
  viewer replaces the whole window: on a desktop a dark title bar and a
  floating toolbar; on a phone landscape gutters, a modifier bar and a
  minimap. Its Display menu chooses each computer's resolution (by default
  the remote display's own size, up to 4K and up to this device's
  decoder) and maximum frame rate and the device's codec, and turns on the
  quality monitor (speed, frame rate, delay, bitrate, codec, resolution).
  On a desktop, while controlling a host that offers it, **Remote
  resolution** (远程分辨率) changes the remote display's mode: Fit local,
  Original, or one of its modes; the host puts it back at the session's
  end, on revoke, or from Restore on its card. The remote cursor
  is the viewer's own (`DesktopCursor`, kept by the store for the session).
  On any runner, while controlling a host that lists a display besides the
  one it shares, **Remote display** (远程显示器) shares another of them
  live, for every viewer of that host. Toward an Android phone the
  Shortcuts menu holds Back, Home, Recent apps and Notifications.
  Back keeps the session paused for up to ten minutes
- **Relay**: whether the relay answers and how fast, and who this computer is
  to it (administrator, temporary credential #n, or neither). Services, with
  Connect and the connections the relay holds; connections and direct
  sessions. With the administrator key, everything the `admin` command can
  do: issue, reveal, renew, revoke and clean up credentials, retire
  connections, allow older clients, rotate the key, reset all credentials.
  The administrator also sees and connects to every credential's services:
  a connection can carry a `namespace` (FFI `pb_mapper_connect_service`,
  `ClientConfigData.namespace`), and services are told apart by namespace and
  name (`RemoteService` in `lib/src/state/remote_service.dart`)
  Over QUIC, the link's round trip, loss and streams, measured locally.
  Also the relay this computer can run itself, with an optional QUIC port,
  and its key
- **Logs**: the Rust log, by minimum level and word, following new lines;
  on a phone it opens from Settings
- **Settings**: relay address, credential, the carrier (TCP or QUIC) with
  what the relay offers, default keep-alive, a copyable setup string for
  another computer; under Direct connections, LAN first and the LAN
  transport (QUIC by default, or TCP); theme and language
- **First run**: relay, then share-or-connect, then that one form

Sharing and connecting are one editor with a Share/Connect switch; its More
options hold the direct switch, off being `--relay-only`. The rail's
relay status and the galaxy's relay star both open Relay. An administrator
section is shown only when the relay confirms the administrator key — the
credential's own shape decides nothing. While someone views this computer,
Disconnect viewer and Stop sharing are in the title bar, above any dialog,
and in the tray.
## Key Features

### Core Networking
- **Protocol Support**: Full TCP and UDP support for local services
- **Security**: Optional encryption using ring crate for secure communication
- **Connection Stability**: Keep-alive and timeout handling for reliable connections
- **NAT Traversal**: Expose services behind firewalls and NAT devices

### Service Management
- **Service Registration**: Unique key-based service identification system
- **Dynamic Discovery**: Real-time service registration and discovery
- **Status Monitoring**: Comprehensive status checking and health monitoring
- **Multi-Protocol**: Unified interface for both TCP and UDP services

### Deployment & Operations
- **Docker Support**: Complete containerization with docker-compose setup
- **Systemd Integration**: Service files for Linux daemon deployment
- **Build System**: Makefile with multi-target builds (x86_64, musl)
- **Cross-Platform**: Support for Linux, macOS, Windows, Android, iOS

### User Interface
- **Flutter GUI**: Modern, responsive cross-platform interface
- **FFI Integration**: Direct `dart:ffi` calls into the `pb-mapper-ffi` crate
- **Real-time Updates**: Live status monitoring and log streaming
- **Configuration Management**: Persistent settings and environment variable management
- **Multi-platform**: Desktop and mobile. There is no web/wasm target — the UI
  loads a native library over `dart:ffi`, which the web cannot do.

## Development Notes

### Project Structure & Dependencies
- **Workspace Configuration**: Virtual manifest at the root; shared versions live
  in `[workspace.dependencies]`
- **Memory Optimization**: Uses mimalloc-rust for improved memory allocation performance
- **Error Handling**: snafu in core, protocol, server and client, each owning its
  error types and wrapping the layer below as a `source`; auth, the desktop and
  the FFI keep hand-written types
- **Async Runtime**: Built on Tokio with full async/await support
- **Serialization**: serde and serde_json for message serialization
- **Networking**: uni-stream for the stream/listener abstractions, hickory-resolver
  for DNS (custom resolvers on the async path only — the sync path uses `std`,
  since hickory has no blocking resolver)
- **Cryptography**: ring crate for encryption/decryption functionality

### Code Quality & Standards
- **Linting**: `unwrap_used` and `expect_used` are denied for the whole workspace
  via `[workspace.lints]`; `clippy.toml` exempts test code, and each `tests/` or
  `examples/` target that unwraps carries a file-level allow. A production
  `unwrap` needs a reason recorded at the site.
- **Formatting**: rustfmt.toml configuration for consistent code style
- **Toolchain**: rust-toolchain.toml for reproducible builds
- **Testing**: Unit tests live beside the code; integration tests are in
  `crates/pb-mapper-cli/tests/`, which is the crate that depends on every layer
  they exercise. A few crates keep their own: the CLI does not depend on
  `pb-mapper-desktop`, so the remote desktop's end to end test is that crate's
  `tests/session.rs`; and `pb-mapper-core`'s and `pb-mapper-auth`'s
  `tests/process_environment.rs` are single-threaded, harness-free binaries,
  because environment writes must not share a process with reader threads.
  The e2e scaffolding is `pb-mapper-testkit`, so each case stands up its own
  full `server` + `register` + `connect` flow; a new case is a module of
  `tests/e2e/` unless it changes state the whole process shares, which takes a
  binary of its own.

### UI Development Guidelines
- **Framework**: Flutter 3.44.9, Material 3. CI pins the same version.
- **CI gates**: From `ui/`, CI runs `flutter gen-l10n` and fails unless
  `l10n_untranslated.json` is `{}` (it lists each key `app_zh.arb` lacks), then
  `dart format --output=none --set-exit-if-changed lib test tool`, `flutter
  analyze --no-fatal-infos`, the `Icons.*` grep and `flutter test`. Run `dart
  format lib test tool` before committing Dart.
- **State Management**: Plain `StatefulWidget` state; no state-management package
- **Architecture**: `AppShell` owns navigation; every page reads one `AppStore`,
  which takes its `PbMapperApiClient` as a parameter so tests can pass a fake.
- **Real-time Updates**: The Rust change stream plus a slow relay check, both in
  `AppStore`; `waitUntilSettled` waits out a tunnel's retry loop.
- **Design**: POCOX's language (`lib/src/theme/`); see `docs/ui-design.md`.
  Render the pages headlessly with `test/preview_test.dart` to look at a change;
  the README posters are derived from the pages by `test/gen_poster_test.dart`.
- **Error Handling**: Graceful error handling with user-friendly feedback
- **Responsive Design**: Adaptive layouts for different screen sizes

### Environment Variables

The commonly used ones:

- **`PB_MAPPER_SERVER`**: Default remote server address for CLI tools
- **`PB_MAPPER_KEEP_ALIVE`**: TCP keep-alive ("ON", "1", "true", "yes" to enable).
  Read on every call, not cached — the UI's per-service toggle depends on that.
- **`MSG_HEADER_KEY`**: The process credential, administrator or temporary.
  Required; there is no insecure default.
- **`RUST_LOG`**: Tracing level configuration (supports env-filter)
- **`PB_MAPPER_LOG_FORMAT`**: Log output format

Timeouts, intervals, and pool sizes are also configurable, and there are more
than a dozen: the authoritative list is the `pub const PB_MAPPER_*` declarations
at the top of `crates/pb-mapper-core/src/config.rs`, each read by the accessor
named after it. Beyond those, the relay's routing limits
(`PB_MAPPER_MAX_*`, `PB_MAPPER_NEW_STREAMS_BURST`) are read by name in
`crates/pb-mapper-server/src/routing.rs`, and the authentication settings
(`PB_MAPPER_AUTH_STATE_DIR`, `PB_MAPPER_AUTH_MAX_TEMP_KEYS`,
`PB_MAPPER_AUTH_MAX_TEMP_TTL_SECS`, `PB_MAPPER_LEGACY_PROTOCOL`) in
`crates/pb-mapper-auth/src/config.rs`; each of those four is also a `server`
flag, which overrides it without writing the environment.

## Development Workflow

### Building the Project

```bash
# Build the unified CLI
make build-pb-mapper

# Build with musl for static linking
make build-pb-mapper-x86_64_musl

# Build and run Flutter UI
cd ui && flutter run
```

### Docker Deployment

```bash
# Build and release Docker images
make release-pb-mapper-docker-image
make release-pb-mapper-x86-64-musl-docker-image

# Run with docker-compose
docker-compose -f docker/docker-compose.yml up
```

### Testing

- **Unit Tests**: `cargo test` for Rust components
- **Widget Tests**: `flutter test` in ui/ directory
- **Integration Tests**: `crates/pb-mapper-cli/tests/` — end-to-end tests built
  on `pb-mapper-testkit`
- **Remote desktop (Rust)**: The host's
  capture, encoder and helper compile only on Windows, where CI's
  `rust-windows-desktop` job lints and tests them; the macOS host only on
  macOS, where `rust-macos-desktop` lints and tests it and checks that
  ScreenCaptureKit is linked weakly. The Android host's platform, the bridge
  and `pb-mapper-computer-android` build and test on every platform against
  services played by threads; for Android they compile only in
  `android-check`, through the FFI
- **App builds (CI)**: `linux-app` builds the Linux app with its GStreamer
  module, checks the bundle's native libraries
  (`scripts/build/check-linux-bundle.sh`) and decodes recorded clips through
  the module with software decoders (`scripts/test/linux-desktop-video.sh`,
  `ui/linux/test/`); `macos-app` and `ios-app` build the macOS app and the
  unsigned iOS app, and check that the iOS app exports the FFI
- **Android unit tests**: `./gradlew :app:testDebugUnitTest` from `ui/android`,
  the JVM test of `ComputerKeystore` (only a key that can never open the
  wrapped copy starts the vault over); nothing that calls Android runs in
  it. `gradlew` is
  git-ignored; `flutter build apk --config-only` in `ui/` writes it. CI's
  `android-check` job runs it
- **Android instrumented tests**: `./gradlew :app:connectedDebugAndroidTest`
  from `ui/android`, on a device or an emulator
  (`ui/android/app/src/androidTest/`); CI's `android-emulator` job runs them
  on an API 34 emulator. `ScreenPipelineTest` draws a picture through
  `ScreenGl` into a `ScreenEncoder` and reads a still back.
  `PhoneEndToEndTest` shares the emulator's screen, with Android's consent
  given by an app-op and the accessibility service turned on over the
  shell, and plays a viewer and an agent against it inside the app
  (`pb-mapper-phone-probe`): it needs the native library built with
  `--features phone-probe` for the emulator's ABI in `ui/native/android`,
  and skips without it. The emulator's encoder and GPU are software, so
  these say what works on Android, not how fast, and nothing of a hardware
  encoder, a vendor's Android or a real touch screen
- **Device acceptance**: `scripts/test/desktop-ui-acceptance.md` (the viewer and
  its native decoder on devices, against a test host; `desktop_ui_host` is the
  safe one for pointer shapes and keys),
  `scripts/test/windows-helper-acceptance.md` (the helper, UAC and Winlogon on an
  isolated Windows VM) and `scripts/test/android-host-acceptance.md` (a phone
  as a host and as agents' computer, on Android 11, 13, 14, 15 and 16; none
  of it has run) — manual procedures. `cargo run -p pb-mapper-desktop
  --example display_mode_probe` changes the display it runs on and puts it
  back: run it only where that is allowed
- **Examples**: the SDK's in `crates/pb-mapper/examples/`, the remote
  desktop's probes and benchmarks in `crates/pb-mapper-desktop/examples/`,
  the protocol's and the auth store's benchmarks in
  `crates/pb-mapper-protocol/examples/` and `crates/pb-mapper-auth/examples/`,
  and the compatibility relay and the relay's benchmarks in
  `crates/pb-mapper-cli/examples/`

### Service Deployment

- **Systemd Services**: `services/` contains `.service` files for daemon deployment
- **Build Scripts**: `scripts/` contains automated build and release scripts
- **Cross-platform**: Support for Linux, macOS, Windows, Android, iOS, and web
