package com.pb_mapper.ui

import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class CallsWorkerTest {
    /** Hands out queued calls; detaching ends every pull with DETACHED. */
    private class FakeCalls : CallsApi {
        val calls = LinkedBlockingQueue<String>()
        val replies = ConcurrentLinkedQueue<Pair<Long, String>>()
        val detached = CountDownLatch(1)
        @Volatile var attached = true

        override fun attach() = 7L
        override fun next(session: Long, timeoutMs: Int): String? {
            if (!attached) return PhoneNative.DETACHED
            return calls.poll(timeoutMs.toLong(), TimeUnit.MILLISECONDS)
        }
        override fun reply(session: Long, id: Long, json: String, binary: ByteArray?): Boolean {
            assertEquals(7L, session)
            replies.add(id to json)
            return true
        }
        override fun detach(session: Long) {
            attached = false
            // Wakes a pull blocked meanwhile, as Rust's detach does.
            calls.add(PhoneNative.DETACHED)
            detached.countDown()
        }
    }

    @Test
    fun callsAreAnsweredInOrderUntilTheSessionIsDetached() {
        val bridge = FakeCalls()
        val worker = CallsWorker(bridge, bridge.attach()) { call ->
            when (call) {
                // A call that cannot be read is left to time out, and one
                // whose handler throws does not end the worker.
                "garbage" -> null
                "broken" -> throw IllegalStateException("Android threw")
                else -> CallReply(call.length.toLong(), "{\"ok\":\"$call\"}")
            }
        }
        bridge.calls.addAll(listOf("one", "garbage", "broken", "three"))
        worker.start()
        val deadline = System.currentTimeMillis() + 5000
        while (bridge.replies.size < 2 && System.currentTimeMillis() < deadline) Thread.sleep(5)
        assertEquals(listOf(3L to "{\"ok\":\"one\"}", 5L to "{\"ok\":\"three\"}"), bridge.replies.toList())

        worker.close()
        assertTrue(bridge.detached.await(5, TimeUnit.SECONDS))
        worker.join(5000)
        assertFalse(bridge.attached)
    }

    /**
     * A worker closed before its thread ran has its session detached all the
     * same, and never pulls: its session was attached before it started, so
     * it cannot attach over the worker that replaced it.
     */
    @Test
    fun aWorkerClosedBeforeItRanDetachesItsSessionAndPullsNothing() {
        val bridge = FakeCalls()
        val worker = CallsWorker(bridge, bridge.attach()) { throw AssertionError("handled $it") }
        worker.close()
        assertTrue(bridge.detached.await(5, TimeUnit.SECONDS))
        worker.start()
        worker.join(5000)
        assertTrue(bridge.replies.isEmpty())
    }

    @Test
    fun aWorkerWithNoSessionStopsAtOnce() {
        val bridge = object : CallsApi {
            override fun attach() = 0L
            override fun next(session: Long, timeoutMs: Int): String? = throw AssertionError("pulled")
            override fun reply(session: Long, id: Long, json: String, binary: ByteArray?) = false
            override fun detach(session: Long) = throw AssertionError("detached")
        }
        val worker = CallsWorker(bridge, bridge.attach()) { null }
        worker.start()
        worker.join(5000)
        worker.close()
    }
}
