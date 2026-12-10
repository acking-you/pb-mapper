package com.pb_mapper.ui

/**
 * What a controller's input does on the phone; the service in the app, a
 * fake in the JVM tests.
 *
 * Each op comes with `wanted`: whether it is still to be played. An op may
 * wait before it reaches Android (for the screen to light, for the touch
 * before it, for a field's focus), and the controller may lose the phone
 * meanwhile; what was asked before must not play after, so a player asks
 * once more after every wait. A lift is played all the same: it only lets
 * go.
 */
internal interface InputPlayer {
    /**
     * One piece of the finger's stroke: [phase] is a `PhoneNative.TOUCH_*`,
     * [points] holds [count] x, y pairs, and the piece plays over [durationMs].
     */
    fun touch(phase: Int, points: FloatArray, count: Int, durationMs: Long, wanted: () -> Boolean)
    fun global(action: Int, wanted: () -> Boolean)
    fun key(code: Int, meta: Int, down: Boolean, wanted: () -> Boolean)
    fun text(text: String, wanted: () -> Boolean)
}

/**
 * The accessibility service's worker for a controlling viewer: it pulls each
 * op of [session] and has [player] play it, in order, until the session is
 * detached or replaced. Nothing is answered: the injector that queued an op
 * never waits for Android.
 *
 * A thread of its own, apart from computer use's calls: a tree walk or a
 * screenshot may take seconds, and a finger must not wait behind it.
 */
internal class InputWorker(
    private val api: InputApi,
    private val session: Long,
    private val player: InputPlayer,
    /** Hears of an op that was not played; the service logs it. */
    private val onFailure: (Exception) -> Unit = {},
) {
    @Volatile private var running = true
    private val thread = Thread(::run, "pb-mapper-input")

    /** The cut count the op being played was taken under. */
    private var cut = 0L

    /** One for every op: nothing is made per op. */
    private val wanted: () -> Boolean = { api.wanted(session, cut) }

    fun start() = thread.start()

    /** Stops the worker: detaching wakes a pull blocked in Rust at once. */
    fun close() {
        running = false
        if (session != 0L) api.detach(session)
    }

    /** For tests: wait until the thread has ended. */
    internal fun join(timeoutMs: Long) = thread.join(timeoutMs)

    private fun run() {
        if (session == 0L) return
        val points = FloatArray(2 * PhoneNative.INPUT_POINTS)
        val meta = LongArray(PhoneNative.INPUT_META)
        try {
            while (running) {
                val code = api.next(session, POLL_MS, points, meta)
                if (code == PhoneNative.DETACHED_CODE || code == PhoneNative.INVALID) break
                try {
                    play(code, points, meta)
                } catch (failure: Exception) {
                    // One op Android refused must not end the controller's
                    // input, nor the process.
                    onFailure(failure)
                }
            }
        } finally {
            api.detach(session)
        }
    }

    private fun play(code: Int, points: FloatArray, meta: LongArray) {
        cut = meta[3]
        when (code) {
            PhoneNative.INPUT_TOUCH -> {
                val count = meta[2].toInt().coerceIn(1, PhoneNative.INPUT_POINTS)
                player.touch(meta[0].toInt(), points, count, meta[1], wanted)
            }
            PhoneNative.INPUT_GLOBAL -> player.global(meta[0].toInt(), wanted)
            PhoneNative.INPUT_KEY -> player.key(meta[0].toInt(), meta[1].toInt(), meta[2] != 0L, wanted)
            PhoneNative.INPUT_TEXT -> api.text(session)?.let { player.text(it, wanted) }
        }
    }

    companion object {
        /** How long one pull waits before the worker checks it should still run. */
        const val POLL_MS = 1000
    }
}
