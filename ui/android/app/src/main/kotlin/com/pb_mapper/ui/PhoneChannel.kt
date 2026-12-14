package com.pb_mapper.ui

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.NotificationManager
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel

/**
 * What the app asks of the phone to share its screen and to be worked: the
 * state of the two services, the way to the settings that turn the
 * accessibility service on (and, for an app installed outside a store on
 * Android 13 and later, the App info where restricted settings are allowed
 * first), Android's consent to share the screen, and the two things that
 * keep a shared phone reachable: its notification and running unrestricted
 * in the background.
 *
 * The owner's answers come back through the activity: [onActivityResult] and
 * [onRequestPermissionsResult].
 */
class PhoneChannel(private val activity: Activity, messenger: BinaryMessenger) {
    private val channel = MethodChannel(messenger, CHANNEL)
    private val clipboard = AndroidClipboard(activity, messenger)
    private val documents = AndroidDocuments(activity, messenger)

    /** Who waits for the owner's answer to Android's dialogs. */
    private var sharing: MethodChannel.Result? = null
    private var notifications: MethodChannel.Result? = null

    init {
        channel.setMethodCallHandler { call, result ->
            try {
                handle(call.method, result)
            } catch (failure: Exception) {
                result.error("failed", failure.message, null)
            }
        }
    }

    fun dispose() {
        documents.dispose()
        clipboard.dispose()
        channel.setMethodCallHandler(null)
        sharing?.success(false)
        sharing = null
        notifications?.success(false)
        notifications = null
    }

    private fun handle(method: String, result: MethodChannel.Result) {
        when (method) {
            "status" -> result.success(status())
            "accessibility" -> result.success(open(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)))
            "appInfo" -> result.success(open(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri())))
            "startSharing" -> startSharing(result)
            "stopSharing" -> {
                ScreenShareService.stop(activity)
                result.success(null)
            }
            "requestNotifications" -> requestNotifications(result)
            "requestBatteryExemption" -> result.success(requestBatteryExemption())
            else -> result.notImplemented()
        }
    }

    private fun packageUri() = Uri.fromParts("package", activity.packageName, null)

    private fun open(intent: Intent): Boolean = try {
        activity.startActivity(intent)
        true
    } catch (_: ActivityNotFoundException) {
        false
    }

    private fun status(): Map<String, Any> = mapOf(
        "sdk" to Build.VERSION.SDK_INT,
        "model" to Build.MODEL,
        "accessibility" to PhoneAccessibilityService.connected,
        "sharing" to ScreenShareService.sharing,
        "notifications" to activity.getSystemService(NotificationManager::class.java).areNotificationsEnabled(),
        "batteryUnrestricted" to unrestricted(),
    )

    private fun unrestricted() =
        activity.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(activity.packageName)

    /** Android's consent dialog; the answer comes to [onActivityResult]. */
    private fun startSharing(result: MethodChannel.Result) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            result.error("unsupported", "sharing this phone needs Android 11 or later", null)
            return
        }
        if (ScreenShareService.sharing) {
            result.success(true)
            return
        }
        if (sharing != null) {
            result.error("busy", "Android is already asking to share the screen", null)
            return
        }
        val manager = activity.getSystemService(MediaProjectionManager::class.java)
        // The whole display: the host's geometry, and a controller's taps,
        // are the display's, which one app's window would not match.
        val intent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            manager.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
        } else {
            manager.createScreenCaptureIntent()
        }
        // Held only once Android took the request: one it refuses is
        // answered by the handler's catch, and by nothing else later.
        activity.startActivityForResult(intent, REQUEST_SHARE)
        sharing = result
    }

    /** Whether [requestCode] was this channel's; the owner's answer to the consent dialog. */
    fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?): Boolean {
        if (documents.onActivityResult(requestCode, resultCode, data)) return true
        if (requestCode != REQUEST_SHARE) return false
        val result = sharing ?: return true
        sharing = null
        if (resultCode != Activity.RESULT_OK || data == null) {
            result.success(false)
            return true
        }
        try {
            ScreenShareService.start(activity, resultCode, data) { attached -> result.success(attached) }
        } catch (failure: Exception) {
            // Android refused to start the service (the app left the foreground).
            result.success(false)
        }
        return true
    }

    private fun requestNotifications(result: MethodChannel.Result) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        ) {
            result.success(true)
            return
        }
        if (notifications != null) {
            result.error("busy", "Android is already asking about notifications", null)
            return
        }
        notifications = result
        activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), REQUEST_NOTIFICATIONS)
    }

    /** Whether [requestCode] was this channel's; the owner's answer about notifications. */
    fun onRequestPermissionsResult(requestCode: Int, grantResults: IntArray): Boolean {
        if (requestCode != REQUEST_NOTIFICATIONS) return false
        val result = notifications ?: return true
        notifications = null
        result.success(grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED)
        return true
    }

    /** Android's dialog that lets the app run unrestricted; whether it opened or is not needed. */
    @SuppressLint("BatteryLife")
    private fun requestBatteryExemption(): Boolean {
        if (unrestricted()) return true
        val direct = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${activity.packageName}"))
        return open(direct) || open(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
    }

    private companion object {
        const val CHANNEL = "pb_mapper/phone"
        const val REQUEST_SHARE = 7667
        const val REQUEST_NOTIFICATIONS = 7668
    }
}
