package com.pb_mapper.ui

import java.nio.ByteBuffer

/** Computer use's calls as the accessibility service's worker sees them; JVM tests fake it. */
internal interface CallsApi {
    /** A new session, replacing any earlier one; 0 when none could be made. */
    fun attach(): Long

    /**
     * The next call's JSON, waiting up to [timeoutMs]: null when none came,
     * [PhoneNative.DETACHED] once [session] is no longer attached.
     */
    fun next(session: Long, timeoutMs: Int): String?

    /** Answer call [id]: an `Outcome`'s JSON and a screenshot's bytes. */
    fun reply(session: Long, id: Long, json: String, binary: ByteArray?): Boolean
    fun detach(session: Long)
}

/** A controller's input as the accessibility service's input worker pulls it. */
internal interface InputApi {
    /** A new session with what the service says of the phone (JSON); 0 for none. */
    fun attach(info: String): Long

    /**
     * The next op, waiting up to [timeoutMs]: its code ([PhoneNative.IDLE],
     * [PhoneNative.DETACHED_CODE], `INPUT_*`), with its numbers in [meta] and
     * a touch's points in [points] as x, y pairs. `meta[3]` is the cut count
     * the op was taken under, which [wanted] is asked with.
     */
    fun next(session: Long, timeoutMs: Int, points: FloatArray, meta: LongArray): Int

    /**
     * Whether an op taken under cut count [cut] is still wanted: false once
     * the controller lost the phone since. Asked after a wait, before
     * Android is called.
     */
    fun wanted(session: Long, cut: Long): Boolean

    /** The text of the `INPUT_TEXT` op just pulled. */
    fun text(session: Long): String?

    /** Android cancelled the stroke this session held. */
    fun interrupted(session: Long)
    fun detach(session: Long)
}

/** The screen share as its service drives it. */
internal interface CaptureApi {
    /** A new session with what the service says of the phone (JSON); 0 for none. */
    fun attach(info: String): Long

    /** The next command's code, waiting up to [timeoutMs], with its numbers in [meta]. */
    fun next(session: Long, timeoutMs: Int, meta: LongArray): Int
    fun opened(session: Long, epoch: Long, encoder: String, hardware: Boolean)
    fun openFailed(session: Long, epoch: Long, kind: Int, message: String)
    fun frame(session: Long)

    /** One unit: [size] bytes at [offset] of the direct [buffer], copied before this returns. */
    fun unit(session: Long, epoch: Long, buffer: ByteBuffer, offset: Int, size: Int, ptsUs: Long, config: Boolean): Boolean
    fun failed(session: Long, epoch: Long, kind: Int, message: String)
    fun geometry(session: Long, width: Int, height: Int, rotation: Int, densityDpi: Int, refreshMilliHz: Int)

    /** The answer to still [id]: the JPEG, or null with why not. */
    fun still(session: Long, id: Long, jpeg: ByteArray?, message: String?)
    fun detach(session: Long)
}

/**
 * The JNI exports of `pb_mapper_ffi` (the `pb-mapper-android-jni` crate). Pull-only, as the
 * desktop video feeder's: Rust holds no reference to Java and never calls
 * it. Dart opens the same library, so the hosts it starts and these services
 * share one bridge.
 *
 * Every constant is `const`, so reading one never runs `init` and never
 * loads the library: the JVM tests use them without it.
 */
internal object PhoneNative {
    init {
        System.loadLibrary("pb_mapper_ffi")
    }

    /** What `callsNext` answers a session that is no longer attached. */
    const val DETACHED = """{"id":0,"op":"detached"}"""

    // What `inputNext` and `captureNext` return.
    const val IDLE = 0
    const val DETACHED_CODE = -1
    const val INVALID = -2

    const val INPUT_TOUCH = 1
    const val INPUT_GLOBAL = 2
    const val INPUT_KEY = 3
    const val INPUT_TEXT = 4

    /** The points one touch carries at most, and the numbers `inputNext` fills. */
    const val INPUT_POINTS = 16
    const val INPUT_META = 4

    // A touch's phase, `meta[0]`.
    const val TOUCH_DOWN = 0
    const val TOUCH_MOVE = 1
    const val TOUCH_UP = 2
    const val TOUCH_CANCEL = 3

    const val CAPTURE_OPEN = 1
    const val CAPTURE_CLOSE = 2
    const val CAPTURE_RATE = 3
    const val CAPTURE_PAUSE = 4
    const val CAPTURE_SUBMIT = 5
    const val CAPTURE_STILL = 6

    /** The numbers `captureNext` fills. */
    const val CAPTURE_META = 8

