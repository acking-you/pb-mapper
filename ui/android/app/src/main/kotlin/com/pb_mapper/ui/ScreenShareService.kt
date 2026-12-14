package com.pb_mapper.ui

import android.annotation.TargetApi
import android.app.Activity
import android.app.KeyguardManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.hardware.display.DisplayManager
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.DisplayMetrics
import android.util.Log
import android.view.Display

/**
 * What shares this phone's screen: a foreground service that holds the
 * consent the owner gave in Android's dialog (a `MediaProjection`) and runs
 * the capture on it ([ScreenCapture]). Android shows that the screen is
 * shared for as long as it runs, and its notification stops it.
 *
 * It lives exactly as long as a host shares the screen. The host starts
 * after the service attaches; when the host stops, Rust detaches the session
 * and the service stops itself; when the owner or Android ends the consent
 * (the status bar's chip, the notification, the phone locking on Android 15
 * QPR1 and later), the service stops and Rust stops the host. Swiping the
 * app away from Recents ends it too: the window that showed the share, and
 * could stop it, is gone.
 *
 * While it shares, the screen stays on ([ScreenAwake]): a screen that timed
 * out would lock the phone, which ends the share where Android ends it at
 * the lock, and shows a viewer nothing anywhere. A share Android ended at
 * the lock leaves a notification that says so.
 */
