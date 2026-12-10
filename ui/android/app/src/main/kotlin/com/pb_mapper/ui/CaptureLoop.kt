package com.pb_mapper.ui

/**
 * What the screen share does for the host, one command at a time: the GL and
 * encoder pipeline in the app, a fake in the JVM tests. Each reports its own
 * outcome to Rust; none throws.
 */
internal interface CapturePipeline {
    /** Build the encoder of [epoch] in place of any other, and mirror the display into it. */
    fun open(epoch: Long, hevc: Boolean, width: Int, height: Int, bitrate: Int, fps: Int)

    /** Let go of the encoder and stop mirroring. */
    fun close()
    fun rate(bitrate: Int)

    /** Every viewer paused (stop mirroring), or one resumed. */
    fun pause(paused: Boolean)

    /** Draw the newest picture, or the last again, into the encoder with [ptsUs]. */
    fun submit(ptsUs: Long, keyframe: Boolean)

    /** One JPEG of the part of the display at ([x], [y]), [cropWidth] x [cropHeight], as [width] x [height]. */
    fun still(id: Long, x: Int, y: Int, cropWidth: Int, cropHeight: Int, width: Int, height: Int, quality: Int)
}

/**
 * The capture thread's loop: it pulls each command of [session] and has
 * [pipeline] do it, until the session is detached (the host let go of the
 * screen share, or another took its place). Nothing is encoded that the
 * host did not ask for.
 */
internal class CaptureLoop(
    private val api: CaptureApi,
    private val session: Long,
    private val pipeline: CapturePipeline,
) {
    @Volatile var running = true

    fun run() {
        val meta = LongArray(PhoneNative.CAPTURE_META)
        while (running) {
            when (api.next(session, POLL_MS, meta)) {
                PhoneNative.IDLE -> {}
                PhoneNative.CAPTURE_OPEN -> pipeline.open(
                    meta[0],
                    meta[1] == PhoneNative.CODEC_H265,
                    meta[2].toInt(),
                    meta[3].toInt(),
                    meta[4].toInt(),
                    meta[5].toInt(),
                )
                PhoneNative.CAPTURE_CLOSE -> pipeline.close()
                PhoneNative.CAPTURE_RATE -> pipeline.rate(meta[0].toInt())
                PhoneNative.CAPTURE_PAUSE -> pipeline.pause(meta[0] != 0L)
                PhoneNative.CAPTURE_SUBMIT -> pipeline.submit(meta[0], meta[1] != 0L)
                PhoneNative.CAPTURE_STILL -> pipeline.still(
                    meta[0],
                    meta[1].toInt(),
                    meta[2].toInt(),
                    meta[3].toInt(),
                    meta[4].toInt(),
                    meta[5].toInt(),
                    meta[6].toInt(),
                    meta[7].toInt(),
                )
                // Detached, or a code this build does not know.
                else -> return
            }
        }
    }

    companion object {
        /** How long one pull waits before the loop checks it should still run. */
        const val POLL_MS = 1000
    }
}