    /** An open's codec, `meta[1]`. */
    const val CODEC_H264 = 0L
    const val CODEC_H265 = 1L

    // Why the screen share failed.
    const val FAILED_ENCODER = 0
    const val FAILED_SIZE = 1
    const val FAILED_CAPTURE = 2

    @JvmStatic external fun callsAttach(): Long
    @JvmStatic external fun callsNext(session: Long, timeoutMs: Int): String?
    @JvmStatic external fun callsReply(session: Long, id: Long, json: String, binary: ByteArray?): Boolean
    @JvmStatic external fun callsDetach(session: Long)

    @JvmStatic external fun inputAttach(info: String): Long
    @JvmStatic external fun inputNext(session: Long, timeoutMs: Int, points: FloatArray, meta: LongArray): Int
    @JvmStatic external fun inputWanted(session: Long, cut: Long): Boolean
    @JvmStatic external fun inputText(session: Long): String?
    @JvmStatic external fun inputInterrupted(session: Long)
    @JvmStatic external fun inputDetach(session: Long)

    @JvmStatic external fun captureAttach(info: String): Long
    @JvmStatic external fun captureNext(session: Long, timeoutMs: Int, meta: LongArray): Int
    @JvmStatic external fun captureOpened(session: Long, epoch: Long, encoder: String, hardware: Boolean)
    @JvmStatic external fun captureOpenFailed(session: Long, epoch: Long, kind: Int, message: String)
    @JvmStatic external fun captureFrame(session: Long)
    @JvmStatic external fun captureUnit(
        session: Long,
        epoch: Long,
        buffer: ByteBuffer,
        offset: Int,
        size: Int,
        ptsUs: Long,
        config: Boolean,
    ): Boolean
    @JvmStatic external fun captureFailed(session: Long, epoch: Long, kind: Int, message: String)
    @JvmStatic external fun captureGeometry(
        session: Long,
        width: Int,
        height: Int,
        rotation: Int,
        densityDpi: Int,
        refreshMilliHz: Int,
    )
    @JvmStatic external fun captureStill(session: Long, id: Long, jpeg: ByteArray?, message: String?)
    @JvmStatic external fun captureDetach(session: Long)

    // The JNI symbols need static methods, and an object cannot implement an
    // interface with them; these adapters delegate.
    val calls: CallsApi = object : CallsApi {
        override fun attach() = callsAttach()
        override fun next(session: Long, timeoutMs: Int) = callsNext(session, timeoutMs)
        override fun reply(session: Long, id: Long, json: String, binary: ByteArray?) =
            callsReply(session, id, json, binary)
        override fun detach(session: Long) = callsDetach(session)
    }

    val input: InputApi = object : InputApi {
        override fun attach(info: String) = inputAttach(info)
        override fun next(session: Long, timeoutMs: Int, points: FloatArray, meta: LongArray) =
            inputNext(session, timeoutMs, points, meta)
        override fun wanted(session: Long, cut: Long) = inputWanted(session, cut)
        override fun text(session: Long) = inputText(session)
        override fun interrupted(session: Long) = inputInterrupted(session)
        override fun detach(session: Long) = inputDetach(session)
    }

    val capture: CaptureApi = object : CaptureApi {
        override fun attach(info: String) = captureAttach(info)
        override fun next(session: Long, timeoutMs: Int, meta: LongArray) = captureNext(session, timeoutMs, meta)
        override fun opened(session: Long, epoch: Long, encoder: String, hardware: Boolean) =
            captureOpened(session, epoch, encoder, hardware)
        override fun openFailed(session: Long, epoch: Long, kind: Int, message: String) =
            captureOpenFailed(session, epoch, kind, message)
        override fun frame(session: Long) = captureFrame(session)
        override fun unit(
            session: Long,
            epoch: Long,
            buffer: ByteBuffer,
            offset: Int,
            size: Int,
            ptsUs: Long,
            config: Boolean,
        ) = captureUnit(session, epoch, buffer, offset, size, ptsUs, config)
        override fun failed(session: Long, epoch: Long, kind: Int, message: String) =
            captureFailed(session, epoch, kind, message)
        override fun geometry(session: Long, width: Int, height: Int, rotation: Int, densityDpi: Int, refreshMilliHz: Int) =
            captureGeometry(session, width, height, rotation, densityDpi, refreshMilliHz)
        override fun still(session: Long, id: Long, jpeg: ByteArray?, message: String?) =
            captureStill(session, id, jpeg, message)
        override fun detach(session: Long) = captureDetach(session)
    }
}
