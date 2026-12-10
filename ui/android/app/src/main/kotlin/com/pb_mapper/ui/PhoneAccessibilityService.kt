package com.pb_mapper.ui

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
import android.accessibilityservice.InputMethod
import android.annotation.TargetApi
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.view.ViewConfiguration
import android.view.accessibility.AccessibilityEvent
import android.view.inputmethod.EditorInfo
import org.json.JSONObject

/**
 * The app's accessibility service: what lets someone the owner invited work
 * this phone. The owner turns it on in Settings > Accessibility; while it is
 * on, two workers serve the native bridge:
 *
 * - [InputWorker] plays a controlling viewer's finger, keys and text while
 *   the phone's screen is shared with control allowed;
 * - [CallsWorker] answers an AI agent's calls (screenshots, gestures, the
 *   windows and their trees) while the app serves agents.
 *
 * It reads nothing on its own and listens to no events: it acts only on what
 * a host the owner started asks of it.
 *
 * Enabled from Android 11 (`takeScreenshot`); the manifest turns it off
 * below.
 */
@TargetApi(Build.VERSION_CODES.R)
class PhoneAccessibilityService : AccessibilityService() {
    private var calls: CallsWorker? = null
    private var input: InputWorker? = null

    /** When Android last started input on a field, for typing right after a tap. */
    private val starts = InputStarts()

    /**
     * The service's keyboard side (Android 13 and later), which tells when
     * a field's input starts: what is typed right after a tap waits for it
     * ([PhoneTyping]).
     */
    @TargetApi(Build.VERSION_CODES.TIRAMISU)
    override fun onCreateInputMethod(): InputMethod = object : InputMethod(this) {
        override fun onStartInput(attribute: EditorInfo, restarting: Boolean) {
            super.onStartInput(attribute, restarting)
            starts.at = SystemClock.uptimeMillis()
        }
    }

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
        stop()
        try {
            start()
            connected = true
        } catch (failure: Throwable) {
            // The native library could not be loaded: the service stays on,
            // doing nothing, rather than crashing each time Android binds it.
            Log.e(TAG, "the accessibility service could not attach", failure)
            stop()
        }
    }

    /**
     * Both sessions are attached here, on the main thread, before either
     * worker's thread runs: a worker replaced before it started then has a
     * session to detach, and cannot attach over its replacement.
     */
    private fun start() {
        val screen = PhoneScreen(this)
        val typing = PhoneTyping(this, starts)
        val callsApi = PhoneNative.calls
        calls = CallsWorker(callsApi, callsApi.attach(), PhoneCalls(this, typing, screen)).also { it.start() }
        val inputApi = PhoneNative.input
        val session = inputApi.attach(describe())
        val player = PhoneInput(this, typing, screen) { inputApi.interrupted(session) }
        val worker = InputWorker(inputApi, session, player) { failure ->
            Log.w(TAG, "an input op was not played", failure)
        }
        input = worker.also { it.start() }
    }

    /** What the injector's planning needs of this phone: `InputInfo`. */
    private fun describe(): String = JSONObject()
        .put("sdk", Build.VERSION.SDK_INT)
        .put("double_tap_ms", ViewConfiguration.getDoubleTapTimeout())
        .put("double_tap_slop", ViewConfiguration.get(this).scaledDoubleTapSlop)
        .toString()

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
        connected = false
        calls?.close()
        calls = null
        input?.close()
        input = null
    }

    companion object {
        private const val TAG = "PbMapperPhone"

        /** Whether Android has the service bound now, with its workers attached. */
        @Volatile var connected = false
            private set
    }
}
