package com.pb_mapper.ui

import android.app.KeyguardManager
import android.content.Context
import android.os.PowerManager

/**
 * The phone's screen as its services need it: whether it is lit and
 * unlocked, and lighting it. A viewer arriving or a finger landing lights a
 * dark screen, as someone picking the phone up would; while the screen is
 * shared with a viewer watching, it is kept lit, since a screen that
 * sleeps shows nothing.
 */
internal class PhoneScreen(context: Context) {
    private val power = context.getSystemService(PowerManager::class.java)
    private val keyguard = context.getSystemService(KeyguardManager::class.java)

    // The screen wake locks are deprecated in favour of a window flag, which
    // a service has no window for.
    @Suppress("DEPRECATION")
    private val wakeFlags = PowerManager.SCREEN_BRIGHT_WAKE_LOCK or PowerManager.ACQUIRE_CAUSES_WAKEUP
    private val waker = power.newWakeLock(wakeFlags, "pb-mapper:wake").apply { setReferenceCounted(false) }
    private val keeper = power.newWakeLock(wakeFlags, "pb-mapper:watched").apply { setReferenceCounted(false) }

    /** The screen is on. */
    val interactive: Boolean get() = power.isInteractive

    /** The keyguard shows: the phone is locked. */
    val locked: Boolean get() = keyguard.isKeyguardLocked

    /** Light a dark screen for a moment; Android's own timeout takes over. */
    fun wake() {
        if (!power.isInteractive) waker.acquire(WAKE_MS)
    }

    /** Keep the screen lit while someone watches it, or let it sleep again. */
    fun keepLit(lit: Boolean) {
        if (lit) {
            if (!keeper.isHeld) keeper.acquire(WATCHED_MS)
        } else if (keeper.isHeld) {
            keeper.release()
        }
    }

    companion object {
        const val WAKE_MS = 5_000L

        /**
         * The longest the screen is held lit without being asked again: a
         * service that died must not leave it on for good. The capture
         * renews it with each picture's submit.
         */
        const val WATCHED_MS = 60_000L
    }
}
