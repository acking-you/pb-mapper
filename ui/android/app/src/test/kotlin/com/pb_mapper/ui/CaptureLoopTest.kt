package com.pb_mapper.ui

import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentLinkedQueue
import org.junit.Assert.assertEquals
import org.junit.Test

class CaptureLoopTest {
    /** Plays [commands] in order, each a code and its numbers, then detaches. */
    private class FakeCapture(vararg commands: Pair<Int, List<Long>>) : CaptureApi {
        val commands = ConcurrentLinkedQueue(commands.toList())

        override fun attach(info: String) = 7L
        override fun next(session: Long, timeoutMs: Int, meta: LongArray): Int {
            assertEquals(PhoneNative.CAPTURE_META, meta.size)
            val (code, numbers) = commands.poll() ?: return PhoneNative.DETACHED_CODE
            numbers.forEachIndexed { index, value -> meta[index] = value }
            return code
        }
        override fun opened(session: Long, epoch: Long, encoder: String, hardware: Boolean) = Unit
        override fun openFailed(session: Long, epoch: Long, kind: Int, message: String) = Unit
        override fun frame(session: Long) = Unit
        override fun unit(session: Long, epoch: Long, buffer: ByteBuffer, offset: Int, size: Int, ptsUs: Long, config: Boolean) = true
        override fun failed(session: Long, epoch: Long, kind: Int, message: String) = Unit
        override fun geometry(session: Long, width: Int, height: Int, rotation: Int, densityDpi: Int, refreshMilliHz: Int) = Unit
        override fun still(session: Long, id: Long, jpeg: ByteArray?, message: String?) = Unit
        override fun detach(session: Long) = Unit
    }

    private class Recorder : CapturePipeline {
        val done = ArrayList<String>()

        override fun open(epoch: Long, hevc: Boolean, width: Int, height: Int, bitrate: Int, fps: Int) {
            done.add("open $epoch hevc=$hevc ${width}x$height $bitrate $fps")
        }
        override fun close() {
            done.add("close")
        }
        override fun rate(bitrate: Int) {
            done.add("rate $bitrate")
        }
        override fun pause(paused: Boolean) {
            done.add("pause $paused")
        }
        override fun submit(ptsUs: Long, keyframe: Boolean) {
            done.add("submit $ptsUs key=$keyframe")
        }
        override fun still(id: Long, x: Int, y: Int, cropWidth: Int, cropHeight: Int, width: Int, height: Int, quality: Int) {
            done.add("still $id $x,$y ${cropWidth}x$cropHeight as ${width}x$height q$quality")
        }
    }

    /**
     * Each command reaches the pipeline with the numbers Rust gave it, in
     * order, and the loop ends when the session is detached: nothing is
     * encoded that the host did not ask for.
     */
    @Test
    fun commandsReachThePipelineUntilTheSessionIsDetached() {
        val none = emptyList<Long>()
        val bridge = FakeCapture(
            PhoneNative.CAPTURE_OPEN to listOf(3L, PhoneNative.CODEC_H265, 972L, 2160L, 4_000_000L, 60L),
            PhoneNative.IDLE to none,
            PhoneNative.CAPTURE_RATE to listOf(2_000_000L),
            PhoneNative.CAPTURE_SUBMIT to listOf(16_667L, 1L),
            PhoneNative.CAPTURE_SUBMIT to listOf(33_333L, 0L),
            PhoneNative.CAPTURE_PAUSE to listOf(1L),
            PhoneNative.CAPTURE_STILL to listOf(9L, 0L, 100L, 1080L, 2200L, 540L, 1100L, 80L),
            PhoneNative.CAPTURE_CLOSE to none,
        )
        val recorder = Recorder()
        CaptureLoop(bridge, bridge.attach("{}"), recorder).run()
        assertEquals(
            listOf(
                "open 3 hevc=true 972x2160 4000000 60",
                "rate 2000000",
                "submit 16667 key=true",
                "submit 33333 key=false",
                "pause true",
                "still 9 0,100 1080x2200 as 540x1100 q80",
                "close",
            ),
            recorder.done,
        )
    }
}
