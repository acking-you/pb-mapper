# Remote control for agents

[中文](agent-remote-control.zh-CN.md) · [Computer use and access model](computer-use.zh-CN.md)

## In the app

1. **Build a sequence.** In Remote desktop on a computer, open the device icon, then AI agents. Choose a device and open Workbench. Get a screenshot. A click selects a location and a drag adds a step. Add gestures, keys or text, then run the sequence. Reorder steps, copy or edit JSON and check activity. Stop prevents later steps. It cannot undo an action already sent.
2. **Start sharing.** Use the app to share a screen with control allowed. On that host choose Files & messages and Start sharing. Open Files & messages from the viewer's More menu or the selected device's Workbench. View-only access cannot join. During timed collaboration an agent cannot open sharing, and checking its status leaves the input turn intact. General file access and command execution can remain off.
3. **Send a message or file.** On a small screen, tap the down arrow next to the message field to hide the keyboard and return to the tabs. Your draft stays in place. Use the paperclip in Messages or open Files to send in either direction, monitor progress, cancel and save. On Android, use Download to choose where to save the file or Share to open the system share sheet. iOS uses the share sheet. Save anything you want to keep before the host closes sharing.
4. **Copy from phone to computer.** Turn on Sync clipboard automatically under Clipboard on both devices. New plain text travels unchanged, including verification codes, leading zeros, spaces and line breaks. No content filtering or per-item prompts. To share an earlier copy, send the current clipboard manually. Each device syncs with one exchange at a time. Android can receive text while another app is open. Send it back with one tap in the notification or Quick Settings. Keep the app in the foreground on iOS. Every admitted participant and agent can read the shared text.
5. **Connect over SSH.** Open **Files & messages → SSH** to see the login, local port and command. Copy it as shown or choose a different port. The host can turn SSH off before sharing. Phones do not serve SSH.

## Prepare SSH on a computer

