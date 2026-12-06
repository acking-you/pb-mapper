# Authentication and Protocol V2

## Background and goals

pb-mapper uses one public relay port for registration, subscription, status, and
administration. Version 0.4 keeps that transport model and adds two credential
levels without adding a TLS-style handshake:

- one 32-byte administrator key owns the relay;
- renewable `pbmt1_` temporary credentials can inspect, register, and connect
  only inside their own namespace;
- the first protocol-v2 frame authenticates and carries the request in one TCP
  flight;
- revocation, expiry, and root-key rotation close affected live control and data
  connections.

TLS is still appropriate when endpoint identity, certificate trust, or traffic
analysis resistance is required. Protocol v2 protects pb-mapper frames with a
pre-shared credential; it is not a replacement for a public-key PKI.

## Model and terminology

| Term | Meaning |
| --- | --- |
| Administrator key | The sole 32-byte root credential. It can manage keys and inspect every namespace. |
| Temporary credential | A printable `pbmt1_...` value containing a key ID and derived 32-byte secret. |
| Key ID | A 64-bit `generation:u32 | slot:u32` identifier used for direct slot lookup. |
| Namespace | `0` for the administrator; for a temporary key, the namespace it was issued into, otherwise its own key ID. |
| Service name | A user-facing name within one namespace. Equal names in different temporary namespaces do not collide. |
| Credential lease | The cancellation object shared by connections authenticated with one credential. |

The administrator key is never copied into a temporary credential. A temporary
secret is derived with HKDF-SHA256 from the administrator key, the persistent
server instance ID, and the key ID. The fixed slot table stores lifecycle
metadata and a weak lease reference, not the temporary secret.

## End-to-end architecture

```mermaid
sequenceDiagram
    participant C as register/connect/admin CLI
    participant R as pb-mapper relay
    participant A as auth actor
    participant M as connection manager

    C->>R: V2 prefix + encrypted first request
    R->>R: derive directional keys and authenticate frame
    R->>A: validate key ID, generation, state, expiry
    A-->>R: namespace + weak credential lease
    alt administrator operation
        R->>A: issue/renew/revoke/status
        A-->>R: durable result after WAL fsync
    else register/connect/status
        R->>M: namespace-scoped service operation
        M-->>R: scoped result or stable error
    end
    R-->>C: encrypted response on the same connection
```

Only the long-lived registration control connection and each independently
opened subscribe/data connection carry a V2 first frame. The relay does not add
an extra authentication exchange when the register process opens a data TCP
connection for a request.

## Protocol-v2 framing

### Initial prefix

Every new client writes this 32-byte clear-text routing prefix:

| Bytes | Field |
| ---: | --- |
| 4 | Magic `PBM2` |
| 1 | Version `2` |
| 1 | Flags, currently `0` |
| 2 | Reserved, currently `0` |
| 8 | Big-endian key ID; `0` means administrator |
| 16 | Connection salt: 8-byte Unix timestamp plus 8 random bytes |

The prefix is not secret. It is authenticated as associated data on every
encrypted frame. Unsupported flags, versions, non-zero reserved bytes, and
timestamps outside the five-minute clock-skew window are rejected before
request dispatch. The encrypted first request is capped at 64 KiB before
authentication, while authenticated continuation frames retain the normal
protocol limit.

### Directional frame keys

HKDF-SHA256 uses the connection salt as salt and the credential's 32-byte secret
as input key material. Two independent outputs are expanded with
`pb-mapper-v2-c2s` and `pb-mapper-v2-s2c`. This prevents nonce reuse across
directions even though both directions begin with counter zero.

### Encrypted frames

Each frame is encoded as:

| Bytes | Field |
| ---: | --- |
| 8 | Big-endian monotonically increasing counter |
| 4 | Big-endian ciphertext length, including the 16-byte GCM tag |
| variable | AES-256-GCM ciphertext and tag |

The 96-bit AES-GCM nonce is four zero bytes followed by the 64-bit counter. AAD
contains the complete initial prefix, one direction byte, the counter, and the
ciphertext length. Counter mismatch, authentication failure, oversized frames,
and counter exhaustion close the connection.

The first client request uses client-to-server counter `0`. The first response
uses server-to-client counter `0`. Later control frames continue from counter
`1` through one stateful reader/writer per direction.

### Replay resistance

