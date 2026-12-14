package com.pb_mapper.ui

import android.app.UiAutomation
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.hardware.display.DisplayManager
import android.os.ParcelFileDescriptor
import android.os.PowerManager
import android.os.SystemClock
import android.util.DisplayMetrics
import android.util.Log
import android.view.Display
import android.view.MotionEvent
import android.view.WindowManager
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import kotlin.math.abs
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

/**
 * This phone as a host, end to end, on Android itself: the app's two
 * services as Android runs them, the JNI, the bridge and thread C, with a
 * viewer and an agent played inside the app (`PhoneProbe`, `pb-mapper-phone-probe`)
 * against a screen the test puts up ([ProbeActivity]).
 *
 * The owner's part is done over the shell, as only a test may: the consent
 * to share the screen is given by an app-op, and the accessibility service
 * is turned on in the settings. CI runs it on an emulator, with Android's
 * software encoder. It skips where the native library was not built with
 * `--features phone-probe`, unless the run says the library must have it
 * (`requireProbe=true`, as CI's does), where that is a failure.
 */
@RunWith(AndroidJUnit4::class)
class PhoneEndToEndTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context: Context = instrumentation.targetContext
    private val power = context.getSystemService(PowerManager::class.java)
    private var automation: UiAutomation? = null
    private var activity: ProbeActivity? = null

    /** Whether this build's native library has the probe. */
    private fun probed(): Boolean = try {
        PhoneProbe.picture()
        true
    } catch (_: LinkageError) {
        false
    }

    private fun shell(command: String): String {
        val automation = checkNotNull(automation)
        return ParcelFileDescriptor.AutoCloseInputStream(automation.executeShellCommand(command)).use {
            it.readBytes().toString(Charsets.UTF_8)
        }
    }

    private fun await(what: String, timeoutMs: Long, done: () -> Boolean) {
        val began = SystemClock.elapsedRealtime()
        val deadline = began + timeoutMs
        while (!done()) {
            assertTrue("no $what within $timeoutMs ms", SystemClock.elapsedRealtime() < deadline)
            Thread.sleep(50)
        }
        note("$what after ${SystemClock.elapsedRealtime() - began} ms")
    }

    /** A line in the run's log, which CI prints: where a test's time went. */
    private fun note(what: String) {
        Log.i(TAG, what)
    }

    @Before
    fun setUp() {
        val missing = "the native library was not built with --features phone-probe"
        if (InstrumentationRegistry.getArguments().getString("requireProbe") == "true") {
            assertTrue(missing, probed())
        }
        assumeTrue(missing, probed())
        // Other accessibility services keep running beside the test's own
        // connection: the app's is what is under test.
        automation = instrumentation.getUiAutomation(UiAutomation.FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES)
        val name = context.packageName
        shell("input keyevent KEYCODE_WAKEUP")
        shell("wm dismiss-keyguard")
        // What the owner grants: the consent to share the screen, without
        // Android's dialog, and the accessibility service.
        shell("appops set $name PROJECT_MEDIA allow")
        shell("settings put secure enabled_accessibility_services $name/${PhoneAccessibilityService::class.java.name}")
        shell("settings put secure accessibility_enabled 1")
        await("accessibility service", 30_000) { PhoneAccessibilityService.connected }
        val intent = Intent(context, ProbeActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        activity = instrumentation.startActivitySync(intent) as ProbeActivity
        // After wake the main thread can be idle while Android still
        // presents a black frame. Check the display independently before
        // asking the application for its first picture.
        await("visible probe window", 10_000) {
            val screen = automation?.takeScreenshot() ?: return@await false
            try {
                red(topSample(screen))
            } finally {
                screen.recycle()
            }
        }
        note("set up")
    }

    @After
    fun tearDown() {
        if (automation == null) return
        note("tearing down")
        ScreenShareService.stop(context)
        activity?.let { shown -> instrumentation.runOnMainSync { shown.finish() } }
        shell("settings delete secure enabled_accessibility_services")
        shell("input keyevent KEYCODE_WAKEUP")
        shell("wm dismiss-keyguard")
        note("torn down")
    }

    /** The display's size in physical pixels, as the host's geometry is. */
    private fun display(): Pair<Int, Int> {
        val metrics = DisplayMetrics()
        @Suppress("DEPRECATION")
        context.getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY).getRealMetrics(metrics)
        return metrics.widthPixels to metrics.heightPixels
    }

    /** Give Android's consent and start the screen-share service on it. */
    private fun share() {
        val shown = checkNotNull(activity)
        val answered = CountDownLatch(1)
        var attached = false
        instrumentation.runOnMainSync {
            shown.share {
                attached = it
                answered.countDown()
            }
        }
        assertTrue("Android answered the consent to share", answered.await(30, TimeUnit.SECONDS))
        assertTrue("the screen-share service attached", attached)
        note("screen shared")
    }

    private fun ok(answer: String): JSONObject {
        val json = JSONObject(answer)
        assertTrue(answer, json.has("ok"))
        return json.getJSONObject("ok")
    }

    /**
     * One session of the probe's ([request], a `Session` of `pb-mapper-phone-probe`)
     * whose controlling viewer stays until [played] holds: the phone has
     * played what the viewer sent by then. A viewer that left sooner would
     * take its input with it, since nothing a controller asked for plays
     * after it is gone. The session's report.
     */
    private fun session(request: JSONObject, what: String, played: () -> Boolean): JSONObject {
        val answer = AtomicReference<String>()
        val running = thread(name = "probe-session") {
            answer.set(PhoneProbe.session(request.put("stay", true).toString()))
        }
        try {
            await(what, 15_000, played)
        } finally {
            PhoneProbe.leave()
            val left = SystemClock.elapsedRealtime()
            running.join(60_000)
            note("the session ended ${SystemClock.elapsedRealtime() - left} ms after its viewer was told to leave")
        }
        return ok(checkNotNull(answer.get()) { "the probe's session did not end" })
    }

    /** Whether a tap landed and lifted at ([x], [y]), after the first [after] touches. */
    private fun tapSeen(after: Int, x: Int, y: Int): Boolean {
        fun near(touch: ProbeActivity.Touch) = abs(touch.x - x) <= 2 && abs(touch.y - y) <= 2
        val touches = checkNotNull(activity).touches.drop(after)
        val down = touches.indexOfFirst { it.action == MotionEvent.ACTION_DOWN && near(it) }
        return down >= 0 && touches.drop(down).any { it.action == MotionEvent.ACTION_UP && near(it) }
    }

    /** A tap landed and lifted at ([x], [y]), after the first [after] touches. */
    private fun tapped(after: Int, x: Int, y: Int) {
        await("tap at $x, $y", 10_000) { tapSeen(after, x, y) }
        val seen = checkNotNull(activity).touches.drop(after).map { it.action }
        assertTrue("the finger was lifted, not cancelled: $seen", MotionEvent.ACTION_CANCEL !in seen)
    }

    private fun topSample(screen: Bitmap) = screen.getPixel(screen.width / 2, screen.height * 12 / 100)

    private fun red(pixel: Int) = Color.red(pixel) > 170 && Color.green(pixel) < 90 && Color.blue(pixel) < 90

    /** The last picture the probe took shows [ProbeActivity] the right way up: red above, blue below. */
    private fun assertPictureOfTheProbe(): Bitmap {
        val bytes = PhoneProbe.picture()
        assertNotNull("a picture was taken", bytes)
        val picture = BitmapFactory.decodeByteArray(bytes, 0, bytes!!.size)
        assertNotNull("the picture decodes", picture)
        val above = topSample(picture)
        val below = picture.getPixel(picture.width / 2, picture.height * 80 / 100)
        assertTrue("red above: #${Integer.toHexString(above)}", red(above))
        assertTrue(
            "blue below: #${Integer.toHexString(below)}",
            Color.blue(below) > 170 && Color.red(below) < 90 && Color.green(below) < 90,
        )
        return picture
    }

    /**
     * A viewer is sent the shared screen as H.264 from a keyframe on, at the
     * display's shape, is told it controls an Android host, and its tap is a
     * finger's on the phone; a viewer without a decoder is sent a JPEG of
     * the screen the right way up.
     */
    @Test
    fun aViewerWatchesAndTapsThePhone() {
        share()
        val (width, height) = display()
        val (tapX, tapY) = width / 2 to height / 5
        val before = checkNotNull(activity).touches.size
        val request = JSONObject()
            .put("directory", context.filesDir.path)
            .put("tap", JSONArray().put(tapX).put(tapY))
            .put("units", 20)
            .put("wait_ms", 30_000)
        val report = session(request, "tap at $tapX, $tapY") { tapSeen(before, tapX, tapY) }

        assertEquals("android", report.getString("host_os"))
        assertEquals(width, report.getJSONArray("display").getInt(0))
        assertEquals(height, report.getJSONArray("display").getInt(1))
        assertTrue(report.toString(), report.getBoolean("controlling"))

        val video = report.getJSONObject("video")
        assertTrue("pictures came: $video", video.getLong("units") >= 5)
        val first = video.getJSONObject("first")
        assertEquals("h264", first.getString("codec"))
        assertTrue("the stream starts at a keyframe: $first", first.getBoolean("keyframe"))
        // The display's shape, within what the encoder's alignment costs.
        val shape = first.getDouble("width") / first.getDouble("height")
        assertEquals(width.toDouble() / height, shape, 0.03)

        tapped(before, tapX, tapY)

        val still = report.getJSONObject("still")
        assertTrue("a still came: $still", still.getLong("units") >= 1)
        assertEquals("jpeg", still.getJSONObject("first").getString("codec"))
        assertPictureOfTheProbe()

        // The host is gone, and the screen share with it.
        await("screen share to stop", 10_000) { !ScreenShareService.sharing }
    }

    /**
     * What a controlling viewer types right after it taps a field goes into
     * that field: the text waits for the tap to be played and for the field
     * to take its focus.
     */
    @Test
    fun aViewerTypesIntoTheFieldItTaps() {
        share()
        val shown = checkNotNull(activity)
        val (x, y) = fieldMiddle()
        val request = JSONObject()
            .put("directory", context.filesDir.path)
            .put("tap", JSONArray().put(x).put(y))
            .put("text", TYPED)
            .put("units", 1)
            .put("wait_ms", 30_000)
        session(request, "typed text") {
            var text = ""
            instrumentation.runOnMainSync { text = shown.field.text.toString() }
            text == TYPED
        }
    }

    /** The middle of the probe's text field, in the display's pixels. */
    private fun fieldMiddle(): Pair<Int, Int> {
        val shown = checkNotNull(activity)
        val corner = IntArray(2)
        var middle = 0 to 0
        instrumentation.runOnMainSync {
            shown.field.getLocationOnScreen(corner)
            middle = corner[0] + shown.field.width / 2 to corner[1] + shown.field.height / 2
        }
        return middle
    }

    /**
     * An agent sees the screen through the accessibility service, taps it,
     * and types into the field it tapped.
     */
    @Test
    fun anAgentSeesAndWorksThePhone() {
        val shown = checkNotNull(activity)
        val (width, height) = display()
        val info = ok(PhoneProbe.computer("info", "{}"))
        assertTrue(info.toString(), info.getBoolean("accessibility"))
        assertTrue(info.toString(), info.getJSONArray("displays").length() >= 1)

        val shot = ok(PhoneProbe.computer("screenshot", """{"max_size":0}"""))
        assertTrue(shot.toString(), shot.getLong("bytes") > 0)
        val picture = assertPictureOfTheProbe()
        assertEquals(width, picture.width)
        assertEquals(height, picture.height)

        fun point(x: Int, y: Int) = JSONObject().put("x", x).put("y", y)
        fun input(vararg actions: JSONObject) =
            ok(PhoneProbe.computer("input", JSONObject().put("actions", JSONArray(actions.toList())).toString()))

        val (tapX, tapY) = width / 3 to height / 6
        val before = shown.touches.size
        input(JSONObject().put("kind", "click").put("at", point(tapX, tapY)))
        tapped(before, tapX, tapY)

        // The field is tapped for its focus and typed into at once: the
        // text waits for the field, not the agent.
        val middle = fieldMiddle()
        input(
            JSONObject().put("kind", "click").put("at", point(middle.first, middle.second)),
            JSONObject().put("kind", "type").put("text", TYPED),
        )
        await("typed text", 10_000) {
            var text = ""
            instrumentation.runOnMainSync { text = shown.field.text.toString() }
            text == TYPED
        }
    }

    /** A dark screen is lit by the activity that turns it on, and by [PhoneScreen]. */
    @Test
    fun aDarkScreenIsLit() {
        fun sleep() {
            shell("input keyevent KEYCODE_SLEEP")
            await("screen to sleep", 15_000) { !power.isInteractive }
        }
        sleep()
        context.startActivity(WakeActivity.intent(context))
        await("screen lit by the wake activity", 15_000) { power.isInteractive }

        sleep()
        assertTrue("the screen is lit for a viewer", PhoneScreen(context).awake(15_000))
    }

    /**
     * A shared phone stays awake with nobody watching it: its screen does
     * not time out, which would lock the phone and, on newer Android, end
     * the share. Once nothing is shared the screen sleeps as it did.
     */
    @Test
    fun aSharedPhoneStaysAwake() {
        val shown = checkNotNull(activity)
        val timeout = setting("system", "screen_off_timeout", "$SCREEN_TIMEOUT_MS")
        // An emulator is always charging, and may be set to stay on then.
        val stayOn = setting("global", "stay_on_while_plugged_in", "0")
        try {
            share()
            // The probe's window holds the screen on for the other tests:
            // here the share alone may.
            instrumentation.runOnMainSync {
                shown.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
            // Nothing is to happen for longer than the timeout: there is no
            // event to wait for.
            Thread.sleep(SCREEN_TIMEOUT_MS + 6_000)
            assertTrue("the shared screen stayed on", power.isInteractive)

            ScreenShareService.stop(context)
            await("screen share to stop", 10_000) { !ScreenShareService.sharing }
            await("screen to sleep once nothing is shared", SCREEN_TIMEOUT_MS + 20_000) { !power.isInteractive }
        } finally {
            setting("system", "screen_off_timeout", timeout)
            setting("global", "stay_on_while_plugged_in", stayOn)
        }
    }

    /** Set a setting to [value] (deleted when null): what it was. */
    private fun setting(namespace: String, key: String, value: String?): String? {
        val was = shell("settings get $namespace $key").trim().takeUnless { it.isEmpty() || it == "null" }
        if (value == null) shell("settings delete $namespace $key") else shell("settings put $namespace $key $value")
        return was
    }

    private companion object {
        const val TYPED = "pb-mapper 42"
        const val TAG = "PbMapperTest"

        /** The shortest screen timeout Android takes. */
        const val SCREEN_TIMEOUT_MS = 10_000L
    }
}
