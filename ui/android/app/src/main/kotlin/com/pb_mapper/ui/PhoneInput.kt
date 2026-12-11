package com.pb_mapper.ui

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.annotation.TargetApi
import android.graphics.Path
import android.os.Build
import android.os.SystemClock
import android.util.Log
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * A controlling viewer's input, played with Android's accessibility APIs.
 * Rust plans (`pb-mapper-desktop-android`'s `input.rs`): this only calls
 * Android.
 *
 * The finger is one stroke continued piece by piece
 * (`StrokeDescription.continueStroke`): a landing starts it, each move
 * continues it from where the last piece ended, and a lift ends it. Android
 * plays a stroke's pieces one after another, so a piece is dispatched
 * without waiting for the one before.
 *
 * A landing is different: a gesture that continues nothing cancels whatever
 * Android has not played yet, this service's own pieces included, and the
 * app under the finger would see the stroke before it cancelled instead of
 * lifted. So a landing waits until every piece dispatched before it was
 * played ([settle]): a double tap is two taps, and a scroll's finger lifts
 * before it lands again. Keys, text and global actions wait the same way,
 * and [PhoneTyping] is told of each touch, so what is typed right after a
 * tap goes to the field the tap focused, and Back does not overtake the tap
 * before it.
 *
 * When Android cancels the stroke (someone touched the screen), the next
 * piece is refused: the finger then counts as lifted, and [onInterrupted]
 * tells Rust.
 *
 * Every call is on the input worker's thread; Android's gesture callbacks
 * arrive on the main thread.
 */
@TargetApi(Build.VERSION_CODES.R)
internal class PhoneInput(
    private val service: AccessibilityService,
    private val typing: PhoneTyping,
    private val screen: PhoneScreen,
    private val onInterrupted: () -> Unit,
) : InputPlayer {
    private val lock = ReentrantLock()
    private val played = lock.newCondition()

    /** The piece the next one continues; null while no finger is down. */
    private var stroke: GestureDescription.StrokeDescription? = null

    /** Which landing [stroke] belongs to: a cancel of an older one's piece says nothing of it. */
    private var landing = 0L

    /** Pieces dispatched that Android has neither played nor cancelled yet. */
    private var unplayed = 0

    /** When the finger last landed (`uptimeMillis`). */
    private var landedAt = 0L
    private var lastX = 0f
    private var lastY = 0f

    override fun touch(phase: Int, points: FloatArray, count: Int, durationMs: Long, wanted: () -> Boolean) {
        val duration = durationMs.coerceIn(1, MAX_PIECE_MS)
        when (phase) {
            PhoneNative.TOUCH_DOWN -> {
                // A touch on a dark screen lights it, as a finger's would,
                // and lands once it is lit: Android drops one that does not
                // wait.
                screen.awake(WAKE_WAIT_MS)
                settle()
                // The controller lost the phone while this waited.
                if (!wanted()) return
                val path = Path().apply { moveTo(points[0], points[1]) }
                follow(path, points, 1, count)
                begin(path, duration, points[2 * count - 2], points[2 * count - 1])
            }
            PhoneNative.TOUCH_MOVE, PhoneNative.TOUCH_UP -> {
                val more = phase == PhoneNative.TOUCH_MOVE
                val path = lock.withLock {
                    if (stroke == null) return
                    Path().apply { moveTo(lastX, lastY) }
                }
                follow(path, points, 0, count)
                proceed(path, duration, more, points[2 * count - 2], points[2 * count - 1])
            }
            PhoneNative.TOUCH_CANCEL -> {
                val (path, x, y) = lock.withLock {
                    if (stroke == null) return
                    Triple(Path().apply { moveTo(lastX, lastY); lineTo(lastX, lastY) }, lastX, lastY)
                }
                proceed(path, 1, false, x, y)
            }
        }
    }

    /** [path] through the points from [from] on; a path that goes nowhere stays where it is. */
    private fun follow(path: Path, points: FloatArray, from: Int, count: Int) {
        for (index in from until count) path.lineTo(points[2 * index], points[2 * index + 1])
        // A finger that stays put still needs a stroke Android accepts.
        if (count <= from) path.rLineTo(0f, 0f)
    }

    /**
     * Wait until Android has played every piece dispatched so far,
     * [SETTLE_MS] at most. A finger held down waits for nothing: its last
     * piece was played, and the stroke stays open for the next.
     */
    private fun settle() {
        var left = TimeUnit.MILLISECONDS.toNanos(SETTLE_MS)
        lock.withLock {
            while (unplayed > 0 && left > 0) left = played.awaitNanos(left)
            // Whatever was not reported in time is not waited for again.
            unplayed = 0
        }
    }

    private fun begin(path: Path, durationMs: Long, endX: Float, endY: Float) {
        val piece = GestureDescription.StrokeDescription(path, 0, durationMs, true)
        val mine = lock.withLock {
            landing += 1
            landedAt = SystemClock.uptimeMillis()
            stroke = piece
            lastX = endX
            lastY = endY
            landing
        }
        dispatch(piece, mine)
    }

    private fun proceed(path: Path, durationMs: Long, more: Boolean, endX: Float, endY: Float) {
        val (piece, mine) = lock.withLock {
            val before = stroke ?: return
            val piece = before.continueStroke(path, 0, durationMs, more)
            stroke = if (more) piece else null
            lastX = endX
            lastY = endY
            piece to landing
        }
        dispatch(piece, mine)
    }

    private fun dispatch(piece: GestureDescription.StrokeDescription, mine: Long) {
        val gesture = GestureDescription.Builder().addStroke(piece).build()
        val callback = object : AccessibilityService.GestureResultCallback() {
            override fun onCompleted(gestureDescription: GestureDescription) = done()

            override fun onCancelled(gestureDescription: GestureDescription) {
                done()
                cancelled(mine)
            }
        }
        lock.withLock { unplayed += 1 }
        if (!service.dispatchGesture(gesture, callback, null)) {
            done()
            cancelled(mine)
        }
    }

    /** Android played or cancelled one piece. */
    private fun done() {
        lock.withLock {
            // What is typed next waits for the field under this touch: said
            // before whoever waits for this piece is woken, so that typing
            // never reads the touch before it.
            typing.touched(landedAt, SystemClock.uptimeMillis())
            if (unplayed > 0) unplayed -= 1
            played.signalAll()
        }
    }

    /** Android cancelled a piece of landing [mine]; the finger is up if it is still that one. */
    private fun cancelled(mine: Long) {
        lock.withLock {
            if (mine != landing || stroke == null) return
            stroke = null
        }
        onInterrupted()
    }

    override fun global(action: Int, wanted: () -> Boolean) {
        settle()
        if (wanted()) service.performGlobalAction(action)
    }

    override fun key(code: Int, meta: Int, down: Boolean, wanted: () -> Boolean) {
        settle()
        typing.key(code, meta, down, wanted)
    }

    override fun text(text: String, wanted: () -> Boolean) {
        settle()
        val route = typing.text(text, wanted)
        Log.d(TAG, "text typed through $route")
    }

    companion object {
        /** Android plays one gesture for a minute at most; no piece comes near it. */
        const val MAX_PIECE_MS = 10_000L

        /** How long a dark screen is given to light before a finger lands on it. */
        const val WAKE_WAIT_MS = 1000L

        /**
         * The longest a landing waits for the stroke before it to be played.
         * Its pieces play for as long as the controller took to draw them,
         * so this is rarely more than a frame or two.
         */
        const val SETTLE_MS = 1000L
        private const val TAG = "PbMapperPhone"
    }
}
