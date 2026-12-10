package com.pb_mapper.ui

import android.annotation.TargetApi
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.WindowManager

/**
 * Lights a dark screen for someone the owner let see or work this phone: an
 * activity that turns the screen on as it resumes, shows nothing, and is
 * gone at once ([PhoneScreen.wake]). It shows over the lock screen without
 * unlocking it: a locked phone lights up locked.
 *
 * Android 15 and later no longer light the screen for a wake lock from an
 * ordinary app, and this is what remains. It is started from the app's
 * services, which Android allows while the accessibility service is bound.
 *
 * While it is there it is the window on top, and the app under it is
 * paused. So it takes no touch (one that lands meanwhile goes to the
 * window under it, which Android allows for a window that is not touchable
 * and wholly transparent), and whoever plays input onto a screen it lit
 * waits for it to be gone ([showing]): keys and text need the app under it
 * to have its focus back.
 */
@TargetApi(Build.VERSION_CODES.R)
class WakeActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Also in the manifest; said here for an Android that reads them late.
        setShowWhenLocked(true)
        setTurnScreenOn(true)
        window.addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE)
        window.attributes = window.attributes.apply { alpha = 0f }
        Handler(Looper.getMainLooper()).postDelayed({ finish() }, SHOWN_MS)
    }

    override fun onDestroy() {
        gone()
        super.onDestroy()
    }

    override fun finish() {
        super.finish()
        // Nothing was shown, and nothing slides away.
        @Suppress("DEPRECATION")
        overridePendingTransition(0, 0)
    }

    companion object {
        /** Long enough for Android to act on the resume, too short to be noticed. */
        private const val SHOWN_MS = 300L

        /**
         * How long one that was started is taken to be on its way or on
         * top: Android may not start it at all, and says nothing then.
         */
        private const val GONE_MS = 1_500L

        private val lock = Any()

        /** Started and not gone yet, and when the last one was started (`elapsedRealtime`). */
        private var started = 0
        private var startedAt = 0L

        /** Whether one is on its way or over the screen now. */
        val showing: Boolean
            get() = synchronized(lock) { started > 0 && SystemClock.elapsedRealtime() - startedAt < GONE_MS }

        /** Start one from [context]: nothing where Android refuses. */
        fun show(context: Context) {
            synchronized(lock) {
                val now = SystemClock.elapsedRealtime()
                // Ones Android never started are not waited for again.
                if (now - startedAt >= GONE_MS) started = 0
                started += 1
                startedAt = now
            }
            try {
                context.startActivity(intent(context))
            } catch (_: Exception) {
                gone()
            }
        }

        private fun gone() = synchronized(lock) { if (started > 0) started -= 1 }

        fun intent(context: Context): Intent = Intent(context, WakeActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_NO_ANIMATION or Intent.FLAG_ACTIVITY_NO_USER_ACTION)
    }
}
