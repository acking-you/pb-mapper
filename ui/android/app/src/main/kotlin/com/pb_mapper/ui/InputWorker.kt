package com.pb_mapper.ui

/** What a controller's input does on the phone; the service in the app, a fake in the JVM tests. */
internal interface InputPlayer {
    /**
     * One piece of the finger's stroke: [phase] is a `PhoneNative.TOUCH_*`,
     * [points] holds [count] x, y pairs, and the piece plays over [durationMs].
     */
    fun touch(phase: Int, points: FloatArray, count: Int, durationMs: Long)
    fun global(action: Int)
    fun key(code: Int, meta: Int, down: Boolean)
    fun text(text: String)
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
        when (code) {
            PhoneNative.INPUT_TOUCH -> {
                val count = meta[2].toInt().coerceIn(1, PhoneNative.INPUT_POINTS)
                player.touch(meta[0].toInt(), points, count, meta[1])
            }
            PhoneNative.INPUT_GLOBAL -> player.global(meta[0].toInt())
            PhoneNative.INPUT_KEY -> player.key(meta[0].toInt(), meta[1].toInt(), meta[2] != 0L)
            PhoneNative.INPUT_TEXT -> api.text(session)?.let(player::text)
        }
    }

    companion object {
        /** How long one pull waits before the worker checks it should still run. */
        const val POLL_MS = 1000
    }
}
