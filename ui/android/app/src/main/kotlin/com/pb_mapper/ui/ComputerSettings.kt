package com.pb_mapper.ui

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel

/**
 * The way to the settings that let agents use this phone: Accessibility,
 * where the owner turns the app's service on, and the app's App info, where
 * Android 13 and later first ask to allow restricted settings for an app
 * installed outside a store.
 */
object ComputerSettings {
    private const val CHANNEL = "pb_mapper/computer_settings"

    fun register(activity: Activity, messenger: BinaryMessenger) {
        MethodChannel(messenger, CHANNEL).setMethodCallHandler { call, result ->
            val intent = when (call.method) {
                "accessibility" -> Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)
                "appInfo" -> Intent(
                    Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                    Uri.fromParts("package", activity.packageName, null),
                )
                else -> return@setMethodCallHandler result.notImplemented()
            }
            try {
                activity.startActivity(intent)
                result.success(true)
            } catch (_: ActivityNotFoundException) {
                result.success(false)
            }
        }
    }
}
