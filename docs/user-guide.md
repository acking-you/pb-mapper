# pb-mapper User Guide

[English](user-guide.md) | [中文](user-guide.zh-CN.md)

## Overview

pb-mapper exposes local TCP/UDP services through a public relay using a service key. One `pb-mapper` binary provides the `server`, `register`, `connect`, `status`, and `admin` commands, alongside an optional Flutter GUI.

## How it works

The relay carrier defaults to TCP. To opt in to QUIC, start the server with
`--quic-listen 0.0.0.0:7667` and add `--relay-transport quic` to `register` and/or
`connect`. Keep TCP 7666 accessible for authenticated discovery and open UDP
7667. `--quic-advertise-port` overrides the public UDP port for NAT mappings.
This is independent of direct connections and the local TCP/UDP service type;
`--relay-only` disables direct coordination while allowing the explicit QUIC
listener. See [QUIC relay, SDKs and diagnostics](relay-quic.zh-CN.md) (Chinese).

```mermaid
flowchart LR
    A["Local TCP or UDP service"] --> B["pb-mapper register"]
    B --> C["V2 control connection pool"]
    C --> D["pb-mapper server"]
    E["pb-mapper connect"] --> F["Local listener"]
    G["Remote user app"] --> F
    F --> E
    E --> D
    D --> C
    C --> B
    B --> A
```

The `server` role is the public rendezvous point. A `register` process registers one service key and keeps a small pool of long-lived control connections to the relay. A `connect` process first checks that the requested service key has a healthy registered control connection, then opens a local listener for downstream users.

When a user connects to the connect-side local listener, that process subscribes to the service key. The relay selects a healthy registered control connection, asks the matching register process to open a data stream, waits for an acknowledgement, and then forwards bytes between the client stream and the local service.

```mermaid
sequenceDiagram
    participant S as pb-mapper register
    participant R as pb-mapper server
    participant C as pb-mapper connect
    participant U as user app

    S->>R: Register V2 with service key
    R-->>S: conn id and generation
    loop Control lease
        S->>R: PingV2
        R-->>S: PongV2
    end
    C->>R: Status Service key
    R-->>C: healthy control connections
    U->>C: connect local listener
    C->>R: Subscribe service key
    R->>S: Stream request
    S->>R: Stream ack
    S->>R: Data stream
    R-->>C: subscribe ready
    C-->>U: forward service bytes
```

Control connections use leases and a receive watchdog. After the tolerance window, a register worker probes the exact `conn_id` and `generation`; a missing registration triggers reconnection. No inbound control activity beyond tolerance plus grace also triggers reconnection, even if the status probe still lists the socket. A single slow stream ACK first marks a relay candidate suspect; authenticated activity during its confirmation grace preserves the registration. Connect listeners stay bound while one background probe checks reachability, and healthy data streams survive control reconnection. See [weak-network recovery](weak-network-recovery.md) for deadlines, resource bounds, and fault tests.

### Direct connections (default)

Each new connection first tries a peer-to-peer path. The consumer asks the relay
for a session grant, both ends learn their public UDP address from the relay's
STUN service, punch through their NATs, and open a mutually authenticated QUIC
connection. The publisher dials its local service only after StartDirect.
Failures before that commit point use the relay; failures after it never replay
the request or dial the backend again. After a fallback the
tunnel sends its next connections straight to the relay for a while (10 s,
doubling to 5 min, cleared by a direct success or a network change).

Direct needs nothing to be configured: the relay listens for it on its TCP port
number over UDP, and every role allows it by default. `--relay-only` on
`server`, `register` or `connect` turns it off for that side. Established direct
sessions belong to the two endpoints: a relay restart or a revoked credential
stops new setups but does not cut them, while stopping the local tunnel does.

Nested NAT can work when the mapping and filtering rules permit it. Candidate
selection preserves both IPv4 and IPv6, and authenticated probes trigger a
return-path check of their actual source address, even if STUN saw a different
mapping. Reachable global IPv6 can bypass IPv4 NAT, subject to UDP firewall
rules. If neither peer's first packet can arrive, or UDP is blocked, relay
fallback remains necessary.

When hole punching fails, a tunnel asks this network's router to map its
direct UDP port, with PCP, NAT-PMP or UPnP, and offers the mapped address
first to later sessions, so that a peer's first packet gets in where the NAT
drops what it has not seen. This is the default, `auto`: where punching
works, the router is never asked. `always` asks from the first direct session
on, and `off` never does. The library renews the lease, looks for the router
again after a network change, and releases the lease when the tunnel stops.
It never holds up a session: the connection whose punch failed uses the
relay, and later ones can use the mapping. A relay-only tunnel never asks.
Mapping the home router alone does not get through an upstream carrier NAT,
which must permit punching, map a port itself, or offer something like a PCP
proxy.

- CLI: `--port-mapping off|auto|always` on `register` or `connect`; alone,
  `always`.
- Rust SDK: `port_mapping: PortMapping::{Auto, Always, Off}` in
  `RegisterOptions` or `ConnectOptions`. The `port-mapping` Cargo feature is on
  by default; without it `Auto` never asks and `Always` is refused.
- Node: `portMapping: "auto" | "always" | "off"` in the `register` or
  `connect` request.
