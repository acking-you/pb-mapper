# Repository Guidelines

Rules for changing this repository. `CLAUDE.md` is a symlink to this file.
[docs/architecture.md](docs/architecture.md) maps the code;
[docs/README.md](docs/README.md) indexes the design docs.

## Iron rules
These two hold for every change, and a change that breaks either is not
done.
- **Core tests only.** A test exists only where it shows a core capability
  working end to end, or is the one check of a decision that security or
  compatibility rests on: a credential, token or certificate pin refused, a
  wire format an older peer reads, a default every entry point shares.
  Nothing else is written and nothing else is kept. Edge cases, wording,
  helpers, layouts, timing, input matrices and a second test of what one
  already shows are deleted, with the support code, fixtures and
  dev-dependencies only they used. A bug fix adds a test only when the bug
  was in one of those core paths.
- **Crates first.** A subsystem, platform backend or reusable component is
  a workspace crate of its own, never a `mod` grown inside an existing one
  (the rule is under Rust). Code that is added is split that way before it
  is merged, not after.

## Subagents
- Run subagents, workflow agents and delegated sessions on a cheap, practical
  model (Claude Opus 5.5 rather than Claude Fable 5.2, for example) unless the
  user asks for another.
- Name the model when spawning; left unset, an agent inherits the session's.

## Architecture
- One `pb-mapper` binary (`crates/pb-mapper-cli/src/bin/pb-mapper.rs`) with the
  roles `server`, `register`, `connect`, `status` and `admin`.
- Dependencies point one way: `pb-mapper-cli`, the `pb-mapper` SDK facade and
  `pb-mapper-node` → `pb-mapper-server` / `pb-mapper-client` →
  `pb-mapper-protocol` → `pb-mapper-auth` → `pb-mapper-core`. Server and
  client never depend on each other outside tests. `pb-mapper-testkit` is test
  support only.
- `p2p` is a feature that `pb-mapper-server` and `pb-mapper-client` leave off,
  so alone they are relay-only; the CLI, the facade, the Node addon, the FFI,
  the desktop's host and viewer and the computer crates turn it on. Never make
  it a default of those two crates.
