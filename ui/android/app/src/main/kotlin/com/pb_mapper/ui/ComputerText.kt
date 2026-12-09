package com.pb_mapper.ui

/**
 * Typing done by replacing a field's whole text (`ACTION_SET_TEXT`), where
 * the service has no keyboard connection to the field: before Android 13,
 * or while none is bound. A selection Android does not know (-1) is the end
 * of the text; deleting removes a whole code point, so an emoji goes at
 * once.
 */
internal object TextEdit {
    class Edit(val text: String, val caret: Int)

    private fun bounds(current: String, start: Int, end: Int): Pair<Int, Int> {
        if (start < 0 || end < 0) return current.length to current.length
        val low = minOf(start, end).coerceIn(0, current.length)
        val high = maxOf(start, end).coerceIn(0, current.length)
        return low to high
    }

    /** [typed] over the selection [start, end) of [current]. */
    fun insert(current: String, start: Int, end: Int, typed: String): Edit {
        val (low, high) = bounds(current, start, end)
        return Edit(current.substring(0, low) + typed + current.substring(high), low + typed.length)
    }

    /** Backspace: the selection, else the code point before the caret. */
    fun deleteBackward(current: String, start: Int, end: Int): Edit {
        val (low, high) = bounds(current, start, end)
        if (low != high) return Edit(current.substring(0, low) + current.substring(high), low)
        if (low == 0) return Edit(current, 0)
        val from = current.offsetByCodePoints(low, -1)
        return Edit(current.substring(0, from) + current.substring(low), from)
    }

    /** Delete: the selection, else the code point after the caret. */
    fun deleteForward(current: String, start: Int, end: Int): Edit {
        val (low, high) = bounds(current, start, end)
        if (low != high) return Edit(current.substring(0, low) + current.substring(high), low)
        if (low == current.length) return Edit(current, low)
        val to = current.offsetByCodePoints(low, 1)
        return Edit(current.substring(0, low) + current.substring(to), low)
    }
}

/**
 * What a key press becomes without a keyboard connection: the few keys an
 * accessibility service can still do, and none with a modifier but Shift.
 */
internal object KeyFallback {
    // android.view.KeyEvent's values, so this stays a plain JVM class.
    const val KEYCODE_DPAD_UP = 19
    const val KEYCODE_DPAD_DOWN = 20
    const val KEYCODE_DPAD_LEFT = 21
    const val KEYCODE_DPAD_RIGHT = 22
    const val KEYCODE_ENTER = 66
    const val KEYCODE_DEL = 67
    const val KEYCODE_FORWARD_DEL = 112
    private const val META_SHIFT_MASK = 0x1 or 0x40 or 0x80

    enum class Route { IME_ENTER, DELETE_BACKWARD, DELETE_FORWARD, DPAD, NONE }

    fun route(code: Int, meta: Int): Route {
        if (meta and META_SHIFT_MASK.inv() != 0) return Route.NONE
        return when (code) {
            KEYCODE_ENTER -> Route.IME_ENTER
            KEYCODE_DEL -> Route.DELETE_BACKWARD
            KEYCODE_FORWARD_DEL -> Route.DELETE_FORWARD
            KEYCODE_DPAD_UP, KEYCODE_DPAD_DOWN, KEYCODE_DPAD_LEFT, KEYCODE_DPAD_RIGHT -> Route.DPAD
            else -> Route.NONE
        }
    }

    /** `AccessibilityService.GLOBAL_ACTION_DPAD_*` (Android 13) for an arrow. */
    fun dpadAction(code: Int): Int = when (code) {
        KEYCODE_DPAD_UP -> 16
        KEYCODE_DPAD_DOWN -> 17
        KEYCODE_DPAD_LEFT -> 18
        KEYCODE_DPAD_RIGHT -> 19
        else -> throw IllegalArgumentException("not an arrow: $code")
    }
}