The relay fingerprints `(key_id, connection_salt)` and atomically checks and
inserts it in two rotating 1 MiB Bloom filters covering the current and previous
600-second windows, so a max-future first-flight timestamp cannot outlive replay
retention. A probable duplicate is `connection_salt_replayed`. The relay does not encrypt
that error with the already-used first-response nonce, so the presenter may
see a decrypt/EOF instead of a readable frame. One-shot administrator CLI
operations retry once with a fresh salt only for a readable
`connection_salt_replayed` result or a failure before the request is written.
They do not resend after a dropped response, which would duplicate
non-idempotent commands such as `key issue`. Mutating administrator requests additionally claim their
exact fingerprint in the encrypted WAL before dispatch. Those claims survive
restart and compaction for ten minutes after the server accepted them, so an
old captured mutation cannot be replayed after the Bloom window or a process
restart. The client-supplied first-flight timestamp is still checked for
freshness, but it does not control how long the claim is retained.

The relay also appends every admitted first flight to `connection.replay` in
the auth state directory and reloads the last ten minutes of it at start, so a
restart does not reopen the window. One writer thread per relay appends the
first flights that arrive together in one write and one sync, and admits each
only once that sync has completed. A crash in the middle of an append leaves
the log's last record cut off. Its admission was never acknowledged, so at
start the relay drops it, logs `replay_log_cut_off_record_dropped` at warn
level with the file and the bytes dropped, and rewrites the log whole.
Otherwise the log fails closed. If it cannot be read at start, ends in a
cut-off record but holds records naming times more than ten minutes ahead of
the relay's clock (a log damaged before its last record, a file that is no
replay log, or one written before the clock was set back by more than ten
minutes), or a failed append cannot be rolled back, its new directory entry
synced, the log compacted or its writer started, the relay refuses every
protocol-v2 first flight with `connection_replay_store_unavailable` until it
restarts with a log it can read. It says why once, at error level: the event
`replay_log_unavailable` names the file, the step that failed and the
operating system's error (for a failed rollback, also the append error it was
undoing). Removing such a `connection.replay` and restarting lets the relay
admit again, at the cost of forgetting the first flights of the last ten
minutes. An append that fails but leaves the log as it was, as on a full disk
or where the log's directory cannot be created or opened, refuses the first
flights it carried, also with `connection_replay_store_unavailable`, and the
next append tries again; while appends keep failing the relay says so once, at
error level, as `replay_log_append_failed`, with the file, the step and the
error, and again only for a run of failures that follows a success.

After a live root rotation or auth-state reset, the relay keeps the immediately
previous root key and instance id in memory. A first flight still encrypted with
the old temporary credential is decrypted with that previous material so the
client can read the stable `temporary_key_rotated` error instead of a decrypt
failure.

## Credential lifecycle

### Issuance and renewal

`key issue` allocates a free fixed-table slot, increments its generation,
derives the secret, appends an encrypted WAL mutation, calls `fsync`, and only
then exposes the credential. `key renew` keeps the same credential and key ID,
sets its absolute expiry to the given TTL from now, sooner or later than before,
and inserts a new versioned timing-wheel entry. Stale wheel entries are ignored.
A shortened key ends at its new deadline exactly as an expired key does, and the
deadline survives a restart. Renewal is also how a caller recovers a credential
text it lost; `key reveal` returns the same text without changing the expiry.

```bash
export MSG_HEADER_KEY="$(sudo cat /var/lib/pb-mapper/auth/admin.key)"

pb-mapper admin --server relay.example.com:7666 \
  key issue --ttl 24h --label home-web

pb-mapper admin --server relay.example.com:7666 \
  key renew 4294967296 --ttl 7d
```

Temporary TTLs are at least 10 seconds and at most 30 days by default. The
server maximum is configurable. A relay refuses to start with a maximum TTL
outside 10 seconds to 365 days, or a key capacity outside 1 to 1,048,576,
with `auth_config_invalid` before it touches its state directory: the CLI's
flags and the environment keep to those ranges, and an `AuthConfig` an SDK
program builds is checked the same way.

### Namespaces shared by several keys

By default a key owns a namespace named by its key ID, and every device holding
that key shares it. To give a tenant one key per device instead, so that removing a
device revokes one key without moving the others, allocate a namespace and issue
into it:

```bash
pb-mapper admin --server relay.example.com:7666 namespace allocate
pb-mapper admin --server relay.example.com:7666 \
  key issue --ttl 24h --label laptop --namespace 1
```