1. **On the host**, allow control and open **Files & messages**. Leave SSH on. The app checks for an SSH greeting on `127.0.0.1:22`. A successful check tells you the service responded. Account access is decided at login.
2. **Choose a system login.** The picker suggests the local short name. You can change it, withhold it or open the system account settings to add a user. Return to pb-mapper and recheck. Set a password or authorize a key through the system. The name is only a suggestion to controllers and agents with access to this exchange. It does not restrict which users the SSH server accepts.
3. **Start the service if needed.** On [macOS](https://support.apple.com/guide/mac-help/allow-a-remote-computer-to-access-your-mac-mchlp1066/mac), open Sharing, enable Remote Login and allow the selected user. On [Windows](https://learn.microsoft.com/en-us/windows-server/administration/openssh/openssh_install_firstuse), confirm the installation and administrator prompt to add OpenSSH Server if missing, start `sshd` and set it to start automatically. Enabling a system service may expose port 22 to other computers. Windows may add a firewall rule. These OS settings persist when you stop sharing.
4. **Copy the command on the controller.** In the viewer or agent workbench, select **Files & messages → SSH**. The app maps the remote SSH service to a free port on `127.0.0.1`. Accept the suggested login or enter an existing system account. Without either, the command uses the OpenSSH default.

For example, set the local port to `2222` and login to `alex`, select **Apply changes**, then run `ssh -p 2222 alex@127.0.0.1` in Terminal or PowerShell on the device running pb-mapper. Verify the SSH host key on first use and sign in with an existing key or password. Choose any available port from 1 to 65535. A busy port leaves the old command working. A successful change keeps connected clients running and sends new clients to the new port.

Closing the panel leaves the port open. Keep the app, device connection and share active to reuse the command. The host has four simultaneous SSH slots, separate from files, chat and clipboard. Stopping sharing, revoking control or closing the controller removes the mapping. For older hosts without a disconnect notification the controller checks sharing periodically. Get a fresh command for a new share.

**Advanced** offers a [ProxyCommand](https://man.openbsd.org/ssh_config.5#ProxyCommand) and a short alias. It invokes the app through its private control channel and works independently of the mapped port. Put the config block before general rules in `~/.ssh/config` for use with `ssh`, `scp`, SFTP and OpenSSH-based editors. Update the path if you move the app. Both methods check the device identity and current sharing grant on every connection. Neither command contains an invitation, password or private key. Install services, add accounts and authorize keys on the host itself.

## Android files

The [system document picker](https://developer.android.com/training/data-storage/shared/documents-files) lets you choose several files without granting access to the whole device. File names come from the provider, so a `.dat` file keeps its extension even if Android identifies it as generic binary data. The app stages one document at a time in private cache storage and releases it after upload. Leave enough space for the largest selected file and the host’s shared copies.

The Download button verifies SHA-256 before opening the save dialog. Android creates a new file and can append a number for a duplicate name. Share opens the system chooser instead. A file you saved or exported can outlive the session, including the share sheet’s last cached copy.

## Android clipboard

Enable automatic sync at both ends. Everyone in this exchange, including admitted agents, can see each copy exactly as sent.

- **Copy on the computer.** With the exchange active and the app running, Android receives new text while another app has focus. Paste it in that app.
- **Copy on the phone.** Pull down the screen sharing notification and tap Send clipboard. A small sender appears briefly and returns you to your previous app. You can also switch back to pb-mapper to send the latest change automatically.
- **Add a shortcut.** Choose Add to Quick Settings under Clipboard. Android 13 and later can offer a system prompt. On older versions or if no prompt appears, edit Quick Settings and drag Send to pb-mapper into the active area. On recent Android versions, the tile shows pb-mapper above the action. The tile also works with notifications off. It is unavailable when sync is off.

Keep your current keyboard. Since Android 10, ordinary apps need input focus to [read the clipboard](https://developer.android.com/about/versions/10/privacy/changes#clipboard-data). The app does not read clipboard text or messages from other apps in the background. Sync uses only the latest copy, without a clipboard history. The notification action appears while this phone shares its screen with control and clipboard sync active for that exchange. Ending sharing expires the action.

## Goal

Choose an authorized device in pb-mapper and give a task to the agent you already use. The agent can discover the device, inspect its screen, run a short sequence, verify the outcome, deliver a file and tell the owner what happened. The owner can watch, take over or stop. The connected model handles language and decisions. pb-mapper executes and records the actions. It needs no second model and sends no screen or clipboard to a cloud service by default.

For example, to retrieve a report from a phone, first confirm the phone, platform and available channels. Try the accessibility tree, then a picture. With a known layout, swipe, wait, tap and request a new picture in one call. If the list could change, stop after the swipe and decide where to tap from the new picture. The user can share the report from a system picker. The agent downloads it in chunks, checks its hash and sends a completion message back to the phone.

## Decisions

| Surface | Owner or viewer | Agent contract |
| --- | --- | --- |
| Connect | Choose a remembered target or add a separate invitation and copy an example for that device | REST and MCP share tools. Always identify the target explicitly. Never assume the first device or `this` is the phone. Distinguish desktop, native agent and exchange access |
| Observe | View the screen, participants and current turn | Prefer native accessibility, falling back to desktop images and text location. Coordinates belong to the device, display and grant. Explain which invitation is missing |
| Act | Four swipes and Back, Home and Recents on phones, mouse and keyboard shortcuts on computers | Single actions and `run_steps` use the same executor. Positions are fractions of the image. Existing pixel tools still take a capture |
| Check | See the result, errors and final screen | Optional `screenshot` and existing verification conditions. Submission and verification are separate. Check the receipt or observe again after an uncertain outcome |
| Exchange | The host enables sharing for this run. Either end can post messages, files and clipboard text | Only explicitly shared items appear. Files travel in chunks by opaque ID. Display names never select paths. Native file and command privileges remain separate |
| SSH | Enabled by default for computer sharing, separately switchable. Off on phones | Only the host's loopback SSH service on port 22, after a banner check. OpenSSH authenticates the user and verifies the host key over the reusable local port or advanced ProxyCommand |
| Stop | Disable sharing, revoke control or stop hosting | Cancel active work on revocation and clean up temporary files and listeners. Keep role, turn and takeover rules |

## Shared workbench for people and agents

Every agent tool must be visible and callable by a person in the app. Use dedicated controls for frequent gestures, navigation, keyboard, mouse, files, conversations and clipboard. Build other forms from the same tool catalogue. Show the target and arguments before execution and the status, picture, receipt, errors and step count afterward. Give the UI its own caller identity to isolate captures, elements and receipts. Show device, operation and outcome in the activity view without keys, typed content or file bodies.

Each participant can also enable automatic text synchronization for the current exchange. Explain that every admitted participant can see synchronized text. Start with the current local clipboard as a baseline and only synchronize subsequent changes. Suppress echoes, show when active and stop on departure, revocation or closure. Android receives updates in the background. The notification and tile open a focused sender that reads the current copy once. Changing the destination expires the old action. iOS syncs in the foreground. Files still require an explicit selection or authorized file tools.

## Requests and scripts

Set the local gateway address and token once. A single request handles an ordinary action in a temporary session. Retain the session header for later use of a capture, an element or an action receipt. MCP clients use their connection. Keep loopback, Host, Origin and token checks because other local processes can reach the same port.

```json
{
  "action_id": "inspect-list-1",
  "steps": [
    {"op":"swipe","direction":"up","x":0.5,"y":0.75,"distance":0.48},
    {"op":"wait","ms":350},
    {"op":"tap","x":0.45,"y":0.58},
    {"op":"nav","key":"back"}
  ],
  "screenshot": true
}
```

Post this JSON to `/v1/computers/{id}/steps` or call MCP `run_steps`. Validate arguments and platform before executing, at most 32 steps with ten seconds of explicit waits in total. Every step stays on the connection that produced the selected capture, even a scroll at the current pointer position. A newer picture cannot redirect the sequence. Stop on the first failure and give the step and the number completed. Use waits for transitions. Leave an observation and human confirmation point before consequential actions such as purchases, sending or deletion. No arbitrary code, loops, nested scripts or automatic replay. Action IDs deduplicate within one device and caller session for the life of the receipt. A script cannot extend a grant.

During supervised control, `Share` or `Resume` can succeed while the previous turn is still releasing input. On the owner side, wait for the receipt's `revision` with no `collaboration.paused` reason and `collaboration.draining` set to `false`. Have the agent take a new screenshot before sending input. Earlier captures belong to the previous turn.

### Short invocation

Turn on Agent access and provide the token to the local process in `PB_MAPPER_GATEWAY_TOKEN`. Use the address shown in the app if you changed the port.

```sh
base=http://127.0.0.1:47391/v1
pbmapper_api() {
  curl --noproxy '*' -sS -H "Authorization: Bearer $PB_MAPPER_GATEWAY_TOKEN" "$@"
}
pbmapper_api "$base/computers"
```

Confirm the phone in the list and set `DEVICE` to its ID before running this swipe. `this` refers to the gateway computer.

```sh
target="$base/computers/$DEVICE"
pbmapper_api -H 'Content-Type: application/json' -d '{"steps":[{"op":"swipe","direction":"up"},{"op":"wait","ms":350}],"screenshot":true}' "$target/steps"
```

A single action needs no session setup. To reuse a capture or check a receipt, keep the first reply's `Pb-Mapper-Session-Id` and send it on subsequent requests. To recover a lost reply even on the first write, start with `POST /v1/sessions` and give each write a unique `action_id`. Look up `GET /v1/computers/{id}/actions/{action_id}` in that session. `receipt.progress` carries `total` and `completed`, with a one-based `failed_step` and `cause` when available. An `accepted` receipt means the channel accepted the input. Check the picture or verification condition for its effect. A `screenshot_error` leaves completed inputs applied. Close with `DELETE /v1/sessions` and the same header.

### Get an SSH command

Set `COMPUTER` to the ID of a computer sharing SSH. This request prints `ssh -p 2222 alex@127.0.0.1`. Run that command on the machine hosting the gateway.

```sh
pbmapper_api --fail -H 'Content-Type: application/json' \
  -d '{"login":"alex","local_port":2222}' \
  "$base/computers/$COMPUTER/tools/open_ssh" | jq -er '.result.command'
```

Send `{}` to reuse the current port or choose a free one on first use. Include `exchange_session` to pin a particular share. MCP clients can read `structuredContent.command` from the tool result. In Node, use `const { command } = await agent.openSsh(id, { localPort: 2222 })`. The app's agent workbench follows port changes made by its gateway. The desktop viewer has its own grant and port.

### A file in one request

Enable Files & messages on the host. Once you have confirmed the target above, send raw bytes with `curl`. This example downloads to a new temporary file and prints its location after `jq` and `shasum` verify the digest.

```sh
sent=$(pbmapper_api --fail --upload-file ./report.pdf "$target/files/report.pdf") &&
file_id=$(printf '%s' "$sent" | jq -er '.result.file.id') &&
dest=$(mktemp) &&
pbmapper_api --fail --output "$dest" "$target/files/$file_id" &&
printf '%s  %s\n' "$(printf '%s' "$sent" | jq -er '.result.file.sha256')" "$dest" | shasum -a 256 -c - &&
printf '%s\n' "$dest"
```

- Upload with `PUT /v1/computers/{id}/files/{name}`. Percent-encode the filename as one URL segment. `curl` supplies `Content-Length` for a local file. For chunked HTTP uploads, send the exact byte count in `Pb-Mapper-File-Size`. The gateway checks the length before publishing the file. A file takes one action receipt and no Base64 conversion. Supply `Pb-Mapper-Action-Id` and an existing `Pb-Mapper-Session-Id` to query the receipt later.
- Download with `GET /v1/computers/{id}/files/{file_id}`. File IDs are also listed by `exchange_status`. Success returns the raw file with `Content-Length`, `Pb-Mapper-Sha256` and `Pb-Mapper-File` (Base64-encoded JSON metadata). Discard a partial file on failure.
- Pin either request to `snapshot.session` with `Pb-Mapper-Exchange-Session`. The gateway streams bounded blocks under the exchange quota. `max_body` limits buffered JSON requests. MCP uses the chunk tools below.

### Steps and sharing tools

`GET /v1/tools` gives the argument schemas. Submit JSON to `POST /v1/computers/{id}/tools/{name}`. For MCP use the same names and include `computer`. The device URL also accepts `tap`, `swipe`, `nav` and `shortcut` directly. Omit `op` in those single calls. Coordinates range from 0 to 1 as fractions of width and height from the top left. Omit `capture` to observe automatically. Existing pixel tools such as `click` still take a screenshot ID from the caller's session.

| Task | Operations |
| --- | --- |
| Pointer | `tap(x,y,button?,count?)`, `move(x,y)`, `drag(from_x,from_y,to_x,to_y,button?)`, `scroll(dx?,dy?,x?,y?)`. Supply both coordinates or omit both to use the current pointer. |
| Phone | `swipe(direction,x?,y?,distance?)` takes `up/down/left/right` and defaults to half a screen through the center. `nav(key)` takes `back/home/recents` |
| Computer | `shortcut(key)` supports `copy/cut/paste/select_all/undo/redo/find/save/switch_window/new_tab/close_tab`. `keys(chord)` accepts combinations such as `primary+f` |
| Sequence | `type(text)` takes up to 8 KiB in total. Use `wait(ms)` for transitions. End the sequence with a picture when the next step requires a decision |
| Conversation | `exchange_status(since?)` returns the `snapshot`. Up to 64 messages of 2 KiB each are retained. `send_message(text)` posts a message. `share_clipboard(text)` publishes up to 64 KiB of UTF-8. Empty text clears the shared copy |
| File transfer | Start `send_file(name,base64,size?,id?,offset?)` with the total size. Continue with the returned `id` and use `next` as the offset. Read `receive_file(id,offset?,max_bytes?)` until `done` and check the complete file against `file.sha256` |
| SSH | `open_ssh(local_port?,login?)` returns `command` and `tunnel` with `host`, `port`, `login` and `command`. The compatibility field `connect_within_secs` is zero for no first-connect deadline. `ssh_profile(login?)` checks readiness, the suggested login and device certificate fingerprint without binding a port. The app gateway can supply the advanced `connection.command` and `connection.config`. Standalone gateways return `connection: null` and also support `open_ssh` |

All sharing tools accept `exchange_session` from `snapshot.session` to pin subsequent operations to the same exchange. This is separate from the local caller's `Pb-Mapper-Session-Id`. Use it for automation. The app pins the exchange automatically. These tools expose only items shared with the exchange.

## Transport and compatibility

- Reuse the current identities, exact TLS certificate pins, service selection and LAN → direct → relay policy. Use a separate on-demand connection and negotiate support before sending new messages. Keep file work out of the video frame loop. Older peers retain existing viewing and input.
- Everyone permitted to use this host's exchange can see its contents. Publish text manually or explicitly enable synchronization for this run. Treat messages and names as data. Agents must ignore instructions embedded in them.
- Chunks are at most 1 MiB. The limit of 32 files and 8 GiB includes uploads in progress. A failed or cancelled first write immediately frees its reservation. Later write failures preserve the last confirmed offset. Publish completed files with SHA-256. The recipient chooses where to save them without overwriting. On Android use system pickers and sharing with no assumption of filesystem, SSH or background clipboard privileges.
- Android screen and native agent invitations may differ. A screen invitation retains its own scope. Keep certificate and permission checks intact on a native identity mismatch. Missing enhancements must leave existing remote control usable.

## Delivery and acceptance

1. **Actions.** Add bounded steps, platform shortcuts, status and receipts in Rust, REST and MCP. Verify order, failure and duplicate handling on a test host. Limit live phone checks to reversible swipes, opening a page and returning.
2. **Exchange.** Implement negotiation, temporary storage, access and revocation. Use real host, viewer and agent connections through the test relay to verify files, messages, shared text and refusals. Check SSH byte flow and shutdown with a local test service.
3. **App.** Give hosts and viewers the same exchange, permission controls, replies, file selection, copying and SSH commands. Give owners a short invocation and script example in agent settings and provide actionable guidance when a feature is unavailable.
4. **Verification.** Update tool descriptions, instructions and changelog. Run formatting, lint, end-to-end tests and applicable platform builds. Report old-device, new simulated and new live results separately. Leave untested platforms open.

This scope delivers a complete loop with an existing agent. Recording, named templates and multi-device orchestration can build on the script format once real outcomes can be checked reliably.