@TargetApi(Build.VERSION_CODES.R)
class ScreenShareService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private var projection: MediaProjection? = null
    private var capture: ScreenCapture? = null
    private var stopped = false

    private val consent = object : MediaProjection.Callback() {
        /** The owner or Android ended it. */
        override fun onStop() {
            // Android ends a share when the phone locks (15 QPR1 and later).
            // Its owner did not stop it, and is told why it is over.
            val locked = getSystemService(KeyguardManager::class.java).isKeyguardLocked
            stopSharing()
            if (locked) notifyEndedAtLock()
        }
    }

    /** Says again, while the screen is shared, that it is to stay on. */
    private val awake = object : Runnable {
        override fun run() {
            ScreenAwake.keep(this@ScreenShareService)
            main.postDelayed(this, ScreenAwake.RENEW_MS)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_START -> begin(intent)
            ACTION_STOP -> stopSharing()
            // Started again by Android with nothing to share: the consent
            // went with the process that held it.
            else -> if (capture == null) stopSharing()
        }
        return START_NOT_STICKY
    }

    private fun begin(intent: Intent) {
        if (capture != null) {
            answer(true)
            return
        }
        try {
            // Android takes the consent only from a service already in the
            // foreground as a screen share.
            startForeground(NOTIFICATION_ID, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
            val code = intent.getIntExtra(EXTRA_CODE, Activity.RESULT_CANCELED)
            val data = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                intent.getParcelableExtra(EXTRA_DATA, Intent::class.java)
            } else {
                @Suppress("DEPRECATION")
                intent.getParcelableExtra<Intent>(EXTRA_DATA)
            } ?: error("the consent is missing")
            val granted = getSystemService(MediaProjectionManager::class.java).getMediaProjection(code, data)
                ?: error("Android gave no screen share")
            projection = granted
            // Before the virtual display, as Android 14 requires.
            granted.registerCallback(consent, main)
            val display = getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY)
            val metrics = DisplayMetrics()
            @Suppress("DEPRECATION")
            display.getRealMetrics(metrics)
            // The one virtual display a consent makes, mirroring nowhere until
            // the capture has a picture to draw it into.
            val mirror = granted.createVirtualDisplay(
                "pb-mapper",
                metrics.widthPixels,
                metrics.heightPixels,
                metrics.densityDpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                null,
                null,
                null,
            ) ?: error("Android gave no virtual display")
            capture = ScreenCapture(
                this,
                mirror,
                PhoneNative.capture,
                PhoneScreen(this),
                onAttached = { attached ->
                    main.post {
                        // A service that stopped has answered its own
                        // start; whoever waits now started another.
                        if (!stopped) answer(attached)
                        if (!attached) stopSharing()
                    }
                },
                onEnded = { main.post { stopSharing() } },
            ).also { it.start() }
            sharing = true
            current = this
            getSystemService(NotificationManager::class.java).cancel(ENDED_ID)
            awake.run()
        } catch (failure: Throwable) {
            Log.e(TAG, "the screen share did not start", failure)
            stopSharing()
        }
    }

    /** Stops for good: the capture, the consent, the notification and the service. */
    private fun stopSharing() {
        if (stopped) return
        stopped = true
        sharing = false
        current = null
        AndroidClipboard.screenStopped()
        main.removeCallbacks(awake)
        ScreenAwake.release()
        // A start still waiting hears that nothing is shared.
        answer(false)
        capture?.stop()
        capture = null
        projection?.let { held ->
            runCatching { held.unregisterCallback(consent) }
            runCatching { held.stop() }
        }
        projection = null
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    /**
     * The app's own task was removed from Recents: its window is gone, and
     * the screen is not left shared behind it.
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        if (rootIntent?.component?.className == MainActivity::class.java.name) stopSharing()
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        stopSharing()
        super.onDestroy()
    }

    /** The app, opened from a notification. */
    private fun opensApp(): PendingIntent = PendingIntent.getActivity(
        this,
        0,
        Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun channel(): NotificationManager {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.screen_share_channel), NotificationManager.IMPORTANCE_LOW),
        )
        return manager
    }

    /**
     * The phone locked and Android ended the share with it: what is left
     * says so, and opens the app, where the owner shares again. Nothing
     * where the app may not notify.
     */
    private fun notifyEndedAtLock() {
        val ended = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(getString(R.string.screen_share_ended_title))
            .setContentText(getString(R.string.screen_share_ended_text))
            .setStyle(Notification.BigTextStyle().bigText(getString(R.string.screen_share_ended_text)))
            .setContentIntent(opensApp())
            .setAutoCancel(true)
            .build()
        runCatching { channel().notify(ENDED_ID, ended) }
    }

    private fun notification(): Notification {
        channel()
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        val open = opensApp()
        val stop = PendingIntent.getService(
            this,
            1,
            Intent(this, ScreenShareService::class.java).setAction(ACTION_STOP),
            flags,
        )
        val noIcon: Icon? = null
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(getString(R.string.screen_share_title))
            .setContentText(getString(R.string.screen_share_text))
            .setContentIntent(open)
            .setOnlyAlertOnce(true)
            .setOngoing(true)
            .apply { AndroidClipboard.notificationAction(this@ScreenShareService)?.let { addAction(it) } }
            .addAction(Notification.Action.Builder(noIcon, getString(R.string.screen_share_stop), stop).build())
            .build()
    }

    companion object {
        private const val TAG = "PbMapperPhone"
        private const val ACTION_START = "com.pb_mapper.ui.share.START"
        private const val ACTION_STOP = "com.pb_mapper.ui.share.STOP"
        private const val EXTRA_CODE = "code"
        private const val EXTRA_DATA = "data"
        private const val CHANNEL = "screen_share"
        private const val NOTIFICATION_ID = 7666
        private const val ENDED_ID = 7667

        /** How long a start waits for the service to attach before it hears no. */
        private const val START_WAIT_MS = 15_000L

        /** Whether the service holds a consent and runs its capture now. */
        @Volatile var sharing = false
            private set

        /** The service and the clipboard channel both run on the main thread. */
        private var current: ScreenShareService? = null

        fun clipboardChanged() {
            val service = current ?: return
            runCatching { service.channel().notify(NOTIFICATION_ID, service.notification()) }
        }

        /** Who waits to hear whether the service attached; the main thread's. */
        private var waiting: ((Boolean) -> Unit)? = null

        private fun answer(attached: Boolean) {
            val heard = waiting
            waiting = null
            heard?.invoke(attached)
        }

        /**
         * Share the screen with the consent Android returned ([code], [data]).
         * [onStarted] hears once, on the main thread, whether the service
         * attached to the native side: only then may a host start.
         */
        fun start(context: Context, code: Int, data: Intent, onStarted: (Boolean) -> Unit) {
            answer(false)
            val intent = Intent(context, ScreenShareService::class.java)
                .setAction(ACTION_START)
                .putExtra(EXTRA_CODE, code)
                .putExtra(EXTRA_DATA, data)
            waiting = onStarted
            try {
                context.startForegroundService(intent)
            } catch (refused: Exception) {
                // Android did not start the service (the app left the
                // foreground): nobody waits, and the caller hears it once,
                // from this throw.
                if (waiting === onStarted) waiting = null
                throw refused
            }
            Handler(Looper.getMainLooper()).postDelayed({ if (waiting === onStarted) answer(false) }, START_WAIT_MS)
        }

        /** Stop sharing, if the screen is shared. */
        fun stop(context: Context) {
            if (!sharing) return
            context.startService(Intent(context, ScreenShareService::class.java).setAction(ACTION_STOP))
        }
    }
}
