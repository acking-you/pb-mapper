# Android host acceptance

An Android phone shares its screen from the app (`pb-mapper-desktop-host`
with its Android platform, `pb-mapper-desktop-android`; the app's
`ScreenShareService`) and serves agents through pb-mapper's accessibility
service (`pb-mapper-computer-android`, `PhoneAccessibilityService`).
**None of it has run on a phone**: no device
was at hand where it was written. What is verified is the Rust side in unit
tests on every OS, with the phone's services played by threads (one whole
session over a real relay included); the Android build of the FFI and the
crates under it in CI's clippy, with the Kotlin side's JVM unit tests
(`android-check`); and, on an Android 14 emulator in CI
(`android-emulator`), the app's instrumented tests: the GL and the encoder
(`ScreenPipelineTest`), and a viewer and an agent played inside the app
against the emulator's shared screen (`PhoneEndToEndTest`, with Android's
consent given by an app-op and the accessibility service turned on over the
shell). The emulator's encoder and GPU are software and its Android is
Google's own, so every row below is still to be run on phones: nothing
about a hardware encoder, a vendor's Android, another Android version,
Android's own dialogs, restricted settings or battery restrictions has been
seen to work.

Run it on real phones, one for each Android version below where what the
app meets differs: 11, 13, 14, 15 and 16. An emulator may stand in for a row
that needs no hardware encoder and no secure window; the record then says
so. Use a test relay with a dedicated, expiring credential, a phone whose
owner agrees to it being controlled, and test accounts only. Nothing here
needs root.

## Prepare

