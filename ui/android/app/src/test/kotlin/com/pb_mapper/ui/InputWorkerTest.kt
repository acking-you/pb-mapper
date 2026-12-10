package com.pb_mapper.ui

import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class InputWorkerTest {
    /** One op as Rust hands it over: its code, its numbers, a touch's points, a text. */
    private class Op(val code: Int, val meta: List<Long> = emptyList(), val points: List<Float> = emptyList(), val text: String? = null)

    /** Hands out queued ops; detaching ends every pull with DETACHED_CODE. */
    private class FakeInput : InputApi {
        val ops = LinkedBlockingQueue<Op>()
        val detached = CountDownLatch(1)
        @Volatile var typed: String? = null

        override fun attach(info: String) = 7L
        override fun next(session: Long, timeoutMs: Int, points: FloatArray, meta: LongArray): Int {
            assertEquals(2 * PhoneNative.INPUT_POINTS, points.size)
            val op = ops.poll(timeoutMs.toLong(), TimeUnit.MILLISECONDS) ?: return PhoneNative.IDLE
            op.meta.forEachIndexed { index, value -> meta[index] = value }
            op.points.forEachIndexed { index, value -> points[index] = value }
            typed = op.text
            return op.code
        }
        override fun text(session: Long): String? = typed.also { typed = null }
        override fun interrupted(session: Long) = Unit
        override fun detach(session: Long) {
            ops.add(Op(PhoneNative.DETACHED_CODE))
            detached.countDown()
        }
    }

    /** Records what it is asked to play; a global action of 99 fails as Android may. */
    private class Recorder : InputPlayer {
        val played = ConcurrentLinkedQueue<String>()

        override fun touch(phase: Int, points: FloatArray, count: Int, durationMs: Long) {
            val path = (0 until count).joinToString(" ") { "${points[2 * it].toInt()},${points[2 * it + 1].toInt()}" }
            played.add("touch $phase [$path] ${durationMs}ms")
        }
        override fun global(action: Int) {
            if (action == 99) throw IllegalStateException("Android refused")
            played.add("global $action")
        }
        override fun key(code: Int, meta: Int, down: Boolean) {
            played.add("key $code $meta $down")
        }
        override fun text(text: String) {
            played.add("text $text")
        }
    }

    @Test
    fun opsArePlayedInOrderUntilTheSessionIsDetached() {
        val bridge = FakeInput()
        val recorder = Recorder()
        val worker = InputWorker(bridge, bridge.attach("{}"), recorder)
        val down = PhoneNative.TOUCH_DOWN.toLong()
        val move = PhoneNative.TOUCH_MOVE.toLong()
        val up = PhoneNative.TOUCH_UP.toLong()
        bridge.ops.addAll(
            listOf(
                Op(PhoneNative.INPUT_TOUCH, listOf(down, 1L, 1L), listOf(100f, 200f)),
                Op(PhoneNative.INPUT_TOUCH, listOf(move, 16L, 2L), listOf(110f, 260f, 120f, 300f)),
                // An op Android refuses does not end the controller's input.
                Op(PhoneNative.INPUT_GLOBAL, listOf(99L)),
                Op(PhoneNative.INPUT_GLOBAL, listOf(1L)),
                Op(PhoneNative.INPUT_KEY, listOf(66L, 0x3000L, 1L)),
                Op(PhoneNative.INPUT_TEXT, text = "héllo"),
                Op(PhoneNative.INPUT_TOUCH, listOf(up, 8L, 1L), listOf(120f, 300f)),
            ),
        )
        worker.start()
        val deadline = System.currentTimeMillis() + 5000
        while (recorder.played.size < 6 && System.currentTimeMillis() < deadline) Thread.sleep(5)
        assertEquals(
            listOf(
                "touch 0 [100,200] 1ms",
                "touch 1 [110,260 120,300] 16ms",
                "global 1",
                "key 66 12288 true",
                "text héllo",
                "touch 2 [120,300] 8ms",
            ),
            recorder.played.toList(),
        )

        worker.close()
        assertTrue(bridge.detached.await(5, TimeUnit.SECONDS))
        worker.join(5000)
    }
}
