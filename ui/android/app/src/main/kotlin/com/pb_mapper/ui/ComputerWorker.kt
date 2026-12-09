package com.pb_mapper.ui

/** A call's answer: the call's id, an `Outcome`'s JSON, a screenshot's bytes. */
internal class ComputerReply(val id: Long, val json: String, val binary: ByteArray? = null)

/** Does one call; null when it cannot be read, which its caller then waits out. */
internal fun interface ComputerCalls {
    fun handle(call: String): ComputerReply?
}

/**
 * The service's one worker thread: it attaches a session, pulls each call,
 * has [calls] do it and answers it, until the session is detached or
 * replaced. One call at a time, as the host's GUI lane makes them.
 */
internal class ComputerWorker(
    private val api: ComputerBridgeApi,
    private val calls: ComputerCalls,
) {
    @Volatile private var running = true
    @Volatile private var session = 0L
    private val thread = Thread(::run, "pb-mapper-computer")

    fun start() = thread.start()

    /** Stops the worker: detaching wakes a pull blocked in Rust at once. */
    fun close() {
        running = false
        val attached = session
        if (attached != 0L) api.detach(attached)
    }

    /** For tests: wait until the thread has ended. */
    internal fun join(timeoutMs: Long) = thread.join(timeoutMs)

    private fun run() {
        val attached = api.attach()
        if (attached == 0L) return
        session = attached
        try {
            // A close between the attach and here is seen by the loop.
            while (running) {
                val call = api.next(attached, POLL_MS) ?: continue
                if (call == ComputerNative.DETACHED) break
                val reply = calls.handle(call) ?: continue
                api.reply(attached, reply.id, reply.json, reply.binary)
            }
        } finally {
            api.detach(attached)
        }
    }

    companion object {
        /** How long one pull waits before the worker checks it should still run. */
        const val POLL_MS = 1000
    }
}
