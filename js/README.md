# pb-mapper (Node)

TypeScript/JavaScript bindings for [pb-mapper](https://github.com/acking-you/pb-mapper),
built with Node-API (napi-rs). Publish a private TCP/UDP service with `register`
and reach it on a local port with `connect`. Every connection goes peer to peer
over QUIC when the networks allow it and falls back to the relay before any
byte is sent when they do not. Reconnection and recovery are automatic.

```bash
npm install pb-mapper
```

The package ships prebuilt native addons for 64-bit glibc Linux (x64, arm64),
macOS (x64, arm64) and Windows x64. It supports Node.js 18+ and Bun 1.1+.
Browsers and edge runtimes cannot load Node-API addons.

```ts
import { Client } from "pb-mapper";

const client = new Client({
  server: "relay.example.com:7666",
  credential: process.env.MSG_HEADER_KEY!,
  keepAlive: true,
});

// Publish a local service...
const reg = await client.register({
  key: "web", localAddr: "127.0.0.1:8080", transport: "tcp",
});
await reg.waitReady();

// ...and reach it on a local port, direct first.
const conn = await client.connect({
  key: "web", localAddr: "127.0.0.1:9090", transport: "tcp",
});
await conn.waitReady();

await conn.stop();
await reg.stop();
```

## Computer use

Use the local gateway in the app or install it separately with
`cargo install pb-mapper-computer-cli --locked`. Run `pb-mapper-computer gateway`
with `PB_MAPPER_SERVER`, `MSG_HEADER_KEY` and the comma-separated invitations
in `PB_MAPPER_GATEWAY_COMPUTERS`. Keep secrets out of command arguments. The
`pb-mapper/computer` entry point connects only to 127.0.0.1. It works
independently of the native addon. Pass the gateway token as a secret.
Owner invitations stay with the person operating the viewer. When running
Bun before 1.4.5 with an HTTP proxy, include `127.0.0.1` in `NO_PROXY`.
The client requests a [direct connection](https://bun.com/docs/runtime/networking/fetch#proxying-requests)
and refuses to send through a proxy on older runtimes.

```ts
import { ComputerClient } from "pb-mapper/computer";

const agent = new ComputerClient({ token: process.env.PB_MAPPER_GATEWAY_TOKEN! });
const [machine] = await agent.computers();
if (machine) {
  const state = await agent.sessionState(machine.id);
  console.log(state.state, state.participants.length);
  // This explicitly requests a picture from the authorized machine.
  const shot = await agent.call(machine.id, "screenshot");
  console.log(shot.result.width, shot.result.height, shot.result.tier);
}
await agent.close();
```

`computers()`, `tools()` and `sessionState(id)` read local information.
`check(id)` actively probes and can take a picture. Use `tools()` for the
available argument schemas. Each `call(id, tool, args)` returns a structured
`result`, `text` and base64 `images`. Pass the picture's `capture` with
pixel coordinates. A transport failure or timeout after a write can
leave its outcome unknown. The client never replays a request.

For a short sequence, select and verify the device ID first. Coordinates
are fractions of the display from the top left. Stop for a new observation
before choosing a target that might have moved.

```js
const run = await agent.runSteps(id, [
  { op: "swipe", direction: "up", x: 0.5, y: 0.8, distance: 0.5 },
  { op: "wait", ms: 350 },
], { screenshot: true });
console.log(run.result.receipt.progress);
```

Files & messages must be enabled on the host. Pass the optional snapshot
to keep each call on the same exchange. The client uploads or downloads a file
in one HTTP request, checks SHA-256 and requires a new, explicitly chosen
local destination. A transfer refreshes the timeout as bytes move.

```js
const room = await agent.exchange(id);
const sent = await agent.sendFile(id, "./report.pdf", "report.pdf", room);
await agent.sendMessage(id, "Report ready", room);
await agent.shareClipboard(id, "Shared text", room);
await agent.receiveFile(id, sent.id, "./received-report.pdf", room);
```

On a computer sharing SSH, `openSsh` returns a command for the machine
running the gateway. Run the command in a terminal there.

```js
const { command, host, port } = await agent.openSsh(id, {
  session: room.session,
  login: "alex",
  localPort: 2222,
});
console.log(command); // ssh -p 2222 alex@127.0.0.1
```

Omit `localPort` to reuse the current port or
pick a free one on the first call. Choose a value from 1 to 65535 to move
the listener. If that port is busy, the old command still works. Omit
`login` to use the host's suggestion or OpenSSH's default. The port accepts
repeated connections while this exchange and controller are active.
`connect_within_secs` is zero for this lifetime. The destination stays on
the remote computer's loopback port 22. OpenSSH handles authentication and
host key checks.

For advanced use, `await agent.sshProfile(id, room)` checks `profile.listening`
and reads the optional `profile.login` without binding a port. When the
desktop app serves this gateway, `connection.command` and
`connection.config` use its OpenSSH ProxyCommand. `connection` is null
without the app, a login or a responding SSH service.

Keep one client per agent. It manages its own local session, capture IDs,
element IDs and receipts. Reuse that client across calls. A remote identity
comes from the invitation used to register the computer. Take a new picture
when focus changes, the GUI connection closes or the capture reaches 30 s.

Supply an opaque `action_id` such as a UUID for a write, or keep the
generated one in `result.receipt.action_id` or `ComputerError.actionId`.
Read a lost result with `await agent.actionResult(id, actionId)`. If the
connection breaks during an upload, `sendFile` checks for that receipt
once in the original session. It never resends the file. A pending
or missing receipt never authorizes a retry. Duplicates return HTTP 409
with the original receipt in `error.receipt`. Entries last ten minutes
on the same driver and session. Closing the client ends the session.

With `screenshot: true`, input returns a fresh picture or `screenshot_error`
separately from the receipt. `accepted` means the channel accepted input.
For `verified`, request a specific postcondition, for example
`verify: { focused_window: windowId }`. Set `wait_ms` to bound observation.
On `unknown` or `partial`, observe again and check the result with a person.

The optional `recovery` object gives picture status, last observation time,
and separate idle and retry estimates. To record a target application's
timeout locally use `await agent.reportApplication(id, "timeout")`. This
has no effect on remote connectivity. Pass `"unknown"` to clear the report.

Use a separate host-issued `pba1.` invitation and fleet ID for each
agent, even on the same computer. The same invitation always represents
the same participant. The gateway credential can access every ID in its
fleet. Use separate gateways when callers need different permissions.

```js
import { renderOperatorOverlay } from "pb-mapper/computer";

const { result: picture } = await agent.call(id, "screenshot");
const view = await agent.operators(id);
const svg = renderOperatorOverlay(view, picture, {
  showSelf: false, labels: true, coordinates: true, activity: true,
});
```

The transparent SVG can be placed over the displayed image or stored
separately. Rendering is local with no native addon, input or network calls.
Use a full display from the same session. A crop or older gateway may have
no `full_display` ID. Clear the layer on `null`, display changes, stale frames,
secure desktops and disconnects. Redraw with `elapsedMs` set to the time
since the roster arrived to expire individual action labels and click rings.
For a custom renderer, read `view.me` and `view.roster.operators`.

`operators()` actively reads the host's `limits` and positions. The passive
alternative is `(await agent.sessionState(id)).operators`, which includes
the observation time and age. Each cursor persists across actions. Remove
positions that leave the list, and expire action hints independently.
A second agent cannot interrupt a drag or use the first agent's capture.
Acquire a new screenshot if input reports a changed target.

For a single activity indicator, use `(await agent.sessionState(id)).agent_activity`.
A sample includes the source, action kind, age in milliseconds and optionally
a position in physical display pixels. Scale `x` and `y` by the display
`width` and `height` when mapping to a picture. Remove the overlay on a
missing sample and after 2400 ms minus the reported age. No keys, typed
text or window names are present.

For owner operations, pass a private `pbo1.` invitation to the separate
owner API. It must match the selected computer. Do not save it in the
agent fleet or share it with a model. The gateway token alone cannot
authorize these operations. Only an invitation created by the host with
manager permission can issue agents or change limits.

```js
const owner = agent.owner(id, ownerInvitation);
const current = await owner.status();
if (current.manager) {
  const limits = { total: 3, humans: 1, agents: 2 };
  const updated = await owner.setLimits(limits, current.access.revision);
  if (updated.outcome === "applied") {
    const issued = await owner.inviteAgent(updated.access.revision);
    if (issued.outcome === "applied") {
      // Send issued.invitation privately to the new agent.
      // Keep issued.participant to revoke that agent later.
    }
  }
}
```

Use `revokeAgent(participant, revision)` to end one grant, `takeOver(revision)`
to disconnect all agents, and `release(revision)` to release exclusive control.
For supervised work use `share(seconds, revision)`, `pause(revision)`,
`resume(revision)` and `handOver(revision)`. Start and resume require the
same owner to be actively watching. Each method takes an optional final
request number. Check the returned outcome. On a conflict or a lost
response, read `status()` before deciding what to do next. The gateway
never stores or replays the issued invitation.

A paired agent can also read `(await agent.sessionState(id)).agent_control`.
Its optional `collaboration` records `paused`, `draining` and
`remaining_secs` at the observation time. Allow for `age_ms` when
showing a countdown. If paused, wait for the owner to resume. After
`share` or `resume`, the owner's `status()` can still show `draining`
while earlier inputs are released. Wait for that revision to be active
with no pause and `draining` false, then take a fresh picture before input.
The local gateway cannot authorize an owner action.

The default port is 47391. Set `port` for a different local gateway and
`timeoutMs` for commands that need more than the default 90 seconds.

## Paths

The relay carrier remains TCP by default. Set `relayTransport: "quic"` in
`new Client(...)` to use QUIC for registration, connection and SDK requests;
`client.relayTransport()` reads it back. The relay must enable
`--quic-listen IP:UDPPORT`; authenticated discovery still needs its TCP port,
and `await client.relayQuicPort()` asks over it whether QUIC is offered (`null`
when not). `await client.relayDiagnostics()` exposes pooled connection reuse,
RTT, loss, bandwidth and byte counters, and `controlRttMs`, the smoothed
round trip of every tunnel's control exchanges over either carrier;
`client.subscribeRelayMetrics(everyMs)` samples it as time passes. Tunnel
`diagnostics().relayTransport` shows the selected carrier. This setting is
independent of the direct/relay policy.

`register` allows direct sessions and `connect` uses `path: "auto"` by
default: try UDP hole punching and mutually authenticated QUIC, and fall back
to the relay if setup fails before commit. After commit a failed connection
closes and is never replayed onto the relay. After a fallback, the tunnel sends
its next connections straight to the relay for a while (10 s doubling to 5 min,
cleared by a direct success or `notifyNetworkChange()`).

To stay on the relay, register with `allowDirect: false` or connect with
`path: "relay-only"`. Established direct connections survive coordinator loss
and credential revocation; local `stop()` closes them.

When hole punching fails, a tunnel asks the router to map its direct UDP port
(PCP, NAT-PMP or UPnP) and offers that address to later sessions:
`portMapping: "auto"`, the default for `register` and `connect`. Where
punching works the router is never asked. `"always"` asks from the first
direct session, `"off"` never; the relay-only path never asks. A lease is
renewed while the tunnel runs and released when it stops, and
`diagnostics().portMapping` says where it stands (`standby` until a punch
fails).

When both ends share a Wi-Fi or LAN, direct setup tries that network first:
`lanFirst: true`, the default for `register` and `connect`. With
`lanFirst: false` the peer's addresses are probed in the order offered and
nothing waits for the LAN; it is still detected and reported, and
`diagnostics().lanFirst` says which the tunnel runs with.

A path within that LAN runs over QUIC unless the connection asks for TCP with
`lanTransport: "tcp"`: TCP is then tried first, 300 ms ahead of QUIC with
`lanFirst` on, and the session falls back to QUIC on the LAN when the
publisher's firewall stops TCP. A path across the internet is always QUIC.
Registrations serve TCP on demand, on their LAN addresses only; `lanTcp: false`
refuses it. `diagnostics().lanTransport` says what a connection asks for, and
a direct link's `transport` what it runs over.

## Listening for changes

Three feeds, all free of credentials and payload. The status:

```ts
// Resolves on every status change; once the tunnel settles as "stopped" or
// "failed:<reason>", every call resolves at once, which ends the loop.
let status = conn.status();
while (status !== "stopped" && !status.startsWith("failed")) {
  status = await conn.nextStatus();
  console.log("status:", status);
}
```

And every event, as it happens: `subscribeEvents()` yields the outcomes the
tunnel kept, then each event until the tunnel stops and its cleanup, the port
mapping's release included, has reported.

```ts
const events = conn.subscribeEvents();
try {
  for (let event; (event = await events.next()) !== null;) {
    console.log(event.kind, event);
  }
} finally {
  events.close(); // also resolves a pending next() with null
}
```

Each reader has its own queue of 128 events and nothing queues on the JS
side while no one reads. One that falls further behind gets a rejection that
says how many it missed: read `diagnostics()` and keep reading.
`next(timeoutMs)` rejects when the time passes first, without losing an
event. A stream carries the steps as well as the outcomes: `phase_changed`,
`direct_stage_changed`, `direct_abandoned`, `session_opened`,
`session_closed` (with `durationMs`, `sentBytes` and `receivedBytes`),
`lan_detected`, `path_selected`, `lan_missed` (with where the session went
instead, `took`) and `port_mapping_changed`, whose `mapping` is the mapping as it now stands.
`release_sent` there is a PCP or NAT-PMP deletion the router does not
acknowledge; `released` is one UPnP confirmed. A `direct_fallback` says
why in `reason`; a kind added by a later version reads `unknown`.

And the figures that keep changing: `metrics()` reads them now, and
`subscribeMetrics(everyMs)` samples them at once, then every `everyMs` (one
second by default) and whenever a session opens or closes, until the tunnel
stops.

```ts
const metrics = conn.subscribeMetrics(1000);
try {
  for (let sample; (sample = await metrics.next()) !== null;) {
    const { relay, direct } = sample.traffic;
    console.log(sample.sessions, relay.sent, relay.received, direct.sent, sample.relay.rttMs);
  }
} finally {
  metrics.close();
}
```

A sample is taken when `next()` resolves, so nothing queues and a slow
reader gets fewer, fresher ones. `traffic` counts the application's bytes on
each path (`direct` includes `lan`; sent is what this end's local side sent),
on both ends and for every session, a relay-only one included. One second
suits a panel on screen; lists and logs need five or more.

`diagnostics()` is a credential-free snapshot for dashboards and logs:

- `events`: the last 16 outcomes, `relay_ready`, `relay_failed`,
  `network_changed`, `direct_established`, `direct_fallback` and `stopped`,
  each with a `seq` so a poller can print only new ones, plus `latencyMs`,
  `failure`, `retryInMs`, `setupMs` or `stage` as they apply;
- `portMapping`, when the tunnel maps its port: the mapping as it stands,
  and its requests, renewals and failures;
- `direct`: sessions per path, active sessions, fallbacks, and the attempt in
  flight with its stage (`negotiating`, `discovering`, `punching`,
  `committing`);
- `traffic` and `relayRttMs`, as `metrics()` reports them;
- recovery counters: attempts, consecutive failures, setup latency, next retry.

Call `client.notifyNetworkChange()` from the host's network-change or resume
notification: waiting retries start at once and direct is tried again.

## Credentials and the relay

With the administrator key, `client.admin()` manages temporary `pbmt1_`
credentials and inspects the relay:

```ts
const admin = client.admin();
const issued = await admin.issueKey(3600, "agent-session");  // ttl in seconds
await admin.renewKey(issued.keyId, 7200);
console.log(await admin.listKeys(), await admin.listServices(), await admin.listConnections());
await admin.revokeKey(issued.keyId);                           // live relay connections close
```

Every credential has its own namespace: `client.listKeys()`, `serviceStatus()`,
`sessionsJson()` and `remoteId()` only ever see that namespace.

## Examples

Runnable scripts in [`examples/`](examples) read `PB_MAPPER_SERVER` and
`MSG_HEADER_KEY`:

| Script | Shows |
| --- | --- |
| [`register.mjs`](examples/register.mjs) | Publish a TCP or UDP service, optionally relay-only |
| [`connect.mjs`](examples/connect.mjs) | Reach it, listen with `nextStatus()`, print new events |
| [`admin.mjs`](examples/admin.mjs) | The credential lifecycle and the relay inventory |
| [`remote-control.mjs`](examples/remote-control.mjs) | One scoped credential per agent session, revoked at the end |

## TCP idle connection reclamation

`client.registerWithIdleTimeout(request, idleTimeoutMs)` reclaims abandoned
data connections on the publishing device. The timeout is a non-negative safe
integer in milliseconds; zero disables it. Traffic in either direction resets
the deadline. UDP is rejected. Choose a deadline longer than the service's
legitimate quiet periods, or use application heartbeats.

## Building from source

Run these commands from the repository root for the native tunnel tests
and the synthetic two-agent gateway test.

```bash
cargo build --locked --bin pb-mapper
cargo build --locked -p pb-mapper --features computer-gateway --example computer_loopback
export PB_MAPPER_BIN="$PWD/target/debug/pb-mapper"
export PB_MAPPER_COMPUTER_EXAMPLE="$PWD/target/debug/examples/computer_loopback"
cd js
bun install --frozen-lockfile
bun run build:release
bun test
```

On Windows, include `.exe` in both binary paths. Rebuild the gateway
example if the same target directory was last used to run the example
with only `computer-use`. Cargo writes both builds to the same path.