- App: **Port mapping** under **Allow direct connections** (or **Try direct
  first**) in a tunnel's **More options**: Off, Auto or Always. It is saved
  with the tunnel and kept while direct is off. The iOS app maps no port:
  there Auto never asks the router and Always is refused, because the library
  that finds the gateway does not build for iOS.

When both computers are on one Wi-Fi or LAN, a direct connection tries that
network first: the other end's addresses on it are probed first, and again 20
and 50 ms later, and once the LAN is known to be there (the addresses offered
show it beyond doubt, or a LAN address has answered an authenticated probe),
other paths wait up to 150 ms for it. Two homes that merely number their
networks alike never answer each other's probes, so nothing waits for them.
This is on by default, and each end decides for itself; the connecting end,
which dials, chooses the path. Turned off, every path that answers is dialed at
once, probed in the order the other end offered them. What each end offers,
and how a path is reported, do not change.

- CLI: `--no-lan-first` on `register` or `connect`.
- Rust SDK: `lan_first: false` in `RegisterOptions` or `ConnectOptions`.
- Node: `lanFirst: false` in the `register` or `connect` request.
- App: **Settings → Direct connections → Try the local network first**, for
  every tunnel and the remote desktop as they next start. Running tunnels are
  offered a restart.

A path within one LAN runs over QUIC by default, as every direct path does.
The connecting end can choose TCP for it instead: TLS 1.3 over TCP, with the
same certificates and session binding as QUIC. The order is then TCP on the
LAN, QUIC on the LAN, QUIC across the internet, and the relay. With LAN-first
on, QUIC waits 300 ms for TCP; with it off, the two race. The publisher serves
TCP by default but opens its TCP listener only when a consumer on its LAN first
asks, on the direct port's number where it is free, and offers it on its LAN
addresses only: a path across the internet, punched or not, is always QUIC.
A publisher, or a relay, from before this choice leaves the session on QUIC.

TCP needs the publisher's firewall to let TCP in. QUIC does not need that: the
publisher's own probes open its firewall for the consumer's packets. Nothing
adds a firewall rule, so on Windows the first TCP listener raises the firewall
prompt on the publisher's desktop, and a background service gets none. Until
TCP is allowed, a session that asked for it takes QUIC on the LAN within the
300 ms, and later sessions stop asking for a while (10 s, doubling to 5 min),
without the relay's pause. The listener is on every interface for a consumer
on a shared LAN, whichever relay the two use; only a consumer on the same
computer, under a relay on loopback, gets one on loopback alone, which raises
no prompt.

- CLI: `connect --lan-transport tcp` (default `quic`); `register --no-lan-tcp`
  refuses TCP.
- Rust SDK: `lan_transport: LanTransport::Tcp` in `ConnectOptions`;
  `lan_tcp: false` in `RegisterOptions`.
- Node: `lanTransport: "tcp"` in the `connect` request; `lanTcp: false` in the
  `register` request.
- App: **Settings → Direct connections → LAN transport**, QUIC or TCP, for the
  connections and remote-desktop sessions this computer makes as they next
  start; as a publisher or host it serves whichever the other end asks for. A
  path on TCP reads **LAN · TCP**.

To watch a tunnel, Rust handles have `subscribe_events()` and Node handles
`subscribeEvents()`: the outcomes a tunnel kept, then every event as it
happens, including relay phases, direct stages and each change of the port
mapping. Each reader has its own bounded queue and is told how many events it
missed if it falls behind. In the app, a running tunnel's **Diagnostics**,
from its menu or its panel in the overview, shows the same live, and copies
it as a JSON report. A PCP or NAT-PMP release is reported as **sent**, since
those routers do not acknowledge it; a UPnP one as released once the router
answers.

## Prerequisites

- Optional: Flutter SDK for the GUI (`ui/`)
- Optional: Docker/Compose for container deployment (see `DOCKER_README.md`)

## Install (recommended)

Download prebuilt binaries from GitHub Releases and extract them:

- Releases: https://github.com/acking-you/pb-mapper/releases

Each target has one archive, named `pb-mapper-<target>.tar.gz` on Unix-like systems or `pb-mapper-<target>.zip` on Windows. After extracting, add `pb-mapper` to your PATH or run it from the extracted folder.

### Install with Cargo

If a Rust toolchain is already available, install the same unified executable
directly from crates.io:

```bash
cargo install pb-mapper-cli --locked
```

The crate is named `pb-mapper-cli`, while the installed executable is named
`pb-mapper`. It includes the relay server and every client/admin role, so this
single command is sufficient for both relay and client machines.

## Build from source (optional)

### Rust binaries

Requires the Rust toolchain (see `rust-toolchain.toml` for the pinned version).

Build the Rust CLI:

```bash
cargo build --release
```

Build the CLI with Make:

```bash
make build-pb-mapper
```

Cross-build a musl CLI binary:

```bash
make build-pb-mapper-x86_64_musl
```

The binary is placed at `target/release/pb-mapper`.

### Flutter UI (optional)

```bash
cd ui
flutter run
```

## Run (CLI)

If you added the binaries to your PATH, use them directly. Otherwise, prefix with `./`.

### 1) Start the central server

```bash
pb-mapper server --port 7666
```

The relay listens on `7666/tcp` and, for direct connections, on `7666/udp`.
Open both in the firewall and the cloud security group; without the UDP port,
every connection still works through the relay.

