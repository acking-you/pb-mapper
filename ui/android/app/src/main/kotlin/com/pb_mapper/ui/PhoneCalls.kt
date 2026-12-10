package com.pb_mapper.ui

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.annotation.TargetApi
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.Path
import android.graphics.Rect
import android.hardware.display.DisplayManager
import android.net.Uri
import android.os.Build
import android.os.SystemClock
import android.util.DisplayMetrics
import android.view.ViewConfiguration
import android.view.accessibility.AccessibilityWindowInfo
import java.io.ByteArrayOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/** Why a call failed: a `FailureKind` in its snake_case name, and words. */
internal class CallFailure(val kind: String, message: String) : Exception(message)

/**
 * The calls of `pb_mapper_computer_android::device`, done with Android's
 * accessibility APIs. Rust plans; this only calls Android and reports what
 * Android said. Every call runs on the service's calls worker and blocks it
 * until Android answers; callbacks arrive on the main thread.
 */
@TargetApi(Build.VERSION_CODES.R)
internal class PhoneCalls(
    private val service: AccessibilityService,
    private val typing: PhoneTyping,
    private val screen: PhoneScreen,
) : CallHandler {
    private val tree = PhoneTree(service, ::windowJson, ::requireUnlocked)
    private val labels = HashMap<String, String>()

    override fun handle(call: String): CallReply? {
        val request = try {
            JSONObject(call)
        } catch (_: JSONException) {
            return null
        }
        val id = request.optLong("id", 0)
        if (id == 0L) return null
        return try {
            val (ok, binary) = perform(request)
            CallReply(id, JSONObject().put("ok", ok).toString(), binary)
        } catch (failure: CallFailure) {
            CallReply(id, error(failure.kind, failure.message))
        } catch (failure: Exception) {
            CallReply(id, error("failed", failure.message ?: failure.javaClass.simpleName))
        }
    }

    private fun error(kind: String, message: String?) = JSONObject()
        .put("error", JSONObject().put("kind", kind).put("message", message ?: kind))
        .toString()

    private fun perform(request: JSONObject): Pair<JSONObject, ByteArray?> = when (request.getString("op")) {
        "info" -> info() to null
        "screenshot" -> screenshot(request)
        "gesture" -> gesture(request) to null
        "touch" -> touch(request) to null
        "global" -> global(request.getInt("action")) to null
        "text" -> text(request.getString("text")) to null
        "key" -> key(request.getInt("code"), request.getInt("meta")) to null
        "windows" -> windows() to null
        "launch" -> launch(request.getString("target")) to null
        "tree" -> tree.read(request) to null
        "act" -> tree.act(request) to null
        else -> throw CallFailure("unsupported", "this app does not know ${request.getString("op")}")
    }

    private fun done(route: String? = null) =
        JSONObject().put("route", route ?: JSONObject.NULL)

    // ---- the phone ----

    private fun info(): JSONObject {
        val displays = JSONArray()
        for (display in service.getSystemService(DisplayManager::class.java).displays) {
            val metrics = DisplayMetrics()
            @Suppress("DEPRECATION")
            display.getRealMetrics(metrics)
            displays.put(
                JSONObject()
                    .put("id", display.displayId)
                    .put("name", display.name)
                    .put("width", metrics.widthPixels)
                    .put("height", metrics.heightPixels)
                    .put("density_dpi", metrics.densityDpi)
                    .put("rotation", display.rotation),
            )
        }
        return JSONObject()
            .put("sdk", Build.VERSION.SDK_INT)
            .put("release", Build.VERSION.RELEASE)
            .put("manufacturer", Build.MANUFACTURER)
            .put("model", Build.MODEL)
            .put("displays", displays)
            .put("long_press_ms", ViewConfiguration.getTapTimeout() + ViewConfiguration.getLongPressTimeout())
            .put("locked", screen.locked)
            .put("interactive", screen.interactive)
            .put("input_method", typing.inputMethod)
    }

    /**
     * An agent's touches, keys and actions are refused while the phone is
     * locked: no PIN is typed for it. A dark screen that is not locked is
     * lit first, as a touch would light it, and waited for: Android drops
     * what is played onto a dark one, and still calls it done, so a screen
     * that stays dark is a failure the agent hears of.
     */
    private fun requireUnlocked() {
        if (screen.locked) throw CallFailure("secure_desktop", "the phone is locked: unlock it on the phone")
        if (!screen.awake(WAKE_WAIT_MS)) {
            throw CallFailure("failed", "the phone's screen is off and did not light: light it on the phone")
        }
    }

    // ---- the screen ----

    private fun screenshot(request: JSONObject): Pair<JSONObject, ByteArray> {
        val crop = request.getJSONArray("crop")
        val width = request.getInt("width")
        val height = request.getInt("height")
        val jpeg = request.getString("format") == "jpeg"
        val full = capture(request.getInt("display"))
        val owned = ArrayList<Bitmap>(3).apply { add(full) }
        try {
            val x = crop.getInt(0).coerceIn(0, full.width - 1)
            val y = crop.getInt(1).coerceIn(0, full.height - 1)
            val w = crop.getInt(2).coerceIn(1, full.width - x)
            val h = crop.getInt(3).coerceIn(1, full.height - y)
            var picture = full
            if (x != 0 || y != 0 || w != full.width || h != full.height) {
                picture = Bitmap.createBitmap(picture, x, y, w, h).also(owned::add)
            }
            if (width != w || height != h) {
                picture = Bitmap.createScaledBitmap(picture, width, height, true).also(owned::add)
            }
            val out = ByteArrayOutputStream()
            val format = if (jpeg) Bitmap.CompressFormat.JPEG else Bitmap.CompressFormat.PNG
            picture.compress(format, request.getInt("quality"), out)
            val shot = JSONObject()
                .put("width", picture.width)
                .put("height", picture.height)
                .put("source", JSONArray(listOf(x, y, w, h)))
            return shot to out.toByteArray()
        } finally {
            owned.forEach(Bitmap::recycle)
        }
    }

    /** The display as a software bitmap, waiting out Android's limit on how often. */
    private fun capture(display: Int): Bitmap {
        var code = 0
        for (attempt in 1..SCREENSHOT_TRIES) {
            val latch = CountDownLatch(1)
            // The screenshot, or [GIVEN_UP] once nobody waits for it.
            val taken = AtomicReference<Any?>()
            service.takeScreenshot(
                display,
                service.mainExecutor,
                object : AccessibilityService.TakeScreenshotCallback {
                    override fun onSuccess(screenshot: AccessibilityService.ScreenshotResult) {
                        // One that comes after the wait gave up gives its
                        // memory back here: nobody else would.
                        if (!taken.compareAndSet(null, screenshot)) screenshot.hardwareBuffer.close()
                        latch.countDown()
                    }

                    override fun onFailure(errorCode: Int) {
                        code = errorCode
                        latch.countDown()
                    }
                },
            )
            if (!latch.await(CALL_TIMEOUT_MS, TimeUnit.MILLISECONDS)) {
                (taken.getAndSet(GIVEN_UP) as? AccessibilityService.ScreenshotResult)?.hardwareBuffer?.close()
                throw CallFailure("timeout", "Android took no screenshot within 5 s")
            }
            (taken.get() as? AccessibilityService.ScreenshotResult)?.let { shot ->
                val buffer = shot.hardwareBuffer
                try {
                    val wrapped = Bitmap.wrapHardwareBuffer(buffer, shot.colorSpace)
                        ?: throw CallFailure("failed", "the screenshot could not be read")
                    try {
                        return wrapped.copy(Bitmap.Config.ARGB_8888, false)
                    } finally {
                        wrapped.recycle()
                    }
                } finally {
                    buffer.close()
                }
            }
            if (code != AccessibilityService.ERROR_TAKE_SCREENSHOT_INTERVAL_TIME_SHORT) break
            if (attempt < SCREENSHOT_TRIES) Thread.sleep(SCREENSHOT_INTERVAL_MS)
        }
        throw when (code) {
            AccessibilityService.ERROR_TAKE_SCREENSHOT_SECURE_WINDOW ->
                CallFailure("secure_desktop", "a secure window is on screen and Android takes no screenshot of it")
            AccessibilityService.ERROR_TAKE_SCREENSHOT_NO_ACCESSIBILITY_ACCESS ->
                CallFailure("permission_denied", "the accessibility service may not take screenshots")
            AccessibilityService.ERROR_TAKE_SCREENSHOT_INVALID_DISPLAY ->
                CallFailure("not_found", "no display $display")
            AccessibilityService.ERROR_TAKE_SCREENSHOT_INTERVAL_TIME_SHORT ->
                CallFailure("busy", "Android limits how often screenshots are taken; try again")
            else -> CallFailure("failed", "Android took no screenshot (error $code)")
        }
    }

    // ---- touches ----

    private fun path(points: JSONArray): Path {
        val path = Path()
        for (i in 0 until points.length()) {
            val point = points.getJSONArray(i)
            val x = point.getDouble(0).toFloat()
            val y = point.getDouble(1).toFloat()
            if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
            // A finger that stays put still needs a stroke Android accepts.
            if (points.length() == 1) path.lineTo(x, y)
        }
        return path
    }

    private fun gesture(request: JSONObject): JSONObject {
        requireUnlocked()
        val strokes = request.getJSONArray("strokes")
        val builder = GestureDescription.Builder()
        var end = 0L
        for (i in 0 until strokes.length()) {
            val stroke = strokes.getJSONObject(i)
            val start = stroke.getLong("start_ms")
            val duration = maxOf(1L, stroke.getLong("duration_ms"))
            builder.addStroke(GestureDescription.StrokeDescription(path(stroke.getJSONArray("points")), start, duration))
            end = maxOf(end, start + duration)
        }
        builder.setDisplayId(request.getInt("display"))
        dispatch(builder.build(), end)
        return done()
    }

    /** One finger, each segment continuing the last, so it can rest before it moves or lifts. */
    private fun touch(request: JSONObject): JSONObject {
        requireUnlocked()
        val segments = request.getJSONArray("segments")
        var previous: GestureDescription.StrokeDescription? = null
        for (i in 0 until segments.length()) {
            val segment = segments.getJSONObject(i)
            val path = path(segment.getJSONArray("points"))
            val duration = maxOf(1L, segment.getLong("duration_ms"))
            val more = i < segments.length() - 1
            val stroke = previous?.continueStroke(path, 0, duration, more)
                ?: GestureDescription.StrokeDescription(path, 0, duration, more)
            val gesture = GestureDescription.Builder()
                .addStroke(stroke)
                .setDisplayId(request.getInt("display"))
                .build()
            dispatch(gesture, duration)
            previous = stroke
        }
        return done()
    }

    /** Dispatches [gesture] and waits for it: a later one would cancel it. */
    private fun dispatch(gesture: GestureDescription, durationMs: Long) {
        val latch = CountDownLatch(1)
        var completed = false
        val began = SystemClock.uptimeMillis()
        val accepted = service.dispatchGesture(
            gesture,
            object : AccessibilityService.GestureResultCallback() {
                override fun onCompleted(gestureDescription: GestureDescription) {
                    completed = true
                    latch.countDown()
                }

                override fun onCancelled(gestureDescription: GestureDescription) {
                    latch.countDown()
                }
            },
            null,
        )
        if (!accepted) throw CallFailure("failed", "Android refused the gesture")
        if (!latch.await(durationMs + CALL_TIMEOUT_MS, TimeUnit.MILLISECONDS)) {
            throw CallFailure("timeout", "the gesture did not finish")
        }
        if (!completed) throw CallFailure("failed", "the gesture was cancelled: something else touched the screen")
        // What is typed next waits for the field under this touch.
        typing.touched(began, SystemClock.uptimeMillis())
    }

    /**
     * Back, Home and the other global actions are keys to an agent: refused
     * on a locked phone as its other keys are, and played onto a lit
     * screen. Locking the phone is never refused, and lights nothing.
     */
    private fun global(action: Int): JSONObject {
        if (action != AccessibilityService.GLOBAL_ACTION_LOCK_SCREEN) requireUnlocked()
        if (!service.performGlobalAction(action)) {
            throw CallFailure("failed", "Android did not do global action $action")
        }
        return done()
    }

    // ---- text and keys ----

    private fun text(typed: String): JSONObject {
        requireUnlocked()
        return done(typing.text(typed))
    }

    private fun key(code: Int, meta: Int): JSONObject {
        requireUnlocked()
        return done(typing.tap(code, meta))
    }

    // ---- windows and apps ----

    private fun label(packageName: String): String {
        if (packageName.isEmpty()) return ""
        return labels.getOrPut(packageName) {
            try {
                val manager = service.packageManager
                @Suppress("DEPRECATION")
                manager.getApplicationLabel(manager.getApplicationInfo(packageName, 0)).toString()
            } catch (_: PackageManager.NameNotFoundException) {
                ""
            }
        }
    }

    fun windowJson(window: AccessibilityWindowInfo): JSONObject {
        val bounds = Rect()
        window.getBoundsInScreen(bounds)
        val packageName = window.root?.packageName?.toString().orEmpty()
        return JSONObject()
            .put("id", window.id)
            .put("type", window.type)
            .put("layer", window.layer)
            .put("title", window.title?.toString().orEmpty())
            .put("package", packageName)
            .put("label", label(packageName))
            .put("bounds", JSONArray(listOf(bounds.left, bounds.top, bounds.right, bounds.bottom)))
            .put("active", window.isActive)
            .put("focused", window.isFocused)
            .put("display", window.displayId)
    }

    private fun windows(): JSONObject {
        val list = JSONArray()
        for (window in service.windows) list.put(windowJson(window))
        return JSONObject().put("windows", list)
    }

    /** A launchable app whose label is [name]: the exact one first, else one containing it. */
    private fun packageNamed(name: String): String? {
        val launcher = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        @Suppress("DEPRECATION")
        val apps = service.packageManager.queryIntentActivities(launcher, 0)
        val labelled = apps.map { it.activityInfo.packageName to it.loadLabel(service.packageManager).toString() }
        return labelled.firstOrNull { it.second.equals(name, ignoreCase = true) }?.first
            ?: labelled.firstOrNull { it.second.contains(name, ignoreCase = true) }?.first
    }

    private fun launch(target: String): JSONObject {
        val manager = service.packageManager
        val (intent, packageName) = if (target.contains("://")) {
            Intent(Intent.ACTION_VIEW, Uri.parse(target)) to null
        } else {
            val found = if (manager.getLaunchIntentForPackage(target) != null) target else packageNamed(target)
            val intent = found?.let(manager::getLaunchIntentForPackage)
                ?: throw CallFailure("not_found", "no app $target is installed")
            intent to found
        }
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED)
        try {
            service.startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            throw CallFailure("not_found", "nothing on the phone opens $target")
        }
        return JSONObject().put("package", packageName ?: JSONObject.NULL)
    }

    companion object {
        const val CALL_TIMEOUT_MS = 5000L
        const val SCREENSHOT_TRIES = 4

        /** A little over Android's 333 ms between an accessibility service's screenshots. */
        const val SCREENSHOT_INTERVAL_MS = 350L

        /** How long a dark screen is given to light before an agent's action is played. */
        const val WAKE_WAIT_MS = 1500L

        /** In place of a screenshot nobody waits for any more. */
        private val GIVEN_UP = Any()
    }
}