- The remote desktop sits above `pb-mapper-client`, as crates of their own:
  `pb-mapper-desktop-host` and `pb-mapper-desktop-viewer` →
  `pb-mapper-desktop-codec` (the host's, over `pb-mapper-desktop-sps`),
  `pb-mapper-desktop-qos` and `pb-mapper-desktop-transport` →
  `pb-mapper-desktop-proto`, the messages and types both ends share, without
  I/O. The host's platforms are crates over `pb-mapper-desktop-platform`
  (the seam each OS fills: the platform traits, backend failures, the
  display-mode journal and thread C's wait), `pb-mapper-desktop-mac` and
  `pb-mapper-desktop-android`, which the host depends on for its target;
  Windows' stays in the host (`src/platform/windows/`), as its helper is
  both below the host and above it. The host and the viewer never depend on
  each other outside tests. `pb-mapper-desktop` re-exports them at the paths
  it always had; the SDK facade's `desktop` feature re-exports it, and of
  what ships only the FFI enables it.
- The desktop names an operating system's API only in its platforms,
  chosen at compile time (Windows, macOS and Android today):
  `pb-mapper-desktop-mac`, `pb-mapper-desktop-android` and the host's
  `src/platform/windows/`, where capture, encoding, input, cursor and display
  modes all go; and in thread C's wait, `pb-mapper-desktop-platform`'s
  `wait/` (a kqueue on macOS, a waitable timer on Windows). Android's
  platform names none but a system property: the app's services (Kotlin)
  make every Android call, pulling their work through
  `pb-mapper-android-bridge` (no OS API, no JNI) by the natives of
  `pb-mapper-android-jni`, and Rust never calls into Java. The host's
  desktop thread (thread C) calls its `Backend` statically
  (`Engine<B: Backend>`); add no dynamic dispatch per frame or per input.
- Computer use sits beside the desktop. The served machine is
  `pb-mapper-computer-host` (the service and its one GUI thread) over
  `pb-mapper-computer-backend` (the seam each OS fills:
  `pb-mapper-computer-mac`, `pb-mapper-computer-win`,
  `pb-mapper-computer-android`) and
  `pb-mapper-computer-shell` (commands, jobs, files, process trees). The
  controller is `pb-mapper-computer-agent` (its fallback chain) over
  `pb-mapper-computer-ocr`; above it `pb-mapper-computer-fleet` (the
  computers agents may use, each with its driver), then
  `pb-mapper-computer-mcp` (the tools and MCP server).
  `pb-mapper-computer-elements` keeps the controller and native backends
  on the same four-tree history. A backend retains its own handles on the
  GUI thread. Keep this limit in sync with Android's `PhoneTree.KEPT`.
  `pb-mapper-computer-steps` runs input sequences over the driver.
  `pb-mapper-computer-actions` owns receipts and the local activity log.
  Desktop and computer use share `pb-mapper-exchange` over the bounded
  messages in `pb-mapper-exchange-proto`. Check the control grant before
  admitting a participant and cancel the room when sharing stops.
  Computer-use messages live in `pb-mapper-computer-proto`, with no I/O. The host
  side and the agent side never depend on each other outside tests; the
  service shares the desktop's identity under its own ALPN
  (`pb-mapper/computer/1`), and the agent's fallback is an ordinary desktop
  viewer. Only the mac, win, ocr and shell crates (the latter in
  `process/`) name an OS API, and every GUI call runs on the host's one GUI
  thread. The Android backend names none: it plans, and the app's
  accessibility service makes Android's calls, pulling each through
  `pb-mapper-android-bridge`, which the desktop host's Android platform
  shares. `pb-mapper-computer-gateway` (above the
  MCP crate) serves a fleet to local agents over MCP and REST, on the
  loopback addresses only (127.0.0.1 and ::1, both held), behind a bearer
  token, refusing foreign Host and Origin headers. It ships
  in the app (the FFI's `computer_use_*` desktop ops) and as the
  `pb-mapper-computer` binary (`pb-mapper-computer-cli`), never through the
  relay CLI. On a computer the app's computer-use host shares its desktop
  host's identity and token, so it runs only beside the app's own desktop
  host with control allowed, and stops with it, before any op that
  withdraws that control. On Android the phone keeps two identities, its
  shared screen's and its agents', so an invitation to the screen opens
  nothing an agent may do; the computer-use host follows its own switch,
  beside the desktop host while the screen is shared and alone otherwise,
  and carries the desktop's invitation only while that host allows control.
- The app calls Rust through `ui/native/pb_mapper_ffi`, the Flutter C ABI,
  which exports as its own the native video calls of
  `pb-mapper-desktop-video-ffi` and the Android natives of
  `pb-mapper-android-jni`. A call changes on every side at once: the Rust
  export, the Dart lookup, the client interface, its implementation and the
  test fake. A new relay or desktop operation is an `op` of an existing
  `*_call_json` export, not a new export.
- Binary, package and library file names are hardcoded by release workflows,
  Dockerfiles, install scripts and the Dart loader; do not rename them.

## Compatibility invariants
- Every entry point defaults to LAN first, then direct, then the relay. That
  default is written separately, and changes together, in the SDK option
  structs (pinned by `crates/pb-mapper/tests/default_path.rs`), the CLI flags
  (pinned by the tests in `src/bin/pb-mapper/tunnel.rs`), the Node addon, and
  the app: the FFI's `AppConfig` for LAN first, the Dart tunnel and desktop
  forms for direct.
- The relay serves direct coordination on its TCP port number over UDP and
  announces only that port (clients pair it with the relay address they
  dialed); given no direct flag it still starts, relay-only, when that UDP port
  is taken. `--relay-only` on any side restores the pre-direct protocol for it,
  and the 0.7 opt-in flags still parse.
- Relay wire: new fields are optional and omitted when unset; old SDK request
  literals must keep compiling.
- Direct (`crates/*/src/direct`, `pb-mapper-protocol/src/direct.rs`) is tried
  only when the relay, the publisher and that connect all allow it. After a
  pre-commit fallback the consumer pauses direct (10 s doubling to 5 min,
  cleared by a direct success or a network change), so an unpunchable path
  costs one attempt, not one per connection. pb-mapper owns coordination;
  reuse mature crates, not a whole foreign runtime.
- The commit point is StartDirect: the publisher dials its backend only after
  it, and the consumer marks the attempt committed before sending it. Fallback
  to relay happens only before commit, pins the selected publisher and
  generation, and consumes its grant once. After commit nothing is replayed.
- Established direct sessions belong to the endpoints. Coordinator loss,
  credential revocation and a relay rejection must not close them or stop the
  worker that holds them; local stop cancels their tasks and closes the
  endpoint. Session reports are observations, never authorization.
- A path across the internet, punched or not, is QUIC only. Within a LAN the
  dialing end may ask for TCP (`lan_transport`, QUIC by default); the
  publisher serves it on demand (`lan_tcp`, on by default) on LAN addresses
  only, and an older peer or relay, or `lan_tcp = false`, leaves the session
  on QUIC, byte-identical. `DIRECT_VERSION` stays 1.
- Remote desktop: its messages reject unknown fields, so nothing new (a field,
  message or value) reaches a peer that did not list the matching capability,
  and ALPN stays `pb-mapper/desktop/2`. `HELPER_PROTOCOL` covers every request
  and response on both helper pipes (`oop/proto.rs`, and the background host's
  commands with their options and settings) and changes together with both
  `.v<n>` pipe names. Both ends of the helper pipe validate input.
- Display modes change only dynamically, never with `CDS_UPDATEREGISTRY` or
  `CDS_GLOBAL`, journalled before the change. The host restores at session
  end, on revoke, on the owner's Restore and, after a crash, at its next
  start; never over a mode the owner set meanwhile.
- Keep TLS exporter binding, exact certificate pinning, namespace isolation,
  bounded control messages and bounded observation tables intact.
- Never write the process environment after startup; the credential lives in
  process state (`set_process_msg_header_key`).

## Rust
- Read [docs/rust-engineering-guide.md](docs/rust-engineering-guide.md) before
  writing or changing Rust; where it differs from this file or the
  repository's lints, they win.
- Crates first: a new subsystem, platform backend or reusable component gets
  its own workspace crate, not a `mod` in an existing one; a `mod` is for code
  too small or too entangled to stand alone. Move what two crates share down
  into the lowest crate both use, never depend upward, and re-export moved
  items at their old paths. A `#[non_exhaustive]` type another workspace
  crate must build or match exhaustively gets a `#[doc(hidden)]`
  `Exhaustive*` mirror, as `Key` and `HostSupport` have.
- Keep files short: split a file past about 1000 lines along its
  responsibilities, and a test file by what its tests cover; never cut at a
  line count alone.
- Lints: `unwrap_used` and `expect_used` are denied workspace-wide, and a new
  crate takes `[lints] workspace = true`. `#[cfg(test)]` code is exempt through
  `clippy.toml` and needs no attribute; `pb-mapper-testkit` and each `tests/`
  or `examples/` target that unwraps carry a file-level
  `#![allow(clippy::unwrap_used, clippy::expect_used)]`. A production `unwrap`
  or `expect` records its reason at the site.
- Errors: snafu in core, protocol, server and client, wrapping the layer below
  as `source`; auth, the desktop and the FFI keep hand-written types. No
  `thiserror` or `anyhow`. Callers branch on kinds and codes (`AuthFailure`'s
  `code` and `retryable`, the desktop's `FailureKind` read with
  `failure_kind`, the FFI's `ErrorCode`), never on message text.
- Use what exists: `pb-mapper-testkit` and `pb_mapper_core::test_support` for
  shared test support (not a `test-support` feature),
  `pb_mapper_core::durable_file` for atomic state files (not `tempfile`),
  `pb_mapper_core::timeout::RetryBackoff` for retries.
- Edition 2024 on Rust 1.99.1: `rust-toolchain.toml`, `rust-version` and the
  workflows change together.

## Performance
- Keep one owner for a bounded collection where possible. Review nested locks,
  per-entry reference counts and repeated clones. Explain what must outlive
  its owner, how stale handles expire and what happens at capacity.
- On hot paths, prefer borrowed inputs and trait bounds for static dispatch.
  Measure allocations, reads, writes and contention for changes to shared
  data structures. Report trade-offs, including any increase in idle memory.
- Zero cost by default: an unused feature must not add work, allocation or size
  to the relay path. Box rare, large enum variants carried by hot channels.
- Do not copy, queue or spawn per packet on a data path; filter in place.
- Measure before and after a data-path change with the release-mode `*_bench`
  examples, and report the environment with any number; recorded runs go under
  `docs/benchmarks/`. Never put an unmeasured figure in docs or images.

## Dependencies
- Before building a data structure, codec, concurrency primitive or platform
  adapter, check the workspace and established third-party libraries. Prefer
  a maintained library that handles the hard part and fits our semantics.
  Check its license, supported toolchains and targets, dependency cost and
  failure behavior. Reuse an existing dependency when it fits.
- Keep product policy here, including quotas, authorization and wire
  compatibility. If a library cannot express a required invariant or a
  measured performance constraint rules it out, explain the gap in the PR.
  Use ordinary standard library operations directly when they suffice.
- A direct dependency that needs a patch is a fork under `acking-you`, a
  submodule in `deps/` on the maintenance branch `deps/README.md` documents.
  Cargo takes it only as `path` + `version` in `[workspace.dependencies]`,
  with the submodule in `[workspace].exclude`; never `[patch.crates-io]` or a
  git dependency. Push the fork's commit before updating the gitlink, and bump
  a published fork's version, there and here, when its source changes.
  Transitive dependencies stay with Cargo.
- A fork the published SDK uses joins `publish-forks` in `release-sdk.yml`
  under its own package name before it is patched: `deps/stun-proto` still
  matches upstream 2.0.4 and is not published.
- `deps/kanal` and `deps/uni-stream` are kept for maintenance only; builds use
  the registry's `kanal-plus` and `uni-stream`.
- TLS uses ring only, through `quinn::rustls`; never pull in `aws-lc-rs`.

## Verification
CI's gates are `syntax-check.yml` and `nat-traversal.yml` under
`.github/workflows/`. Run what your change touches and say what you could not
run.
- Rust: `cargo fmt --all`,
  `cargo clippy --workspace --all-targets --all-features -- -D warnings`, and
  `cargo test --workspace --all-features` or, for a focused change, the
  narrowest relevant crates and `crates/pb-mapper-cli/tests/*` suites. CI also
  runs `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` and
  `cargo run -p pb-mapper --features desktop --example desktop_loopback`.
- CI's Rust jobs build with huacnlee/cargo (`scripts/ci/install-cargo-fork.sh`)
  and run the tests with `cargo nextest run`, one process per test
  (`.config/nextest.toml`), then the doctests and the `process_environment`
  binaries with `cargo test`; a test must pass under both runners. Releases
  build with the stock Cargo; `release.yml` dispatched with
  `publish_draft=false` builds and checks every archive without publishing.
- NAT traversal, for changes under `crates/`, `deps/` or `Cargo.*`, on Linux:
  `cargo build -p pb-mapper-cli --features port-mapping`, then
  `sudo python3 scripts/test_nat_traversal.py --binary target/debug/pb-mapper`.
- Platform code: the Windows host and helper compile, lint and test only on
  Windows (`-p 'pb-mapper-desktop*' -p pb-mapper-ffi --all-features`). The
  Android host's Rust is tested on every OS against services played by
  threads; its Android build and the JNI are linted only by
  `cargo ndk -t arm64-v8a clippy -p pb-mapper-ffi --locked -- -D warnings`,
  and once more with `--features phone-probe`.
  The Kotlin side's JVM test (the vault key's wrapping; Android itself
  faked) runs with
  `./gradlew :app:testDebugUnitTest` in `ui/android`, once
  `flutter build apk --config-only` in `ui/` has written the git-ignored
  `gradlew`. What calls Android runs in the instrumented tests
  (`./gradlew :app:connectedDebugAndroidTest`, on a device or an emulator;
  CI's `android-emulator`): `PhoneEndToEndTest` needs the library built for
  the device's ABI into `ui/native/android` with `--features phone-probe`,
  which no release enables, and skips without it. An emulator's encoder
  and GPU are software: a phone is checked by
  `scripts/test/android-host-acceptance.md`.
- Node: `cd js && bun install --frozen-lockfile && bun run build:release &&
  bun test`. The end-to-end cases need `cargo build --bin pb-mapper` and skip
  silently without it; on Windows point `PB_MAPPER_BIN` at the `.exe`. The
  addon stays under 7 MiB.
- App, from `ui/`: `flutter gen-l10n` leaving `l10n_untranslated.json` as
  `{}`, `dart format --output=none --set-exit-if-changed lib test tool`,
  `flutter analyze --no-fatal-infos` and `flutter test`. Icons come from
  `AppIcons`, never Material `Icons.*`.
- If a submodule under `deps/` changed, run fmt and clippy inside it too.
- `scripts/release`:
  `python -m unittest discover -s scripts/release -p 'test_*.py'`.

## Testing
- Core tests only, the first iron rule: one test for each core capability,
  end to end, and one for each security or compatibility decision. Before
  writing a test, name the capability or the decision it is the check of;
  if an existing test already is, write none.
- Integration tests build their own relay and tunnels with `pb-mapper-testkit`
  and need no environment setup. Prefer keeping a bound socket over
  `reserve_addr`. Wait on readiness, not sleeps.
- Tests share a process with parallel threads, so unit tests never write the
  environment. An integration test that needs a process-wide variable sets it
  once, before anything starts, in its own `tests/*.rs` binary; code that
  reads the environment is tested in a single-threaded `harness = false`
  binary such as `crates/pb-mapper-core/tests/process_environment.rs`.
- The testkit's `Relay` sets the process credential to `TEST_ADMIN_KEY` once
  per binary; a case that needs another credential passes it to
  `TunnelSpec::credential`. A test that sets or clears the process credential
  holds `PROCESS_CREDENTIAL_TEST_LOCK`, as does every case in its binary that
  relies on it.

## Commits, PRs and releases
- Commits: short and imperative. PRs: summary, rationale, verification, and doc
  updates when behavior changes; attach logs for networking changes.
- A user-visible change adds a bullet under `## [Unreleased]` at the top of
  `CHANGELOG.md`; a release renames that heading. The English and Chinese
  pages of a pair change together, and a new, renamed or retired page updates
  `docs/README.md`.
- A `vX.Y.Z` tag publishes everything: CLI archives, Docker images, the UI, and
  the Rust crates and npm packages (`release-sdk.yml`). The tag, the workspace
  version with its internal crate pins, `js/package.json` with its platform
  packages, and `ui/pubspec.yaml` must match, and the pubspec's build number
  only rises (`docs/ui-updates.md` records the next). Never reuse a tag or
  republish a version. The procedure is
  `skills/pb-mapper-release-pipeline/SKILL.md`.
- `version` stays the first key of `[workspace.package]`, which the release
  workflows read by position; a new published crate joins the publish order in
  `release-sdk.yml`.
- Never commit secrets. Test relays use dedicated credentials and ports.
