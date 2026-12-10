package com.pb_mapper.ui

import android.app.KeyguardManager
import android.content.Context
import android.os.PowerManager
import android.os.SystemClock

/**
 * The phone's screen as its services need it: whether it is lit and
 * unlocked, and lighting it. A viewer arriving or a finger landing lights a
 * dark screen, as someone picking the phone up would; while the screen is
 * shared with a viewer watching, it is kept lit, since a screen that
 * sleeps shows nothing.
 *
 * A dark screen is lit two ways at once, since neither works everywhere:
 *
 * - a wake lock that turns the screen on, which Android 15 and later ignore
 *   for an app its owner has not allowed to turn the screen on (Settings >
 *   Apps > Special app access);
 * - an activity that turns the screen on as it resumes ([WakeActivity]),
 *   which Android lets the app start from the background only while its
 *   accessibility service is bound.
 *
 * So a phone shared view-only on Android 15 or later, with neither, stays
 * dark until its owner lights it, and the viewer sees black meanwhile.
 */
internal class PhoneScreen(private val context: Context) {
    private val power = context.getSystemService(PowerManager::class.java)
    private val keyguard = context.getSystemService(KeyguardManager::class.java)

    // The screen wake locks are deprecated in favour of a window flag, which
    // a service has no window for.
    @Suppress("DEPRECATION")
    private val waker = power
        .newWakeLock(PowerManager.SCREEN_BRIGHT_WAKE_LOCK or PowerManager.ACQUIRE_CAUSES_WAKEUP, "pb-mapper:wake")
        .apply { setReferenceCounted(false) }

    // Dim is enough to keep the display composing, and leaves the brightness
    // to the phone.
    @Suppress("DEPRECATION")
    private val keeper = power
        .newWakeLock(PowerManager.SCREEN_DIM_WAKE_LOCK or PowerManager.ON_AFTER_RELEASE, "pb-mapper:watched")
        .apply { setReferenceCounted(false) }

    /** When [keeper] was last taken, on the clock that counts sleep. */
    private var keptAt = 0L

    /** The screen is on. */
    val interactive: Boolean get() = power.isInteractive

    /** The keyguard shows: the phone is locked. */
    val locked: Boolean get() = keyguard.isKeyguardLocked

    /** Light a dark screen for a moment; Android's own timeout takes over. */
    fun wake() {
        if (power.isInteractive) return
        waker.acquire(WAKE_MS)
        // Refused where Android does not let the app start it: the wake
        // lock above was the other way.
        if (PhoneAccessibilityService.connected) WakeActivity.show(context)
    }

    /**
     * Light a dark screen and wait for it, [timeoutMs] at most: whether it
     * is lit. What is played onto a screen still dark is dropped by Android.
     * The activity that lit it is waited for too, within the same time:
     * while it is on top the app under it has no focus, and keys and text
     * would miss it. Never on the main thread.
     */
    fun awake(timeoutMs: Long): Boolean {
        if (power.isInteractive && !WakeActivity.showing) return true
        wake()
        val deadline = SystemClock.elapsedRealtime() + timeoutMs
        while (!power.isInteractive || WakeActivity.showing) {
            if (SystemClock.elapsedRealtime() >= deadline) return power.isInteractive
            Thread.sleep(WAKE_POLL_MS)
        }
        return true
    }

    /**
     * Keep the screen lit while someone watches it, or let it sleep again.
     * Called with every picture: the lock is taken anew every [RENEW_MS],
     * which starts its timeout again, and not more often, since taking it
     * is a call into the system.
     */
    @Synchronized
    fun keepLit(lit: Boolean) {
        if (lit) {
            val now = SystemClock.elapsedRealtime()
            if (!keeper.isHeld || now - keptAt >= RENEW_MS) {
                keeper.acquire(WATCHED_MS)
                keptAt = now
            }
        } else if (keeper.isHeld) {
            keeper.release()
        }
    }

    companion object {
        const val WAKE_MS = 5_000L
        private const val WAKE_POLL_MS = 20L

        /**
         * The longest the screen is held lit without being asked again: a
         * service that died must not leave it on for good.
         */
        const val WATCHED_MS = 60_000L

        /** How often a watched screen's lock is taken anew: well inside [WATCHED_MS]. */
        const val RENEW_MS = 15_000L
    }
}