Every key in a namespace sees the same services, and each is revoked, renewed and
expired on its own. A namespace outlives its keys, so a key issued later meets the
same services. Only the administrator can allocate or issue, and issuing into a
namespace the allocator did not hand out is `namespace_not_allocated`, which covers
namespace `0` and any key's own.

Allocated namespaces are `1` to `2^32 - 1`, which is generation `0` of the key-ID
layout. No key ever has generation `0`, so the two kinds cannot collide. A number
is handed out once, ever: the high-water mark is written and synced before the
number is returned, so a crash or a lost response can waste one but never repeat
it. The mark is kept twice, in its own file and in the encrypted state, so root
rotation, an auth-state reset, a reset out of a damaged snapshot, and losing the file
all leave it intact. A caller that stores a namespace against a tenant can therefore
keep it across all of those. Only losing both copies loses the mark, which in
practice means losing the state directory. Issuing into a stored number then fails
with `namespace_not_allocated` until the allocator passes it again, and the allocator
can repeat numbers it handed out before. A caller should treat that error as a relay
that lost its state, and enforce uniqueness on its side.

`admin status` lists `key_namespaces` under `capabilities` on a relay that does all
of this, and the SDK's `Admin::supports_key_namespaces` reads it. An older relay
reports no capabilities and refuses both requests as `request_decode_failed`
without side effects.

Keys issued without a namespace are stored exactly as before. Rolling a relay back
to a version without namespaces keeps its state readable, but that version ignores a
key's namespace, so such a key lands in the namespace of its own key ID: isolated,
and no longer with its peers. Its first compaction, within five minutes, writes the
state back without namespaces, so upgrading again after that does not restore them:
those keys must be reissued.

### Expiry, revocation, and garbage collection

A four-level hierarchical timing wheel owns the strong `Arc` for every active
temporary lease. Foreground authentication state contains only `Weak`
references. Expiry or explicit revocation cancels the lease, immediately
causing authenticated control and data tasks to drop their TCP streams.
Tombstones remain briefly for stable diagnostics, then become reusable slots.

```bash
pb-mapper admin --server relay.example.com:7666 key revoke 4294967296
pb-mapper admin --server relay.example.com:7666 key gc
```

### Root rotation and state reset

Root rotation writes an empty snapshot encrypted with the new key, preserves
the bounded audit history, persists `admin.key`, and then switches the key and
administrator lease as one state transition. It is a global invalidate: every
temporary credential stops authenticating, including unexpired keys in other
namespaces, and live connections using those keys are cancelled. A later
first flight that still decrypts under the previous root returns
`temporary_key_rotated` using that previous session, so the client can read
the structured error. A first flight that cannot decrypt — a mistyped,
foreign, or corrupted credential — fails as `protocol_v2_decrypt_failed`
without an encrypted error frame, because the relay cannot derive a session
the presenter can open. `temporary_key_invalid` is the in-process result when
presented material does not match after derivation. The CLI
stages the candidate key before the request and verifies the new key with an
authenticated status call. When `--key-file` is omitted, the recovery copy is
written below `$XDG_CONFIG_HOME/pb-mapper` (or `$HOME/.config/pb-mapper`, or,
on Windows without `HOME`, `%USERPROFILE%\.config\pb-mapper`) rather than
requiring local `/var/lib` access. With none of these set, or only relative
values, the command refuses before contacting the relay and asks for
`--key-file`.

An explicit auth-state reset also invalidates all temporary credentials. It
rotates the server instance ID so credentials from a corrupted or lost slot
table cannot become valid again if a key ID is later reused. That reuse is real: a
reset out of a damaged snapshot cannot know the old generations and starts them over.
`key show`, `key reveal`, `key renew` and `key revoke` act on whichever key holds the
ID now, so anything that stored a key ID should compare `server_instance_id` from
`admin status` first and treat a change as the old key being gone.

## Namespace authorization

Temporary credentials may perform `register`, `connect`, and `status` only in
their own namespace, whether that is one they were issued into or the one their
key ID names. They cannot issue keys, reveal credentials, inspect other
namespaces, alter protocol policy, reset auth state, or rotate the root key.

The administrator defaults to namespace `0`. It may inspect or connect to a
temporary namespace with `--namespace <namespace>`. Registering into another
namespace additionally requires `--force` to avoid accidental ownership
confusion.

Temporary-key service names are 1-128 ASCII bytes from
`[A-Za-z0-9._:-]`. The relay enforces per-namespace caps for services,
registration connections, active streams, and new-stream rate.

