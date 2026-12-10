package com.pb_mapper.ui

/**
 * The natives of `pb-mapper-phone-probe`: a viewer and an agent against this phone,
 * played inside the app, for the emulator job's end-to-end test
 * (`PhoneEndToEndTest`). Only in the app's debug build, and only a library
 * built with `--features phone-probe` has them: calling one of another
 * library throws `UnsatisfiedLinkError`, which the test takes as its cue to
 * skip.
 *
 * In the app's own source set, not the test's: Android gives a native
 * library to one class loader, and the app's loaded it.
 */
object PhoneProbe {
    init {
        System.loadLibrary("pb_mapper_ffi")
    }

    /**
     * A relay, this phone's desktop host on the screen share already
     * started, a viewer that watches as H.264, takes control and taps, and
     * one that is sent JPEG stills: `{"ok": …}` with what they saw, or
     * `{"error": "…"}`. Blocks for the session. With `"stay": true` the
     * controlling viewer stays until [leave], whatever it has seen.
     */
    @JvmStatic external fun session(request: String): String

    /**
     * The controlling viewer of the session that stays leaves now. Called
     * once the phone has played what that viewer sent: nothing a controller
     * asked for plays after it left.
     */
    @JvmStatic external fun leave()

    /**
     * One call of an agent's on this phone's computer-use backend ([op] is
     * `info`, `screenshot`, `input`, `windows`, `ui_tree` or `ui_act`, and
     * [request] its request as the wire carries it): `{"ok": …}` or
     * `{"error": {"kind", "message"}}`.
     */
    @JvmStatic external fun computer(op: String, request: String): String

    /** The picture the last still or screenshot was; null for none. */
    @JvmStatic external fun picture(): ByteArray?
}