A remote desktop viewer whose picture comes directly across the internet
keeps a paused standby session through the relay (see
[Remote desktop in the app](#remote-desktop-in-the-app)): one more relay
stream for each such viewer, counted like any other, that carries the
host's statistics once a second, timing probes and pings, 6.8 kbit/s both
ways in a loopback test where the probes run every 250 ms, and the whole
picture once the direct path fails.

Optional flags:

- `--relay-only` (alias `--disable-direct`): serve the relay alone, with no UDP port
- `--direct-listen <ADDR>`: bind direct coordination elsewhere (default: the relay address over UDP)
- `--direct-advertise <IP:PORT>`: the public address clients should use for it, when the UDP port is mapped differently from the TCP one (default: the address each client dialed)
- `--ipv6`: enable IPv6 listening
- `--keep-alive`: enable TCP keep-alive
- `--tcp-congestion <NAME>`: on Linux, the TCP congestion control the relay sends with, such as `bbr` (default: the kernel's; see [Tuning a Linux relay](#tuning-a-linux-relay))
- `--auth-state-dir`: authentication state directory (Linux services default `/var/lib/pb-mapper/auth`; unprivileged Linux, macOS, and Windows use a user-writable application directory)
- `--max-temporary-keys`: fixed temporary-key slot capacity (default `65536`)
- `--max-temporary-key-ttl`: maximum issued TTL (default `30d`)
- `--legacy-protocol allow|deny`: initial legacy-client policy
- `--use-machine-msg-header-key`: explicit legacy compatibility mode

### Tuning a Linux relay

Two kernel settings decide how quickly the relay sends after a pause and over
a lossy path. Both change only what the relay sends, such as a remote
desktop's picture on its way to the viewer; what the shared computer sends to
the relay runs on that computer's own network stack. Neither applies to
direct connections.

**Slow start after idle.** Linux restarts the congestion window of a TCP
connection that was idle (`net.ipv4.tcp_slow_start_after_idle = 1`, the
default), so the first picture after a still screen starts slowly again. While
it is on, the relay logs `relay_tcp_idle_restart` at startup. To turn it off:

```bash
echo 'net.ipv4.tcp_slow_start_after_idle = 0' | sudo tee /etc/sysctl.d/90-pb-mapper.conf
sudo sysctl -w net.ipv4.tcp_slow_start_after_idle=0
```

This applies to every TCP connection on the host. The install scripts offer to
write that file (`PB_MAPPER_TCP_TUNING=yes` or `no` answers ahead of time),
and the Docker Compose file sets it for the container alone (Linux 4.15 or
later).

**Congestion control.** `--tcp-congestion bbr`, or
`PB_MAPPER_TCP_CONGESTION=bbr`, has every TCP connection the relay accepts
send with BBR, which random loss on a long cross-border or mobile path does
not slow as it does Linux's default, Cubic. It is off by default because BBR
shares a congested link with Cubic flows less evenly.

A relay that runs as root, as the install scripts' service and
`services/pb-mapper-server.service` do, may choose any algorithm its kernel
ships, and the kernel loads the module itself. Those services read
`/etc/pb-mapper/server.env`:

```bash
sudo mkdir -p /etc/pb-mapper
echo 'PB_MAPPER_TCP_CONGESTION=bbr' | sudo tee -a /etc/pb-mapper/server.env
sudo systemctl restart pb-mapper-server
```

Any other relay needs the `tcp_bbr` module loaded (`sudo modprobe tcp_bbr`,
and `tcp_bbr` in a file under `/etc/modules-load.d/` to keep it after a
reboot), and either `bbr` in `net.ipv4.tcp_allowed_congestion_control` or
`CAP_NET_ADMIN` (`cap_add: [NET_ADMIN]` in Docker). When the kernel refuses,
the relay logs `relay_tcp_congestion_unavailable` as an error, with the fix,
and keeps the default; with `RUST_LOG=info` it logs `relay_tcp_congestion`
once the choice took effect. A `PB_MAPPER_TCP_CONGESTION` that is not an
algorithm's name is logged as `relay_tcp_congestion_invalid` and ignored. On
other systems the option only logs that it cannot apply.

### Administrator and temporary credentials

On first start, the relay creates a random administrator key in its
authentication state directory (`admin.key`). On Linux system services that
is `/var/lib/pb-mapper/auth/admin.key`. Unprivileged Linux, macOS, and
Windows builds use a user-writable application directory instead. There is
no built-in default credential.
Keep the administrator key on the relay host and use it to issue a temporary
credential for a workload:

```bash
export MSG_HEADER_KEY="$(sudo cat /var/lib/pb-mapper/auth/admin.key)"
pb-mapper admin --server "your-server:7666" \
  key issue --ttl 24h --label my-service
```

Export the printed `pbmt1_...` credential on both the register and connect
machines. The temporary key can see and use only its own namespace:

```bash
export MSG_HEADER_KEY='pbmt1_...'
pb-mapper register tcp --server "your-server:7666" --key "my-service" --addr "127.0.0.1:8080"
```

Renewing a key preserves the credential text. Revocation or expiry immediately
closes its active control and data connections. See
[`authentication-v2.md`](authentication-v2.md) for the full lifecycle,
namespace model, protocol framing, and migration procedure.

The machine-derived option remains available for an existing deployment, but
it is not recommended for new installations:

```bash
pb-mapper server --port 7666 --use-machine-msg-header-key
```

On upgrade, if no new administrator key or `MSG_HEADER_KEY` is present, the
relay automatically imports `/var/lib/pb-mapper-server/msg_header_key` so
legacy clients keep working.

### 2) Register a local service

Register a TCP service:

```bash
pb-mapper register tcp \
  --server "your-server:7666" \
  --key "my-service" \
  --addr "127.0.0.1:8080"
```

Register a UDP service:

```bash
pb-mapper register udp \
  --server "your-server:7666" \
  --key "my-udp" \
  --addr "127.0.0.1:8211"
```

To enable optional AES-256-GCM message encryption for relayed traffic, add `--codec` to the register command. Direct sessions are always encrypted by QUIC.

Add `--relay-only` to keep every session to this service on the relay.

### 3) Connect from a remote client

```bash
pb-mapper connect tcp \
  --server "your-server:7666" \
  --key "my-service" \
  --addr "127.0.0.1:9090"
```

After step 3, the remote machine can access the service at `127.0.0.1:9090`.

Connections try direct first (`--path auto`, the default). Use `--relay-only`
(or `--path relay-only`) to keep this tunnel on the relay.

### Status commands

```bash
pb-mapper status remote-id --server "your-server:7666"
pb-mapper status keys --server "your-server:7666"
pb-mapper status sessions --server "your-server:7666"
```

`status sessions` lists the sessions in your namespace with the path each one
took (`direct` or `relay`), as reported by the endpoints with an age and a
`stale` flag; reports are observations, not proof of liveness.

An administrator can explicitly inspect or connect to a temporary namespace:

```bash
pb-mapper status keys --server "your-server:7666" --namespace 4294967296
pb-mapper connect tcp --server "your-server:7666" --namespace 4294967296 \
  --key "my-service" --addr "127.0.0.1:9090"
```

Registering as administrator inside a temporary namespace additionally requires
`--force`.

### Administrator commands

```bash
pb-mapper admin --server "your-server:7666" status
pb-mapper admin --server "your-server:7666" key list
pb-mapper admin --server "your-server:7666" key reveal 4294967296
pb-mapper admin --server "your-server:7666" service list --all
pb-mapper admin --server "your-server:7666" connection list --all
pb-mapper admin --server "your-server:7666" connection retire my-service --all
```

Use `--output json` for one JSON document or `--output ndjson` for streaming
automation. Page size defaults to 100 and is capped at 1000.

`connection retire` drops the control connections the relay is still holding for
a service. Reach for it when a service refuses to register with
`service_connection_limit_exceeded` even though nothing is serving it: the quota
is full of connections that should have gone away. `--all` retires every
connection, which also interrupts the healthy ones; `--conn-id` retires exactly
one, as reported by `connection list`. The relay sweeps expired leases on its
own, so this is the manual override, not the routine path.

The relay holds an ended registration's ID back for 10 seconds before another
connection may take it, so a publisher's replacement does not take the ID of
the connection it replaces, and `--conn-id` aimed at a connection that has gone
retires nothing. Past those 10 seconds the ID can name a newer connection:
before retiring by ID, check that it still has the `generation` you saw
(`connection list --output json`).

## Run (GUI)

The Flutter UI shares and connects services without the command line. Start it from `ui/`:

```bash
cd ui
flutter run
```

On first launch it asks where your relay is and for this computer's credential. You can also copy a setup string from another computer and choose **Import setup from clipboard** to fill both fields and carry over its relay transport and keep-alive preference. Nothing is saved until you continue. It then offers to share a service or connect to one. After that it has six pages:

- **Overview**: a galaxy of your tunnels. This computer and the relay are two stars; each tunnel and each service on the relay is a planet, green when running. A running tunnel is an arc of light: into the relay's star when its traffic goes through the relay, or, lit end to end, past the relay to the service's own planet when it goes direct. Click a planet to start, stop, edit or connect it; its panel draws the route and says why it is the relay when direct did not work.
- **Tunnels**: what this computer shares and what it connects to. Each running tunnel says which way its traffic goes: **Direct**, **Relay**, both with their counts, **Going direct…** while a path is being set up, or **Relay only**. **New tunnel** opens one form with a Share/Connect switch: a service key, a local address, and TCP or UDP.
- **Remote desktop**: the computers you remember, to view or control, each added by pasting or scanning its invitation. The round button at the end of its title bar stands for this device: tap it to share this computer (a Windows PC, or a Mac on macOS 12.3 or later) or this phone (Android 11 or later), to let agents such as Claude Code or Cursor use this computer and others under **AI agents**, or to add a computer; see [Remote desktop in the app](#remote-desktop-in-the-app) and [remote desktop](remote-desktop.md).
- **Relay**: whether the relay answers, its services and connections, and with the administrator key its credentials and security.
- **Logs**: the Rust log, filtered by level and keyword.
- **Settings**: the relay address and credential, a setup string to paste on another computer, theme and language.

The app goes direct the way the CLI does: each connection tries a direct path first and uses the relay when that fails, and each share lets connections reach it directly. **More options** in the tunnel form turns that off for one tunnel, as `--relay-only` does.

Closing the window keeps the app in the tray. Quit from the tray menu, or on macOS use **Quit** in the Dock or application menu, or press **⌘Q**.

### Keep services reachable with the screen off

On the computer running pb-mapper, turn on **Settings → Power → Keep this computer awake**. The app applies and remembers the setting immediately. It keeps the computer available to tunnels, the relay and incoming desktop connections, even when the window is in the tray and nobody is connected. The display can still turn off. The switch defaults to off because keeping the computer awake increases battery use.

For a standalone process, pass `--keep-awake`, for example `pb-mapper server --keep-awake`. Each process releases its request on exit. On Windows, update the installed desktop service from **This computer** on the Remote desktop page. The service then holds its own request while background sharing is enabled, including after the app exits.

The Mac still follows lid-close and explicit sleep actions. A locked Mac can be woken and unlocked remotely with its login password by an authorized viewer when Accessibility is granted (while the owner's account still holds the console session); otherwise the owner unlocks it locally before desktop capture resumes. Windows Modern Standby can limit keep-awake requests on battery. Linux requires `systemd-inhibit` on the command path, a system bus with logind and permission to inhibit sleep. Its inhibitor can also affect manual suspend until pb-mapper releases it.

### Remote desktop in the app

**The page and this device.** The Remote desktop page lists the computers you remember. What this device offers opens from the round button at the end of the page's title bar, which shows a computer or a phone: it wears a green ring while the device is shared, and a small dot while this computer's agents may connect. Tap it, and up to three choices circle it, each saying what it is doing now: **This computer** (**This phone** on a phone), **AI agents** and **Add computer**. Tap one to open its card; tap outside it, or press Esc or Back, to close.

**Sharing.** Open **This computer** from that button and choose **Turn on remote control**. That opens everything an invitation can: **Control**, **Agents** (their own tools, with commands and files), **Files** (and messages), **Clipboard** and **SSH**. Each is a tile: lit works, a dot needs one more step, and a line under the tiles opens it. Tap a tile to turn it off; Files and SSH open instead and are turned off inside. A share you set up in an earlier version keeps the new tiles off until you choose **Turn everything on**. **Copy invitation** or show the **QR code**: whoever holds it can use everything that is on, so send it privately. The display, agents' commands and files, the name and revoking are under **More settings**. On Windows, **Use the background service** is the second choice: it installs the desktop service once, with Windows' consent, and reaches UAC prompts and your lock screen, but carries only the screen and control. Either way, the display and the computer stay awake while someone watches, and a display that has turned off comes back on when a viewer connects or resumes; choosing **Sleep**, or closing a lid that is set to sleep, still puts the computer to sleep. When the card offers **Update** for the desktop service, take it: this version needs helper protocol 17. On a Mac (macOS 12.3 or later), the card lists the permissions macOS still lacks: **Allow** opens the Screen Recording or Accessibility pane with a floating card holding pb-mapper's icon — drag that icon into the list and turn on its switch (if macOS offers Quit & Reopen, click **Later**; pb-mapper picks up both grants immediately without restarting). Accessibility enables both remote mouse/keyboard control and remote wake + password unlock when the Mac is locked. A Mac shares while the app runs, and its display stays awake while someone watches. A Mac display that has gone to sleep comes back on when a viewer connects or resumes, and one turned off while someone watches comes back on once it has stayed off for a second, unless the Mac locked meanwhile; when locked, an authorized viewer sees a password prompt to wake the display and unlock `loginwindow` remotely. With a MacBook's lid closed, only an external display comes back on. Stopping capture from the macOS screen sharing indicator ends the current viewer session. The viewer must reconnect manually.

**Sharing a phone** (run on an Android 14 emulator in CI; not yet tried on a phone). On an Android phone (Android 11 or later), tap the round button on the Remote page and then **This phone**, choose **Share this phone** and agree when Android asks. Control, files and the clipboard come with it, each a tile you can turn off. Android asks every time sharing starts, shows that the screen is shared, and its notification's **Stop sharing** stops it; nothing shares by itself after a restart, but the invitation stays the same. Control needs pb-mapper's accessibility service, **Settings → Accessibility → pb-mapper remote control**, which the card opens; on Android 13 and later an app installed outside a store first needs **Allow restricted settings** in its App info, which the card opens too. Until it is on, viewers can only watch. The screen stays on for as long as the phone is shared, so keep it on a charger for a long share: a phone that locks ends its share on newer Android (15 QPR1 on a Pixel, 16 on most phones), which then leaves a notification, **Screen sharing ended**, and you share again from the app. A window an app marks secure shows black. When the card suggests it, let pb-mapper run in the background without restrictions, or Android may cut the connection while the phone sleeps. A viewer's left button is your finger (a click taps, holding it long-presses, dragging drags), the right button is Back, the middle button Home, the wheel scrolls, and **Shortcuts** offers **Back**, **Home**, **Recent apps** and **Notifications**.

**Adding and remembering a computer.** **Add computer**, in the list or from the round button, takes an invitation you paste or, on a phone, scan. **Remember this computer**, on by default on Windows, macOS, Linux and Android, keeps the computer in the list once its first picture arrives, with its invitation encrypted on this device: under Windows' DPAPI, with a key in the macOS login Keychain, with a key the Android Keystore wraps, or on Linux with a key in a file only your user can read, which keeps it from the computer's other users but not from programs that run as you. An iPhone or iPad does not remember computers yet.

**Viewing.** The app shows the picture as hardware-decoded H.265 or H.264 on Windows, macOS, Linux, Android and iOS, and falls back to JPEG at up to 8 FPS where the device has no decoder. Linux decodes with GStreamer, which the app does not bundle, and converts each decoded picture's colours on the GPU; with GStreamer 1.24 or later, a VA-API decoder's pictures are meant to stay in GPU memory where the driver allows it (not yet tried on a device; `PB_MAPPER_VIDEO_DMABUF=0` turns it off). On a computer with two GPUs, such as a laptop with Intel or AMD graphics and an NVIDIA card, it tries a hardware decoder on the GPU that draws the app's window before one on the other GPU, which can then stay asleep (not yet tried on such a computer); the connection-quality panel names the decoder's GPU. Before GStreamer 1.24 (Ubuntu 22.04, Debian 12), Intel and AMD graphics decode in hardware only with `gstreamer1.0-vaapi`, which the table lists. Without these packages it uses JPEG (the names come from each distribution's packaging and have not all been tried):

| | Debian / Ubuntu | Fedora | Arch |
| --- | --- | --- | --- |
| Always | `gstreamer1.0-plugins-base gstreamer1.0-plugins-bad` | `gstreamer1-plugins-base gstreamer1-plugins-bad-free` | `gst-plugins-base gst-plugins-bad` |
| Software decoding | `gstreamer1.0-libav` | `gstreamer1-plugin-openh264` (H.264 only) or RPM Fusion's `gstreamer1-libav` | `gst-libav` |
| Intel GPU | `intel-media-va-driver`; before GStreamer 1.24 also `gstreamer1.0-vaapi` | `intel-media-driver` | `intel-media-driver` |
| AMD GPU | `mesa-va-drivers`; before GStreamer 1.24 also `gstreamer1.0-vaapi` | RPM Fusion's `mesa-va-drivers-freeworld` | `mesa` |
| NVIDIA GPU | the proprietary driver | RPM Fusion's `akmod-nvidia` and `xorg-x11-drv-nvidia-cuda-libs` | `nvidia-utils` |

When an install would give a better picture, the top of the connection-quality panel and **Display → Codec** say so, until you choose **Don't show again**, which this computer remembers. On Windows, where the graphics decode H.265 but Microsoft's HEVC Video Extensions are missing, so that sessions run on H.264, **Get HEVC Video Extensions** opens them in the Microsoft Store, where they are a paid app; a PC whose maker included them never shows this hint. On Linux, without GStreamer's video decoders (the picture is then JPEG) the hint shows the command that installs the table's first two rows on Debian, Ubuntu, Fedora or Arch, and without a hardware H.265 decoder it points to the GPU rows: a video driver and, on Intel and AMD before GStreamer 1.24, `gstreamer1.0-vaapi`; **Installation guide** opens this section. The H.265 hints show only while **Codec** is **Auto**. The app looks for decoders once each time it starts, so quit it (from the tray) and open it again once the install is done.

**Another screen.** When the remote computer has more than one display (a Mac with an external monitor, say) and you control it, **Display → Remote display** lists them, numbered as on that computer's card; on a phone it is under **More**. Choosing one shows and controls that display instead, at once, without reconnecting; if the screen you are viewing is unplugged, the menu still offers the ones left. Everyone viewing that computer switches with you, and a resolution you changed on the previous display goes back first. Once everyone has disconnected, the next connection starts on the display chosen on the computer's card again. Both computers need this version; a Windows computer shared with **Turn on remote control** keeps to the display chosen on its card.

**Typing.** **Shortcuts → Input method** chooses, per computer, how your keyboard types. **This computer's** (the default) lets your own input method compose, Chinese, Japanese or Korean included, with its candidates next to the remote pointer, and sends the text it commits; a Shift or Ctrl+Space tap on its own stays here to switch your input method. Some input methods (WeType on Windows, for one) also take Shift held through a mouse click as that switch, so after a Shift+click yours may type English, as in any other app; a Shift tap switches it back. **The remote computer's** sends keys by their place on the keyboard, so the remote computer's layout and input method type them; **Switch input method** in Shortcuts sends Win+Space to Windows or Ctrl+Space to a Mac. Toward a Mac, Shortcuts offers the Mac's own **Switch app** (⌘Tab), **Force Quit** (⌥⌘Esc) and **Spotlight** (⌘Space) in place of the Windows entries, and the phone's modifier bar reads ⌃ ⌥ ⇧ ⌘. Between a Mac and another computer, Cmd and Ctrl swap places by default (**Cmd acts as Ctrl** or **Ctrl acts as Cmd** in the same menu). A remote computer on an older pb-mapper takes letters, digits and Space as keys and the rest as text.

**Full screen** (the app on Windows): while the picture has the keyboard and you control, your own system's shortcuts go to the remote computer alone — the Windows key and Alt with whatever you press while holding them (Alt+Tab, Alt+F4, Win+D, Win+Space), Ctrl+Esc, Ctrl+Shift+Esc, F10 and Print Screen — and a lone Windows key opens the remote computer's Start menu. Your input method still composes. Leave full screen from the toolbar at the top, or switch to another app with the mouse, and they are this computer's again. Ctrl+Alt+Del and Win+L act on this computer too: Windows takes them before any app.

**Scrolling** (not yet tried on a device). One notch of your mouse wheel scrolls the remote computer one notch, as far as a notch scrolls there, on Windows, macOS and Linux alike. A quick swipe on a touchpad keeps the remote computer scrolling after your fingers lift, slowing as the app's own lists do (on a Mac as an iPhone's do, elsewhere as Android's do), until you touch the touchpad again, click or turn the wheel. A Windows or Mac computer on this version takes a touchpad's scrolling as smoothly as your fingers move; an older one scrolls a notch at a time.

**Staying connected.** When the picture comes directly across the internet, the viewer keeps a second, paused connection to the same computer through the relay. If the direct path stops carrying anything while the relay still works (a firewall that starts dropping UDP, a router that changes the computer's address), the viewer switches to it after about 1.5 s without a byte, longer on a slow path, instead of waiting 4 s for the session to end and reconnecting; the computer keeps you in its viewer list, and keeps your control and its changed resolution. The picture comes back from a fresh keyframe. The other way round, a session that had to start on the relay because a direct path failed for a moment keeps trying a direct connection beside it (no sooner than direct connections are paused after such a failure, 10 s at first) and moves onto it as soon as it connects. Neither helps when this computer's own network changes, from Wi-Fi to mobile data say: both connections end and the viewer reconnects as before. A session within one local network, a relay-only session, and a computer on an older pb-mapper have no second connection.

**The pointer** takes the remote computer's shape (a text beam over text, a hand over links, resize arrows at window edges). While you control from a desktop, your own pointer changes shape over the picture, to the remote computer's own picture of it where your system has no such pointer (an app's own cursor, or a busy pointer on a Mac), and still moves as quickly as your mouse; a phone draws it. A remote computer on an older pb-mapper shows a plain arrow.

**Supervising agents.** Remote desktop opens in View mode. On the sharing computer, choose **Separate viewer, owner and agent invitations** to rotate the original invitation. The new ordinary link allows viewing only. Give an owner invitation (`pbo1.`) to the supervisor and a different agent invitation (`pba1.`) to each agent. Owner and agent invitations expire after an hour or when sharing stops or becomes view-only. Switching from the Windows service to the app keeps this policy and requires fresh invitations.

**Operators and limits** shows active and reserved places. The defaults are four operators total, up to four people and up to four agents. The four viewing seats are separate. Each agent invitation reserves a place. Revoke unused invitations to make room. Colours and numbers identify each operator's pointer. Everyone shares the desktop's mouse and keyboard focus. An owner can supervise a five-minute shared turn, pause agents by sending input, explicitly let them continue or take over and disconnect them even when the room is full.

**AI agents.** On macOS, Windows and Linux, tap the round button on the Remote desktop page and then **AI agents**: a sheet opens with the cards below. On an Android phone it holds only **This phone**.

- **What agents may do on this computer** is the **Agents** tile under **This computer**, on a Mac or Windows PC that shares from the app. It adds accessibility tools; **Run commands** and **Read and write files** are switches of their own under **More settings**, on once you choose **Turn on remote control**. Windows background sharing supports screenshots and, when allowed, mouse and keyboard control. On a desktop without separate roles, anyone with its invitation can use these tools while they are on. Only give access to people you trust.
- **This phone → Let agents use this phone** (Android 11 or later; run on an Android 14 emulator in CI, not yet tried on a phone) lets agents running on a computer see the phone's screen, tap, swipe and type, press Back and Home, and read what apps show, through the same accessibility service, whether or not the screen is shared. Add the phone on that computer with its agent invitation, under **Devices agents can use**. The invitation stays the same across restarts; while you share the screen with control allowed, it also lets agents fall back on the remote desktop. Touches and typing are refused while the phone is locked. Anyone holding the invitation can use the phone this way, so share it privately; it is not the invitation viewers get, and someone invited to the shared screen cannot use the phone as an agent with it.
- **Connect an agent** starts an endpoint that only this computer can reach (`127.0.0.1`, port 47391 unless you change it under More options), behind a token: MCP at `/mcp`, REST under `/v1`. It then gives the command for Claude Code, a configuration entry for Cursor and other MCP clients, and curl examples. Whoever has the token on this computer can use every computer in the list: keep it private, and **Reset** it if it may have leaked.
- **Devices agents can use** lists available local and remembered computers. To add one, paste an invitation for a dedicated agent (`pba1.`), native service (`pbc1.`) or desktop (`pbd1.`). In a device's menu, **Test connection** checks connectivity and **Take a look** fetches a screenshot. Both may use a viewing seat briefly. Added computers are encrypted by the system on macOS and Windows, or with a key in a file readable only by your user on Linux.

The endpoint's routes and the `pb-mapper-computer` command are described in [computer use](computer-use.zh-CN.md) (Chinese).

**Tested on a Mac:** screen capture on the built-in Retina and external displays, and view-only streaming to the macOS viewer. Without Accessibility the app starts a new share in view-only mode. Sharing an Android phone, and agents on one, have run on an Android 14 emulator in CI and not yet on a phone. iPhone and iPad device testing is pending. The Linux viewer has run only under WSL. See [remote desktop](remote-desktop.md#measurements-and-remaining-acceptance) for what was checked where.

**Installing and updating on Windows.** The setup program installs pb-mapper, for every user when you allow its administrator prompt, and adds a "pb-mapper" Start menu entry. The setup of 0.11.0 made its shortcuts start the desktop helper, which shows nothing, so pb-mapper seemed missing and did not start at sign-in: install 0.12.0 by hand once (the in-app update of 0.11.0 still takes its old way), and pin it to the taskbar again if you had pinned it. From 0.12.0 on, **Update** in the app keeps the app open until Windows has allowed the installation, then reopens it. If you upgrade by hand while the desktop service shares this computer, quit the old window, open pb-mapper from the Start menu, and update the desktop service from **This computer** on the Remote desktop page.

## Environment variables

- `PB_MAPPER_SERVER`: default server address for the CLI
- `MSG_HEADER_KEY`: 32-character administrator key or a `pbmt1_` temporary credential
- `PB_MAPPER_AUTH_STATE_DIR`: relay auth-state directory (Linux services default `/var/lib/pb-mapper/auth`; unprivileged Linux, macOS, and Windows use a user-writable application directory)
- `PB_MAPPER_AUTH_MAX_TEMP_KEYS`: fixed temporary-key capacity, default `65536`
- `PB_MAPPER_AUTH_MAX_TEMP_TTL_SECS`: maximum temporary-key TTL, default 30 days
- `PB_MAPPER_LEGACY_PROTOCOL`: `allow` or `deny`, default `allow`
- `PB_MAPPER_MAX_SERVICES_PER_NAMESPACE`: service names per namespace, default `256`
- `PB_MAPPER_MAX_REGISTER_CONNECTIONS_PER_SERVICE`: control connections per service, default `16`
- `PB_MAPPER_MAX_STREAMS_PER_NAMESPACE`: active streams per namespace, default `1024`
- `PB_MAPPER_NEW_STREAMS_PER_SECOND`: sustained new-stream rate per namespace, default `100`
- `PB_MAPPER_NEW_STREAMS_BURST`: new-stream burst per namespace, default `200`
- `PB_MAPPER_KEEP_ALIVE`: enable TCP keep-alive (set to `ON`)
- `PB_MAPPER_TCP_CONGESTION`: the relay's TCP congestion control on Linux, such as `bbr`, when `--tcp-congestion` is not given; unset keeps the kernel's default
- `PB_MAPPER_LOG_FORMAT`: tracing output format, one of `pretty` (default), `compact`, or `json`
- `PB_MAPPER_CONTROL_IO_TIMEOUT`: general control I/O timeout, default `30s`; recovery setup applies shorter adaptive/total deadlines (at most `5s`), and a smaller configured value still applies
- `PB_MAPPER_STREAM_ACK_TIMEOUT`: initial/minimum stream ACK budget, default `300ms`; each control connection adapts it to latency/timeouts before trying another candidate
- `PB_MAPPER_STREAM_READY_TIMEOUT`: minimum data-ready wait after a stream ACK, default `1s`; increased to at least twice the adaptive ACK budget, within the total setup deadline
- `PB_MAPPER_STREAM_RECOVERY_TIMEOUT`: minimum replacement-registration window, default `2s`; also allows suspect grace + initial ACK budget + `200ms`, within the `5s` whole-setup deadline
- `PB_MAPPER_CONTROL_CONN_POOL_SIZE`: number of parallel server-side control connections per registered service, default `2`, maximum `16`
- `PB_MAPPER_CONTROL_HEARTBEAT_INTERVAL`: interval between register-role control heartbeats, default `2s`
- `PB_MAPPER_CONTROL_HEARTBEAT_TOLERANCE`: how long a registered control connection may go without inbound control activity before it becomes suspect and is probed, default `6s`
- `PB_MAPPER_CONTROL_SUSPECT_GRACE`: additional control silence tolerated before reconnecting, and minimum relay confirmation grace, default `2s`; inventory presence cannot extend the receive deadline
- `PB_MAPPER_REGISTRATION_PROBE_TIMEOUT`: timeout for each register-role remote registration status probe, default `1s`
- `PB_MAPPER_SERVER_LEASE_TIMEOUT`: server-side idle lease timeout for V2 registered control connections, default `15s`
- `PB_MAPPER_SERVER_LEASE_SWEEP_INTERVAL`: how often the server sweeps registered control connections whose lease has expired, default `5s`. A zero falls back to the default: each sweep scans every registration, so a zero period would starve the traffic it protects
- `PB_MAPPER_REGISTRATION_REJECT_BACKOFF_MIN` / `_MAX`: how long the register role waits after the server *refuses* a registration — a full connection quota, say — as opposed to failing to reach it, default `5s` and `80s`. A zero at either end falls back to that default; a maximum below the minimum collapses the ladder to a fixed delay
- `PB_MAPPER_CLIENT_HEALTH_CHECK_INTERVAL`: how often the client-side local listener rechecks that the remote service key is still registered, default `15s`
- `PB_MAPPER_CLIENT_HEALTH_CHECK_TIMEOUT`: maximum duration of each background key health check, default `5s`; the adaptive setup budget may shorten it
- `PB_MAPPER_CLIENT_HEALTH_FAILURE_THRESHOLD`: consecutive failed health checks before reporting `retrying`, default `3`; the local listener remains bound
- `PB_MAPPER_TUNNEL_IDLE_TIMEOUT`: close a fully idle TCP tunnel after this duration, default `1h`
- `PB_MAPPER_HALF_CLOSE_IDLE_TIMEOUT`: close a half-closed TCP tunnel after this idle duration, default `60s`
- `RUST_LOG`: logging level, for example `info` or `debug`

Timeout values accept plain seconds or `ms`/`s`/`m`/`h` suffixes, for example `500ms`, `60s`, `10m`, or `1h`.

## Docker deployment

For containerized deployment of the server, see [`DOCKER_README.md`](../DOCKER_README.md).
