package com.pb_mapper.ui

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock

/**
 * Keeps the phone's screen on for as long as its screen is shared.
 *
 * A shared phone must not fall asleep on its own. A screen that times out
 * locks the phone, and newer Android ends a screen share when the phone
 * locks (from 15 QPR1; on most phones, from 16): only its owner, with the
 * phone in hand, can share it again. On every version a sleeping screen shows a viewer nothing. So
 * while the screen is shared it stays on, by every means there is, since
 * none works everywhere:
 *
 * - a screen wake lock, which some vendors' Android ignores for an app that
 *   is not in front;
 * - `FLAG_KEEP_SCREEN_ON` on the app's own window, while that is in front;
 * - the same flag on a window of the accessibility service's, one pixel
 *   that draws nothing and takes no touch, while that service is on.
 *
 * The screen-share service says [keep] again every [RENEW_MS] while it
 * shares, and each saying lasts [HOLD_MS]: a service that died without
 * saying [release] leaves the screen on for a minute, not for good. The
 * owner's power button still turns the screen off.
 */
internal object ScreenAwake {
    /** A window that can hold the screen on; told on the main thread. */
    fun interface Holder {
        fun keepScreenOn(on: Boolean)
    }

    /** How often whoever wants the screen on says so again. */
    const val RENEW_MS = 15_000L

    /** How long the screen stays on after it was last wanted on. */
    const val HOLD_MS = 60_000L

    private val main = Handler(Looper.getMainLooper())

    /** The windows that hold the screen on; the main thread's. */
    private val holders = ArrayList<Holder>()

    /** What the holders were last told; the main thread's. */
    private var on = false

    private var lock: PowerManager.WakeLock? = null

    /** Until when the screen is wanted on (`elapsedRealtime`); 0 when it is not. */
    @Volatile private var until = 0L

    private val look = Runnable { update() }

    /** Keep the screen on for [HOLD_MS] from now. From any thread. */
    fun keep(context: Context) {
        until = SystemClock.elapsedRealtime() + HOLD_MS
        synchronized(this) {
            val held = lock ?: wakeLock(context).also { lock = it }
            held.acquire(HOLD_MS)
        }
        main.post(look)
    }

    /** The screen may sleep again. From any thread. */
    fun release() {
        until = 0
        synchronized(this) { lock?.takeIf { it.isHeld }?.release() }
        main.post(look)
    }

    /** [holder] holds the screen on whenever it is wanted on, from now. On the main thread. */
    fun attach(holder: Holder) {
        holders += holder
        if (on) holder.keepScreenOn(true)
    }

    /** [holder] is going away, and lets go of the screen. On the main thread. */
    fun detach(holder: Holder) {
        if (holders.remove(holder) && on) holder.keepScreenOn(false)
    }

    // The screen wake locks are deprecated in favour of a window's flag,
    // which a service has no window for. Dim is enough to keep the screen
    // on, and leaves its brightness to the phone.
    @Suppress("DEPRECATION")
    private fun wakeLock(context: Context): PowerManager.WakeLock = context.applicationContext
        .getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.SCREEN_DIM_WAKE_LOCK or PowerManager.ON_AFTER_RELEASE, "pb-mapper:shared")
        .apply { setReferenceCounted(false) }

    /** Tell the holders what holds now, and look again when it runs out. */
    private fun update() {
        main.removeCallbacks(look)
        val left = until - SystemClock.elapsedRealtime()
        val wanted = left > 0
        if (wanted) main.postDelayed(look, left)
        if (wanted == on) return
        on = wanted
        for (holder in holders) holder.keepScreenOn(wanted)
    }
}
