package com.pb_mapper.ui

import android.accessibilityservice.AccessibilityService
import android.annotation.TargetApi
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.accessibility.AccessibilityNodeInfo

/**
 * Text and keys into the focused field. On Android 13 and later the
 * accessibility service has a keyboard's connection to it, so text is
 * committed and keys are key events, whatever the app. Before that, and
 * while no connection is bound, the field's whole text is replaced
 * (`ACTION_SET_TEXT`) and only the few keys an accessibility service can
 * still do work ([KeyFallback]).
 */
@TargetApi(Build.VERSION_CODES.R)
internal class PhoneTyping(private val service: AccessibilityService) {
    /** The keyboard connection to the focused field (Android 13 and later). */
    private fun connection() = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        service.inputMethod?.currentInputConnection
    } else {
        null
    }

    /**
     * Whether text and keys go as a keyboard's would: Android 13 or later,
     * and Android gave the service its keyboard side.
     */
    val inputMethod: Boolean
        get() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && service.inputMethod != null

    private fun focusedField(): AccessibilityNodeInfo =
        service.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)?.takeIf { it.isEditable }
            ?: throw CallFailure("not_found", "no text field has focus: tap one first")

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

    /** Type [typed] into the focused field; the route taken. */
    fun text(typed: String): String {
        connection()?.let {
            it.commitText(typed, 1, null)
            return "input_method"
        }
        val field = focusedField()
        setText(field, TextEdit.insert(currentText(field), field.textSelectionStart, field.textSelectionEnd, typed))
        return "set_text"
    }

    /**
     * A key pressed or released, as a controlling viewer's keyboard sends
     * it. Without the keyboard connection the press does what it can and the
     * release nothing.
     */
    fun key(code: Int, meta: Int, down: Boolean) {
        val keyboard = connection()
        if (keyboard != null) {
            keyboard.sendKeyEvent(event(code, meta, down))
        } else if (down) {
            fallback(code, meta)
        }
    }

    /** A key pressed and released, as computer use sends a chord; the route taken. */
    fun tap(code: Int, meta: Int): String {
        connection()?.let {
            it.sendKeyEvent(event(code, meta, true))
            it.sendKeyEvent(event(code, meta, false))
            return "input_method"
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
}
