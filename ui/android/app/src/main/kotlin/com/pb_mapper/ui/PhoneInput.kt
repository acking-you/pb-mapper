package com.pb_mapper.ui

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.annotation.TargetApi
import android.graphics.Path
import android.os.Build

/**
 * A controlling viewer's input, played with Android's accessibility APIs.
 * Rust plans (`platform/android/input.rs`): this only calls Android.
 *
 * The finger is one stroke continued piece by piece
 * (`StrokeDescription.continueStroke`): a landing starts it, each move
 * continues it from where the last piece ended, and a lift ends it. Android
 * plays the pieces one after another, so a piece is dispatched without
 * waiting for the one before. When Android cancels the stroke (someone
 * touched the screen), the next piece is refused: the finger then counts as
 * lifted, and [onInterrupted] tells Rust.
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
    private val lock = Any()

    /** The piece the next one continues; null while no finger is down. */
    private var stroke: GestureDescription.StrokeDescription? = null

    /** Which landing [stroke] belongs to: a cancel of an older one's piece says nothing of it. */
    private var landing = 0L
    private var lastX = 0f
    private var lastY = 0f

    override fun touch(phase: Int, points: FloatArray, count: Int, durationMs: Long) {
        val duration = durationMs.coerceIn(1, MAX_PIECE_MS)
        when (phase) {
            PhoneNative.TOUCH_DOWN -> {
                // A touch on a dark screen lights it, as a finger's would.
                screen.wake()
                val path = Path().apply { moveTo(points[0], points[1]) }
                follow(path, points, 1, count)
                begin(path, duration, points[2 * count - 2], points[2 * count - 1])
            }
            PhoneNative.TOUCH_MOVE, PhoneNative.TOUCH_UP -> {
                val more = phase == PhoneNative.TOUCH_MOVE
                val path = synchronized(lock) {
                    if (stroke == null) return
                    Path().apply { moveTo(lastX, lastY) }
                }
                follow(path, points, 0, count)
                proceed(path, duration, more, points[2 * count - 2], points[2 * count - 1])
            }
            PhoneNative.TOUCH_CANCEL -> {
                val path = synchronized(lock) {
                    if (stroke == null) return
                    Path().apply { moveTo(lastX, lastY); lineTo(lastX, lastY) }
                }
                proceed(path, 1, false, lastX, lastY)
            }
        }
    }

    /** [path] through the points from [from] on; a path that goes nowhere stays where it is. */
    private fun follow(path: Path, points: FloatArray, from: Int, count: Int) {
        for (index in from until count) path.lineTo(points[2 * index], points[2 * index + 1])
        // A finger that stays put still needs a stroke Android accepts.
        if (count <= from) path.rLineTo(0f, 0f)
    }

    private fun begin(path: Path, durationMs: Long, endX: Float, endY: Float) {
        val piece = GestureDescription.StrokeDescription(path, 0, durationMs, true)
        val mine = synchronized(lock) {
            landing += 1
            stroke = piece
            lastX = endX
            lastY = endY
            landing
        }
        dispatch(piece, mine)
    }

    private fun proceed(path: Path, durationMs: Long, more: Boolean, endX: Float, endY: Float) {
        val (piece, mine) = synchronized(lock) {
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
            override fun onCancelled(gestureDescription: GestureDescription) = cancelled(mine)
        }
        if (!service.dispatchGesture(gesture, callback, null)) cancelled(mine)
    }

    /** Android cancelled a piece of landing [mine]; the finger is up if it is still that one. */
    private fun cancelled(mine: Long) {
        synchronized(lock) {
            if (mine != landing || stroke == null) return
            stroke = null
        }
        onInterrupted()
    }

    override fun global(action: Int) {
        service.performGlobalAction(action)
    }

    override fun key(code: Int, meta: Int, down: Boolean) = typing.key(code, meta, down)

    override fun text(text: String) {
        typing.text(text)
    }

    companion object {
        /** Android plays one gesture for a minute at most; no piece comes near it. */
        const val MAX_PIECE_MS = 10_000L
    }
}
