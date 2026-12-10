package com.pb_mapper.ui

/** A call's answer: the call's id, an `Outcome`'s JSON, a screenshot's bytes. */
internal class CallReply(val id: Long, val json: String, val binary: ByteArray? = null)

/** Does one call; null when it cannot be read, which its caller then waits out. */
internal fun interface CallHandler {
    fun handle(call: String): CallReply?
}

/**
 * The accessibility service's worker for computer use: it pulls each call of
 * [session], has [handler] do it and answers it, until the session is
 * detached or replaced. One call at a time, as the host's GUI lane makes
 * them.
 *
 * The service attaches [session] itself, on its main thread, before this
 * starts: a worker closed before its thread ran then has a session to
 * detach, and can never attach over the worker that replaced it.
 */
internal class CallsWorker(
    private val api: CallsApi,
    private val session: Long,
    private val handler: CallHandler,
) {
    @Volatile private var running = true
    private val thread = Thread(::run, "pb-mapper-calls")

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
        try {
            while (running) {
                val call = api.next(session, POLL_MS) ?: continue
                if (call == PhoneNative.DETACHED) break
                val reply = try {
                    handler.handle(call)
                } catch (_: Exception) {
                    // An uncaught exception on this thread would end the
                    // process; the call's caller stops waiting at its deadline.
                    null
                } ?: continue
                api.reply(session, reply.id, reply.json, reply.binary)
            }
        } finally {
            api.detach(session)
        }
    }

    companion object {
        /** How long one pull waits before the worker checks it should still run. */
        const val POLL_MS = 1000
    }
}
