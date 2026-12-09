package com.pb_mapper.ui

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
import android.annotation.TargetApi
import android.content.Intent
import android.os.Build
import android.view.accessibility.AccessibilityEvent

/**
 * The app's accessibility service: what lets an agent see and work this
 * phone through its computer-use host. The owner turns it on in Settings >
 * Accessibility; while it is on, its worker serves the host's GUI calls
 * through the native bridge. It reads nothing on its own and listens to no
 * events: it acts only on a call, and only while the app's host runs.
 *
 * Enabled from Android 11 (`takeScreenshot`); the manifest turns it off
 * below.
 */
@TargetApi(Build.VERSION_CODES.R)
class ComputerAccessibilityService : AccessibilityService() {
    private var worker: ComputerWorker? = null

    override fun onServiceConnected() {
        super.onServiceConnected()
        serviceInfo = serviceInfo.apply {
            flags = flags or
                AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS or
                AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS or
                AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS
            // Text and keys go to the focused field as a keyboard's would.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                flags = flags or AccessibilityServiceInfo.FLAG_INPUT_METHOD_EDITOR
            }
        }
        worker?.close()
        worker = ComputerWorker(ComputerNative.api, ComputerDevice(this)).also { it.start() }
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) = Unit

    override fun onInterrupt() = Unit

    override fun onUnbind(intent: Intent?): Boolean {
        stop()
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        stop()
        super.onDestroy()
    }

    private fun stop() {
        worker?.close()
        worker = null
    }
}