| Approach | Memory and lookup | Revocation | Namespace isolation | Wire cost |
| --- | --- | --- | --- | --- |
| Stateless signed token | Minimal server state | Requires a deny list | Token claim based | One request |
| Stateful hash map | Proportional allocations and hashing | Direct | Direct | One request |
| Fixed slots plus derived secrets | Fixed hot memory and O(1) lookup | Direct slot cancellation | Key ID, or an allocated namespace | One request |

The fixed-slot design deliberately accepts bounded server state to make early
revocation and hard connection closure deterministic.

Revocation is enforced where a key would start something new: first-flight
authentication, which covers `register`, subscribe and stream connections over TCP
and QUIC, and direct coordination. A relayed stream closes when either end's key
dies. Direct setups differ because the commit happens between the endpoints. Once a
key is revoked the relay stops offering and attaching setups for it and cancels the
ones its consumer had in flight. A grant the endpoints already hold stays good for
that one session until its setup deadline, at most 8 seconds, and authorizes nothing
after that. An established direct session belongs to its endpoints and survives
revocation; stopping the owning endpoint closes it.

## Persistence and safe mode

The Linux system-service state directory is `/var/lib/pb-mapper/auth`.
Unprivileged Linux, macOS, and Windows desktop binaries default to a
user-writable application directory instead of `/var/lib`:

| File | Purpose |
| --- | --- |
| `admin.key` | Root credential, mode `0600` |
| `admin.key.next` | Staged root key for an in-flight rotation |
| `server-instance-id` | 16-byte persistent derivation identity |
| `server-instance-id.next` | Staged instance id for an in-flight reset |
| `namespace-allocator` | The last namespace handed out, as decimal text. Not secret, and not replaced by reset or rotation. The encrypted state holds a second copy |
| `auth.snapshot` | AES-256-GCM encrypted compact slot state |
| `auth.wal` | Length-prefixed, individually encrypted mutations and audit records |

The directory is mode `0700`. Mutating operations acknowledge only after the
WAL record is synced. Every five minutes, if anything the snapshot carries has
changed since the last compaction (a WAL append, a key's expiry or removal, an
administrator replay claim leaving its window) or the relay has started since,
the actor compacts state with an atomic snapshot replacement and WAL
truncation; an idle store writes nothing. The snapshot carries the bounded
audit history and active administrator replay claims, so compaction does not
discard either security record. The actor runs each command and each
compaction on the async runtime's blocking pool, one at a time and in the
order they came, and a start does its file work there too, so their writes and
syncs hold up no other task on the relay's runtime.

The Flutter server uses its application config directory's `auth/` child and
does not report itself running until both the TCP listener and authentication
state have initialized successfully. This keeps desktop/mobile starts writable
without pretending that a failed `/var/lib` initialization succeeded.

Invalid authentication-state headers, failed integrity checks, truncated WAL
records, schema mismatch, and failed compaction place temporary authentication
in safe mode. Administrator authentication stays available for inspection and
explicit reset; temporary authentication fails closed. Outside Windows, a WAL
append that cannot set `auth.wal`'s mode to `0600` writes nothing and is
refused with `temporary_key_store_unavailable`, without safe mode. A damaged
`namespace-allocator` is narrower: allocating and issuing into a namespace fail with
`namespace_allocator_unavailable`, while existing keys and ordinary issuance keep
working. Remove the file to clear it, which tells the relay to continue from the
encrypted state's copy. If the relay is also in safe mode, that copy is gone too:
restore the file from a backup rather than removing it, or numbers can repeat.

## Administration and output contracts

```bash
pb-mapper admin --server relay.example.com:7666 status
pb-mapper admin --server relay.example.com:7666 key list --page-size 100
pb-mapper admin --server relay.example.com:7666 key show 4294967296
pb-mapper admin --server relay.example.com:7666 key reveal 4294967296
pb-mapper admin --server relay.example.com:7666 service list --namespace 4294967296
pb-mapper admin --server relay.example.com:7666 connection list --all
pb-mapper admin --server relay.example.com:7666 connection retire echo --all
pb-mapper admin --server relay.example.com:7666 legacy-protocol set deny
pb-mapper admin --server relay.example.com:7666 auth-state reset --confirm
pb-mapper admin --server relay.example.com:7666 root-key rotate
```

