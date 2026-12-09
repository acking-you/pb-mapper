package com.pb_mapper.ui

/** Computer use's bridge as the service's worker sees it; JVM tests fake it. */
internal interface ComputerBridgeApi {
    /** A new session, replacing any earlier one; 0 when none could be made. */
    fun attach(): Long

    /**
     * The next call's JSON, waiting up to [timeoutMs]: null when none came,
     * [ComputerNative.DETACHED] once [session] is no longer attached.
     */
    fun next(session: Long, timeoutMs: Int): String?

    /** Answer call [id]: an `Outcome`'s JSON and a screenshot's bytes. */
    fun reply(session: Long, id: Long, json: String, binary: ByteArray?): Boolean
    fun detach(session: Long)
}

/**
 * The JNI exports of `pb_mapper_ffi` (computer_jni.rs). Pull-only, as the
 * desktop video feeder's: Rust holds no reference to Java and never calls
 * it. Dart opens the same library, so the computer-use host it starts and
 * this service share one bridge.
 */
internal object ComputerNative {
    init {
        System.loadLibrary("pb_mapper_ffi")
    }

    /** What `next` answers a session that is no longer attached. */
    const val DETACHED = """{"id":0,"op":"detached"}"""

    @JvmStatic external fun attach(): Long
    @JvmStatic external fun next(session: Long, timeoutMs: Int): String?
    @JvmStatic external fun reply(session: Long, id: Long, json: String, binary: ByteArray?): Boolean
    @JvmStatic external fun detach(session: Long)

    // The JNI symbols need static methods, and an object cannot implement an
    // interface with them; this adapter delegates.
    val api: ComputerBridgeApi = object : ComputerBridgeApi {
        override fun attach() = ComputerNative.attach()
        override fun next(session: Long, timeoutMs: Int) = ComputerNative.next(session, timeoutMs)
        override fun reply(session: Long, id: Long, json: String, binary: ByteArray?) =
            ComputerNative.reply(session, id, json, binary)
        override fun detach(session: Long) = ComputerNative.detach(session)
    }
}
