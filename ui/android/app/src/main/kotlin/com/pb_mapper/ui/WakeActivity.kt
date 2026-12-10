package com.pb_mapper.ui

import android.annotation.TargetApi
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper

/**
 * Lights a dark screen for someone the owner let see or work this phone: an
 * activity that turns the screen on as it resumes, shows nothing, and is
 * gone at once ([PhoneScreen.wake]). It shows over the lock screen without
 * unlocking it: a locked phone lights up locked.
 *
 * Android 15 and later no longer light the screen for a wake lock from an
 * ordinary app, and this is what remains. It is started from the app's
 * services, which Android allows while the accessibility service is bound.
 */
@TargetApi(Build.VERSION_CODES.R)
class WakeActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Also in the manifest; said here for an Android that reads them late.
        setShowWhenLocked(true)
        setTurnScreenOn(true)
        Handler(Looper.getMainLooper()).postDelayed({ finish() }, SHOWN_MS)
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

        fun intent(context: Context): Intent = Intent(context, WakeActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_NO_ANIMATION or Intent.FLAG_ACTIVITY_NO_USER_ACTION)
    }
}