Build the FFI for the phone's ABI before Flutter, then the app, from the
repository root
([prerequisites](../../docs/ui-updates.md#local-android-build-and-recovery)):

```sh
cargo ndk -o ui/native/android -t arm64-v8a build -p pb-mapper-ffi --release
cd ui && flutter build apk --release --split-per-abi --target-platform android-arm64
```

Install `build/app/outputs/flutter-apk/app-arm64-v8a-release.apk` on the
phone. Android 13 and later restrict the accessibility settings of an app
installed outside a store, and which installers count is part of what the
restricted-settings row records: install it once from the phone itself (a
browser download or a file manager) and note how it was installed.

The viewer is the app of the same build on a second device (a computer, or
another phone) on the same relay and namespace. Agents need a computer with
`pb-mapper-computer` of the same build, or the app there with **AI agents**,
which opens from the round button at the end of the Remote desktop page's
title bar (see [computer use](../../docs/computer-use.zh-CN.md)).

On the phone, sharing and agents open the same way: on the Remote page, the
round button at the end of the title bar, then **Share this phone** (the
card for **This phone**) or **AI agents**.

Record for each run: the phone's model, Android version and security patch,
the build (commit), the ABI, how the APK was installed, the viewer's device
and OS, the path (LAN, direct or relay) and the start and end times. The
host logs the encoder it opened as `android_capture_opened` (target
`pb_mapper_desktop::session`: the encoder's name, whether it is hardware,
the encoded and display sizes), in the app's Logs page; the Kotlin side logs
its failures under the tag `PbMapperPhone` (`adb logcat -s PbMapperPhone`).
Keep invitations, credentials and screenshots of private content out of the
record.

## Acceptance matrix

Mark each row `PASS`, `FAIL` or `NOT RUN` for each Android version, with the
evidence. Only the person holding the phone answers Android's dialogs and
types a PIN; automation never does.

| Case | Action | Required observation |
| --- | --- | --- |
| Consent | On the phone, Remote → the round button → **Share this phone**, with control chosen: share. Decline Android's dialog once, then share again and agree. | Declined: the card says the screen was not shared, no notification shows, the relay lists nothing. Agreed: the share's notification (with **Stop sharing**) shows, the card shows the invitation and its QR code, and the relay lists `desktop:android-<8 hex>`. On Android 14 and later the dialog offers the whole screen only. |
| Consent each time | Stop sharing in the app; share again; then force-stop the app, open it and share again. | Android asks every time; nothing starts by itself after the restart. The invitation is the same each time. |
| Files and messages | Send a binary file with a nonstandard extension and a second file together from the phone. Reply to a message. On Android save an incoming file with a Unicode name twice to the same folder. Cancel another save. | The other end receives the reply and both original names and byte contents. Download works without a third-party share target. Both saved copies match the original SHA-256. Cancel leaves no new item. |
| Clipboard with another app open | Allow control, start Files & messages and enable automatic clipboard sync on both ends. Leave a text editor focused on the phone. Copy a test phrase on the computer and paste on the phone. Copy a different test value with leading zeros on the phone and tap **Send clipboard** in the sharing notification. Repeat with the **Send to pb-mapper** Quick Settings tile (labelled **pb-mapper** on newer versions). End sharing. | The phone receives without bringing up the main app. An explicit tap sends the exact text once and returns to the editor with the same keyboard. The action disappears and the tile cannot send after sharing ends. |
| Stop from the notification | While a viewer watches, tap **Stop sharing** in the notification. | The notification and Android's indicator go, the host stops, the viewer says sharing stopped and does not reconnect, and the card can share again. |
| Stop from Android's indicator | Where the Android version shows a status-bar indicator for a screen share, stop it there while a viewer watches. | As the row above. |
| A host that does not start | Point the app at an unreachable relay and share. | The start fails on the card; the notification and Android's indicator go within 30 s at the latest (`CLAIM_WAIT`), and nothing stays captured. |
| Notifications refused | On Android 13 and later, refuse the app's notification permission, then share. | Record whether the share starts and what Android shows that the screen is shared; the app's own Stop still stops it. |
| H.264 | On the viewer, **Display → Codec → H.264**; connect; scroll a long list on the phone, open and close apps. | A live picture; the quality panel says H.264 and the size; the log names the encoder and `hardware=true` where the phone has one. No stall, no reconnect. Record the frame rate the panel shows and the encoder. |
| H.265 | Codec **Auto** on a viewer that decodes H.265. | H.265 where the opened encoder is hardware H.265; H.264 on a phone without one. Never a software H.265 encoder. |
| Resolution | On the viewer choose 720p, then the native size. | Each reconnect opens an encoder at a size fitted inside the choice, sides even (the log). Record each size. Where an encoder refuses a size it listed, the next is fitted inside 1920, then 1280. |
| A lower frame rate | While something moves on the phone (a video, a long scroll), set the viewer's maximum frame rate to 30, then back to 60. | The picture stays sharp at each rate. Record the bitrate the quality panel shows at 30 and at 60: the encoder is told the frame-rate limit once, when it opens, and whether it then spends its bitrate by that or by the pictures' times is not known for any phone. A bitrate at 30 near half the one at 60, with a softer picture, is a finding. |
| Rotation | In an app that rotates, turn the phone to landscape and back while watched. | The picture starts again at the new shape, upright; taps land where aimed after each turn. |
| A still screen | Leave the phone on an unchanging screen for a minute while watched, then change one thing on it (a toggle). | The picture stays live (no delayed chip, no reconnect), and the change shows at once: the liveness repeat and the kept-back unit's repeat. |
| Pause and resume | On the viewer, **Back**; wait past the phone's screen timeout; **Back to picture**. | The phone's screen stays on while paused, as for the whole share; on resume the picture returns from a keyframe. |
| Screen kept on | Share and leave the phone untouched for longer than its screen timeout, with nobody watching; then with a viewer that is sent video; then with an agent reaching it through the remote desktop (pictures, no video); then stop sharing. Once with pb-mapper in front, once behind another app, each with the accessibility service on and off. | The screen stays on for the whole share in every case, and the share does not end. Record what held it where only one could: behind another app with the accessibility service off, the wake lock alone. After sharing stops the screen sleeps on its own timeout. |
| Screen off when a viewer arrives | Share; turn the screen off with the power button; wait a minute; connect a viewer. | Android 11 to 14: the screen lights, and the picture shows the lock screen if the phone locked; control works there as on any screen. Android 15 and later: record whether Android ended the share when the phone locked; if it did, the host stopped, the viewer was told, the phone shows the notification **Screen sharing ended**, which opens the app, and the card can share again. |
| Screen off, Android 15 and later | The same with the accessibility service on; then with it off (view only); then with it off and the app allowed under Settings → Apps → Special app access → Turn screen on. | With the service on, or the special access given, the screen lights (record which: the wake lock or the activity that turns the screen on). With neither, the screen stays dark, the viewer is shown black instead of an error, and the picture comes when the owner lights the screen. Record whether an OEM's own background-start restriction stops the activity. |
| A tap on a dark screen | With control, the screen off and the phone not locked, an app's icon under the pointer: click once. Again with a text field under the pointer: click it and type at once. From an agent, the same click. | The screen lights and the click opens the app: it is not lost to the transparent activity that lit the screen (Android 15 and later light it no other way). The text goes into the field. The agent's click is done, or is refused as `failed` if the screen stayed dark, never reported done on a dark screen. Nothing is left pressed. |
| Double tap and scroll, events | In an app that shows touch events (the developer option Pointer location will do): a double click, then a long wheel scroll. | Each tap ends in an up, never a cancel; the scroll's finger lifts before it lands again, and nothing reads as cancelled. |
| Swiped away | While a viewer watches, open Recents and swipe pb-mapper away; open it again and share. | Sharing stops at the swipe (the notification and Android's indicator go, the viewer is told); after opening the app the card says not sharing, and sharing again works with a fresh consent. |
| Agents after a swipe | With **Let agents use this phone** on, swipe pb-mapper away from Recents, then open it. | The agents' card shows the host still running under the same invitation; turning it off stops it (an agent's next call fails). |
| Revoke | With the screen shared and agents allowed, note both invitations; **More → Revoke invitation and stop sharing**; share again and look at both. | The host stops, and the viewer is told access was withdrawn. Both new invitations differ from the old ones; the old `pbd1.` and `pbc1.` no longer connect; the app's data need not be cleared. |
| A secure window | Open an app that blocks screenshots (a window marked `FLAG_SECURE`) while watched and controlled. | That window is black in the picture; taps on it still work; the session goes on. |
| Tap and double tap | Click an app icon, a button, a link; double-click where an app tells a double tap apart (zoom in a map or a browser page). | Each click is one tap where aimed; a double click is a double tap. |
| Long press | Hold the left button on a home-screen icon for a second. | The icon's menu opens. |
| Drag | Drag a home-screen icon; draw a curve in a drawing app; move a slider. | The finger follows the path with no jumps and keeps the stroke's shape; the slider follows. |
| Scroll | Wheel notches up and down a long list; a touchpad's two-finger scroll; a fast touchpad swipe; a scroll with the pointer near each edge. | Each notch moves the list about the same distance, the way the wheel turned; the list does not fling after the host's finger lifts, while the viewer's own fling goes on as scrolling and stops; no scroll opens the notification shade or goes Back or Home from an edge. |
| A touch on the phone | While the viewer drags, touch the phone's screen. | Android cancels the stroke; the viewer's next press works normally, with no finger left down. |
| Navigation | From the viewer: **Shortcuts → Back, Home, Recent apps, Notifications**; a right click; a middle click; Esc; Meta+H; Meta+Enter; Alt+Tab; Meta+Tab; Meta+N; Meta+Backspace. | Each does its system action once (right click and Esc Back, middle click Home); the release does nothing more. |
| Lock | **Shortcuts → Lock phone**, where offered. | The phone locks. Record what the viewer then sees on this Android version. |
| Text and keys, Android 13 and later | Tap a text field; type with the viewer's keyboard, including through its own input method in Chinese; Backspace, Delete, Enter, the arrows, Ctrl+A, Ctrl+C and Ctrl+V. | The text arrives as committed; the viewer's input method composes; the keys act as a hardware keyboard's in that field. |
| Text and keys, Android 11 | The same. | Text arrives at the caret (the field's whole text is replaced); Backspace and Delete remove one character (an emoji at once); Enter is the field's action; the other keys do nothing, and the session goes on. |
| Service off | While a viewer controls, turn **pb-mapper remote control** off in Settings → Accessibility; send a click; turn it on again; ask for control again. | The viewer keeps watching; the click ends control, naming the accessibility service; the card shows the way to turn it on; control works again once it is on. |
| Restricted settings | Android 13 and later, the APK installed from the phone: from the card, **Open Accessibility**; then **App info**, its menu, **Allow restricted settings**; then turn the service on. | Before: Android refuses to turn the service on. After: it turns on, and the card's notice goes when the app comes back. Record how the APK was installed. |
| Held input at the end | Hold the left button mid-drag, then in turn: disconnect, **Make view-only** on the phone, **Stop sharing**. | Each time the finger lifts at once; nothing is replayed later. |
| Battery optimisation | With the app restricted in the background (Android's default), share and let the phone sleep ten minutes with its screen off, then connect. Allow background use from the card's hint and repeat. | Record whether the viewer reached the phone in each case. |
| Agents alone | Remote → the round button → **AI agents** → **Let agents use this phone**, the screen not shared. On a computer add the phone's `pbc1.` invitation; take a screenshot, read the UI tree, click an element by id, type into a field, press `back` and `home`, scroll, launch an app. | Each works natively; the screenshot comes from the accessibility service. With the phone locked, touches, keys and typing are refused as `secure_desktop` and nothing is typed for it. |
| Agents beside the screen share | Now share the screen with control. Check the agents' invitation; from the computer, `pb-mapper-computer status` and a screenshot `--via desktop`; turn the accessibility service off and take a native screenshot; open a secure window and take one. | While the screen is shared with control the invitation carries the `pbd1.`; status shows both paths; the desktop screenshot is a JPEG from the share; with the service off the native screenshot falls back to the screen share as a JPEG; a secure window is refused as `secure_desktop` either way. Stopping the share leaves the agents' host running alone. |
| One finger in one request | From an agent, a drag (a button pressed, moved and released in one request); then a request that presses and never releases. | The drag is one finger from start to end; the press alone is refused and changes nothing. |
| The same identity | Note both invitations; force-stop the app and open it; share again and allow agents again; then update the app over itself with a newer build. | Both invitations are unchanged; a remembered viewer connects without **Host identity changed**; the agent's saved invitation still works. |
| A viewer's invitation is not an agent's | Share the screen **view only**, with agents allowed. On a computer give `pb-mapper-computer` the screen's `pbd1.` as the computer: `status`, a screenshot, a click. | The native path is refused, since the agents' host answers under another certificate; the screenshot comes over the remote desktop, and the click is refused, the share being view-only. The phone's own `pbc1.` works natively. |

## Where Android versions differ

| Android | What the app meets | Rows that show it |
| --- | --- | --- |
| 11 (API 30) | The lowest that hosts (`MIN_SDK`): the first whose accessibility service takes screenshots. No accessibility input method: text replaces a field's whole text and only Enter, Backspace and Delete work as keys; arrows need 13. No notification permission. | Text and keys, Android 11; Agents alone |
| 13 (API 33) | Restricted settings for an app installed outside a store; the notification permission; the accessibility input method (`FLAG_INPUT_METHOD_EDITOR`), so text is committed and keys are key events. | Restricted settings; Notifications refused; Text and keys, Android 13 and later |
| 14 (API 34) | A consent serves one share, so Android asks each time; it makes one virtual display, which the app resizes rather than making another; its callback must be registered before that display is made; the app asks the dialog for the whole screen. | Consent; Consent each time; Resolution; Rotation; Pause and resume |
| 15 (API 35) | Android may end a screen share when the phone locks; the host must then stop cleanly. A wake lock no longer lights the screen for an ordinary app: the activity that turns the screen on does, while the accessibility service is bound. | Screen off when a viewer arrives; Screen off, Android 15 and later; A tap on a dark screen; Lock |
| 16 (API 36) | The newest: the whole matrix. | Every row |

## After a run

Stop sharing, turn **Let agents use this phone** off, turn the accessibility
service off, and revoke the test credential on the relay. Keep each row's
result with the build and the phone's version; a row not run stays
`NOT RUN`, and unit tests or a run on another Android version cannot stand
in for it. Record what each failure showed (the viewer's state, the card,
the log lines), not only that it failed.
