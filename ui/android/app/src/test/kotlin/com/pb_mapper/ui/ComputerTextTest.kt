package com.pb_mapper.ui

import org.junit.Assert.assertEquals
import org.junit.Test

class ComputerTextTest {
    private fun TextEdit.Edit.pair() = text to caret

    @Test
    fun typingReplacesTheSelectionOrAppendsWhereThereIsNone() {
        assertEquals("hello world" to 11, TextEdit.insert("hello", 5, 5, " world").pair())
        assertEquals("hi there" to 2, TextEdit.insert("hello there", 0, 5, "hi").pair())
        // A selection given backwards, and one Android does not know.
        assertEquals("hi there" to 2, TextEdit.insert("hello there", 5, 0, "hi").pair())
        assertEquals("abcdef" to 6, TextEdit.insert("abc", -1, -1, "def").pair())
    }

    @Test
    fun deletingTakesTheSelectionOrOneCodePoint() {
        assertEquals("ab" to 2, TextEdit.deleteBackward("abc", 3, 3).pair())
        assertEquals("a" to 1, TextEdit.deleteBackward("abcd", 1, 4).pair())
        assertEquals("abc" to 0, TextEdit.deleteBackward("abc", 0, 0).pair())
        // An emoji is two chars and one code point: it goes at once.
        assertEquals("ok" to 2, TextEdit.deleteBackward("ok😀", 4, 4).pair())
        assertEquals("ok" to 2, TextEdit.deleteForward("ok😀", 2, 2).pair())
        assertEquals("abc" to 3, TextEdit.deleteForward("abc", 3, 3).pair())
    }

    @Test
    fun withoutAKeyboardOnlyAFewKeysWork() {
        assertEquals(KeyFallback.Route.IME_ENTER, KeyFallback.route(KeyFallback.KEYCODE_ENTER, 0))
        assertEquals(KeyFallback.Route.DELETE_BACKWARD, KeyFallback.route(KeyFallback.KEYCODE_DEL, 0x41))
        assertEquals(KeyFallback.Route.DPAD, KeyFallback.route(KeyFallback.KEYCODE_DPAD_LEFT, 0))
        assertEquals(18, KeyFallback.dpadAction(KeyFallback.KEYCODE_DPAD_LEFT))
        // Ctrl+Enter, and a letter, need the keyboard connection.
        assertEquals(KeyFallback.Route.NONE, KeyFallback.route(KeyFallback.KEYCODE_ENTER, 0x1000))
        assertEquals(KeyFallback.Route.NONE, KeyFallback.route(29, 0))
    }
}
