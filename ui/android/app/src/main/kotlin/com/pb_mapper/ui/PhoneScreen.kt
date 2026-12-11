package com.pb_mapper.ui

import android.app.KeyguardManager
import android.content.Context
import android.os.PowerManager
import android.os.SystemClock

/**
 * The phone's screen as its services need it: whether it is lit and
 * unlocked, and lighting it. A viewer arriving or a finger landing lights a
 * dark screen, as someone picking the phone up would. What keeps a shared
 * screen from going dark again is [ScreenAwake].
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

    /** When [wakeForPicture] last asked, on the clock that counts sleep. */
    @Volatile private var askedAt = 0L

    /**
     * [wake] for whoever asks with every picture it takes: a screen that
     * stays dark is not asked again while the last asking still runs.
     */
    fun wakeForPicture() {
        if (power.isInteractive) return
        val now = SystemClock.elapsedRealtime()
        if (now - askedAt < WAKE_MS) return
        askedAt = now
        wake()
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

    companion object {
        const val WAKE_MS = 5_000L
        private const val WAKE_POLL_MS = 20L
    }
}
