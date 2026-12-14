package com.pb_mapper.ui

import android.accessibilityservice.AccessibilityService
import android.annotation.TargetApi
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.accessibility.AccessibilityNodeInfo

/** When Android last started input on a field for the service's keyboard side. */
internal class InputStarts {
    /** On the clock that does not count sleep, in milliseconds; 0 for never. */
    @Volatile var at = 0L
}

/**
 * Text and keys into the focused field. On Android 13 and later the
 * accessibility service has a keyboard's connection to it, so text is
 * committed and keys are key events, whatever the app. Before that, and
 * while no connection is bound, the field's whole text is replaced
 * (`ACTION_SET_TEXT`) and only the few keys an accessibility service can
 * still do work ([KeyFallback]).
 *
 * A tap moves the focus, and the field's input starts again, a moment after
 * the finger lifted. What is typed before that goes to the field focused
 * before, or into a connection Android is about to replace, and is lost.
 * So whoever plays a touch says so ([touched]), and what is typed right
 * after waits until Android has started input since that touch began, or,
 * where it never does (the tap changed nothing, or this Android gives the
 * service no keyboard side), for [FOCUS_SETTLE_MS] after the touch.
 */
@TargetApi(Build.VERSION_CODES.R)
internal class PhoneTyping(private val service: AccessibilityService, private val starts: InputStarts) {
    private val touchLock = Any()
    private var touchBeganAt = 0L
    private var touchPlayedAt = 0L

    /** A touch was played: when its finger landed, and when its last piece was played (`uptimeMillis`). */
    fun touched(beganAt: Long, playedAt: Long) {
        synchronized(touchLock) {
            touchBeganAt = beganAt
            touchPlayedAt = playedAt
        }
    }

    /** Wait for the field under the last touch to be ready; whether that touch is recent. Never on the main thread. */
    private fun awaitFocus(): Boolean {
        val (began, played) = synchronized(touchLock) { touchBeganAt to touchPlayedAt }
        if (played == 0L) return false
        val deadline = played + FOCUS_SETTLE_MS
        var recent = false
        while (SystemClock.uptimeMillis() < deadline && starts.at < began) {
            recent = true
            Thread.sleep(FOCUS_POLL_MS)
        }
        return recent || SystemClock.uptimeMillis() < deadline + FOCUS_SETTLE_MS
    }

    /**
     * Whether text and keys go as a keyboard's would: Android 13 or later,
     * and Android gave the service its keyboard side.
     */
    val inputMethod: Boolean
        get() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && service.inputMethod != null

    /**
     * The field that has the focus. One a touch just focused may not say so
     * yet: after a [recent] touch it is asked for a few times.
     */
    private fun focusedField(recent: Boolean = false): AccessibilityNodeInfo {
        var tries = if (recent) FOCUS_TRIES else 1
        while (true) {
            service.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)?.takeIf { it.isEditable }?.let { return it }
            tries -= 1
            if (tries <= 0) throw CallFailure("not_found", "no text field has focus: tap one first")
            Thread.sleep(FOCUS_POLL_MS)
        }
    }

    private fun currentText(field: AccessibilityNodeInfo) =
        if (field.isShowingHintText) "" else field.text?.toString().orEmpty()

    private fun setText(field: AccessibilityNodeInfo, edit: TextEdit.Edit) {
        val text = Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, edit.text)
        }
        if (!field.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, text)) {
            throw CallFailure("failed", "the field did not take the text")
        }
        val caret = Bundle().apply {
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, edit.caret)
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, edit.caret)
        }
        field.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, caret)
    }

    /**
     * Type [typed] into the focused field; the route taken. [wanted] is
     * asked after the wait for the field: text a controller sent before it
     * lost the phone is dropped.
     */
    fun text(typed: String, wanted: () -> Boolean = { true }): String {
        val recent = awaitFocus()
        if (!wanted()) return "dropped"
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            service.inputMethod?.currentInputConnection?.let {
                it.commitText(typed, 1, null)
                return "input_method"
            }
        }
        val field = focusedField(recent)
        setText(field, TextEdit.insert(currentText(field), field.textSelectionStart, field.textSelectionEnd, typed))
        return "set_text"
    }

    /**
     * A key pressed or released, as a controlling viewer's keyboard sends
     * it. Without the keyboard connection the press does what it can and the
     * release nothing.
     */
    fun key(code: Int, meta: Int, down: Boolean, wanted: () -> Boolean = { true }) {
        awaitFocus()
        if (!wanted()) return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            service.inputMethod?.currentInputConnection?.let {
                it.sendKeyEvent(event(code, meta, down))
                return
            }
        }
        if (down) fallback(code, meta)
    }

    /** A key pressed and released, as computer use sends a chord; the route taken. */
    fun tap(code: Int, meta: Int): String {
        awaitFocus()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            service.inputMethod?.currentInputConnection?.let {
                it.sendKeyEvent(event(code, meta, true))
                it.sendKeyEvent(event(code, meta, false))
                return "input_method"
            }
        }
        return fallback(code, meta)
    }

    private fun event(code: Int, meta: Int, down: Boolean): KeyEvent {
        val now = SystemClock.uptimeMillis()
        val action = if (down) KeyEvent.ACTION_DOWN else KeyEvent.ACTION_UP
        val flags = KeyEvent.FLAG_SOFT_KEYBOARD or KeyEvent.FLAG_KEEP_TOUCH_MODE
        return KeyEvent(now, now, action, code, 0, meta, KeyCharacterMap.VIRTUAL_KEYBOARD, 0, flags)
    }

    /** What a key press does without a keyboard connection; the route taken. */
    private fun fallback(code: Int, meta: Int): String = when (val route = KeyFallback.route(code, meta)) {
        KeyFallback.Route.IME_ENTER -> {
            val enter = AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.id
            if (!focusedField().performAction(enter)) throw CallFailure("failed", "the field did not take Enter")
            "ime_enter"
        }
        KeyFallback.Route.DELETE_BACKWARD, KeyFallback.Route.DELETE_FORWARD -> {
            val field = focusedField()
            val current = currentText(field)
            val (start, end) = field.textSelectionStart to field.textSelectionEnd
            setText(
                field,
                if (route == KeyFallback.Route.DELETE_BACKWARD) {
                    TextEdit.deleteBackward(current, start, end)
                } else {
                    TextEdit.deleteForward(current, start, end)
                },
            )
            "set_text"
        }
        KeyFallback.Route.DPAD -> {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                throw CallFailure("unsupported", "arrow keys need Android 13 or later")
            }
            if (!service.performGlobalAction(KeyFallback.dpadAction(code))) {
                throw CallFailure("failed", "Android did not move the focus")
            }
            "dpad"
        }
        KeyFallback.Route.NONE -> throw CallFailure(
            "unsupported",
            "this key needs a focused text field on Android 13 or later",
        )
    }

    companion object {
        /**
         * How long after a touch typing waits for Android to start input,
         * where it has not: long enough for an app to act on a tap, short
         * enough not to be felt, and only ever spent on what is typed
         * within it.
         */
        const val FOCUS_SETTLE_MS = 400L
        const val FOCUS_POLL_MS = 10L

        /** How many times a field just touched is asked for its focus: 300 ms more. */
        const val FOCUS_TRIES = 30
    }
}