`--output human|json|ndjson` controls rendering. Pages default to 100 and are
capped at 1000. `--all` follows every page while preserving the selected output
format. NDJSON is the streaming choice for large inventories; JSON emits one
combined document and human output emits one combined table.

Stable structured errors contain `code`, `message`, `retryable`, and
`server_time`. Authentication failure logs include stage, key ID, peer, and
reason but never credential material. Repeated failures are emitted five times
per minute per `(peer IP, key ID, reason)`, followed by a suppression summary.

## Migration and compatibility

New clients always emit protocol v2. A v0.4 server defaults to accepting legacy
framing so older clients can be upgraded without an outage. Operators can view
legacy connection counters, upgrade all clients, and then set the policy to
`deny`. Upgrade the relay before any client because v0.3 relays do not understand
the v2 first-frame magic. An explicitly configured `PB_MAPPER_LEGACY_PROTOCOL`
is trimmed and must be `allow` or `deny`; malformed values fail closed to `deny`.

Fresh servers generate a random administrator key. Both the relay and install
scripts preserve an existing `/var/lib/pb-mapper-server/msg_header_key` by
copying it to the new `admin.key` path when no new key or environment credential
is configured. `--use-machine-msg-header-key` remains available only as an
explicit legacy compatibility option.

Docker deployments must persist `/var/lib/pb-mapper/auth`; otherwise a recreated
container generates a different root key and cannot decrypt previous auth
state.

## Operations playbook

### Temporary credential rejected after renewal

1. Run `pb-mapper admin status` and confirm `safe_mode=false`.
2. Run `key show <id>` and verify the key is `active` and its absolute expiry.
3. Check structured logs for `temporary_key_generation_mismatch`,
   `temporary_key_expired`, or `protocol_v2_decrypt_failed`.
4. If the credential text was lost or copied incorrectly, run `key reveal <id>`
   and replace the endpoint configuration. Renewal does not change the value.

### Relay starts in safe mode

1. Preserve the entire auth directory for diagnosis.
2. Confirm `admin.key`, `server-instance-id`, `namespace-allocator`, snapshot, and
   WAL belong to the same server instance and were not partially restored.
3. Use `pb-mapper admin status`; administrator access remains available.
4. If recovery is impossible, run `auth-state reset --confirm`, then issue new
   temporary credentials. Reset rotates the server instance ID and closes old
   workloads.

### Legacy clients stop connecting

1. Check `admin status` for the current legacy policy and active legacy count.
2. If policy is `deny`, upgrade the client or temporarily set it to `allow`.
3. New clients should log protocol `V2`; a continuing legacy count identifies
   an old binary or integration that still needs replacement.

## Code index

- Credential format and process configuration:
  `crates/pb-mapper-core/src/checksum.rs` and
  `crates/pb-mapper-core/src/checksum/`
- Shared model: `crates/pb-mapper-auth/src/lib.rs` (constants and the module
  map), `types.rs`, `lease.rs`, `state.rs`, and `codes.rs` for every failure
  code
- Lifecycle actor: `crates/pb-mapper-auth/src/actor/`
- Persistence: `crates/pb-mapper-auth/src/persistence/`
- Runtime facade, lease schedule and timing wheel:
  `crates/pb-mapper-auth/src/runtime.rs`, `leases.rs` and
  `crates/pb-mapper-timing-wheel/`
- V2 session facade plus frame, limiter, and replay modules:
  `crates/pb-mapper-protocol/src/secure.rs` and
  `crates/pb-mapper-protocol/src/secure/`
- Relay state, runtime loop, and connection dispatch:
  `crates/pb-mapper-server/src/routing.rs`, `runtime/`, and `connection.rs`
- Administrator request execution: `crates/pb-mapper-server/src/admin.rs`
- Unified CLI, the relay's authentication flags, and administrator command
  module: `crates/pb-mapper-cli/src/bin/pb-mapper.rs`,
  `crates/pb-mapper-cli/src/bin/pb-mapper/server.rs` and
  `crates/pb-mapper-cli/src/bin/pb-mapper/admin.rs`

## Summary

Version 0.4 retains pb-mapper's one-port, long-lived-control-connection model
while separating root administration from scoped workload access. Temporary
keys are renewable but revocable, namespace collisions are eliminated, and
authentication remains part of the first request. The explicit operational
boundary is unchanged: protocol v2 is symmetric pre-shared-key security, while
TLS remains the layer for certificate-based endpoint identity.
