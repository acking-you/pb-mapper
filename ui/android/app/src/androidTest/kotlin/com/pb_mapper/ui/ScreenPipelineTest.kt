package com.pb_mapper.ui

import android.graphics.Color
import android.graphics.Paint
import android.graphics.SurfaceTexture
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.view.Surface
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.After
import kotlin.math.abs
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

/**
 * The phone's screen pipeline on Android itself: a picture in the external
 * texture, drawn by [ScreenGl] into a [ScreenEncoder]'s input surface, comes
 * out as Annex B units with the sample times it was given, and a still read
 * back shows it the right way up. The picture is drawn into the texture's
 * surface here, where the app mirrors the display into it.
 *
 * Instrumented: EGL and MediaCodec exist only on a device. CI runs it on an
 * emulator, with Android's software encoder.
 */
@RunWith(AndroidJUnit4::class)
class ScreenPipelineTest {
    /** One unit the encoder handed over, copied as the bridge copies it. */
    private class Handed(val bytes: ByteArray, val ptsUs: Long, val config: Boolean)

    private class Sink : EncodedSink {
        val units = LinkedBlockingQueue<Handed>()
        val failures = ConcurrentLinkedQueue<String>()

        override fun unit(buffer: ByteBuffer, offset: Int, size: Int, ptsUs: Long, config: Boolean) {
            // The bridge reads a unit by its address: it must be direct.
            if (!buffer.isDirect) failures.add("a unit's buffer is not direct")
            val bytes = ByteArray(size)
            buffer.duplicate().apply { position(offset) }.get(bytes)
            units.add(Handed(bytes, ptsUs, config))
        }

        override fun failed(message: String) {
            failures.add(message)
        }
    }

    private lateinit var callbackThread: HandlerThread
    private lateinit var callbacks: Handler
    private lateinit var gl: ScreenGl
    private lateinit var texture: SurfaceTexture
    private lateinit var surface: Surface
    private val matrix = FloatArray(16)

    @Before
    fun setUp() {
        callbackThread = HandlerThread("test-encoder").apply { start() }
        callbacks = Handler(callbackThread.looper)
        gl = ScreenGl()
        texture = SurfaceTexture(gl.texture)
        texture.setDefaultBufferSize(WIDTH, HEIGHT)
        surface = Surface(texture)
    }

    @After
    fun tearDown() {
        surface.release()
        texture.release()
        gl.close()
        callbackThread.quitSafely()
    }

    /**
     * Draws the test picture where the display would be mirrored: red above,
     * blue below, and a green square in the top left corner. Latched into
     * the texture when this returns.
     */
    private fun picture() {
        val arrived = CountDownLatch(1)
        texture.setOnFrameAvailableListener({ arrived.countDown() }, callbacks)
        val canvas = surface.lockCanvas(null)
        val paint = Paint()
        canvas.drawColor(Color.BLUE)
        paint.color = Color.RED
        canvas.drawRect(0f, 0f, WIDTH.toFloat(), HEIGHT / 2f, paint)
        paint.color = Color.GREEN
        canvas.drawRect(0f, 0f, CORNER.toFloat(), CORNER.toFloat(), paint)
        surface.unlockCanvasAndPost(canvas)
        assertTrue("the picture reached the texture", arrived.await(10, TimeUnit.SECONDS))
        texture.updateTexImage()
        texture.getTransformMatrix(matrix)
    }

    /** The colour of the pixel at ([x], [y]) of RGBA rows [width] wide, as a `Color` int. */
    private fun pixel(pixels: ByteBuffer, width: Int, x: Int, y: Int): Int {
        val at = (y * width + x) * 4
        fun channel(offset: Int) = pixels.get(at + offset).toInt() and 0xff
        return Color.rgb(channel(0), channel(1), channel(2))
    }

    /** [actual] is [expected], give or take what a 5:6:5 buffer or a filter's edge costs. */
    private fun assertColour(expected: Int, actual: Int) {
        val close = abs(Color.red(expected) - Color.red(actual)) <= TOLERANCE &&
            abs(Color.green(expected) - Color.green(actual)) <= TOLERANCE &&
            abs(Color.blue(expected) - Color.blue(actual)) <= TOLERANCE
        assertTrue("expected #${Integer.toHexString(expected)}, read #${Integer.toHexString(actual)}", close)
    }

    /** Whether [bytes], Annex B, holds a NAL unit of H.264 type [type]. */
    private fun hasNal(bytes: ByteArray, type: Int): Boolean {
        for (index in 0 until bytes.size - 3) {
            val start = bytes[index].toInt() == 0 && bytes[index + 1].toInt() == 0 && bytes[index + 2].toInt() == 1
            if (start && bytes[index + 3].toInt() and 0x1f == type) return true
        }
        return false
    }

    /**
     * A still shows the picture from its top down, and a crop is the part
     * asked for: what the host's JPEG and an agent's screenshot rest on.
     */
    @Test
    fun aStillIsReadTopDownAndCroppedAsAsked() {
        picture()
        val whole = gl.read(matrix, 0f, 0f, 1f, 1f, WIDTH, HEIGHT)
        assertColour(Color.GREEN, pixel(whole, WIDTH, CORNER / 2, CORNER / 2))
        assertColour(Color.RED, pixel(whole, WIDTH, WIDTH - 8, HEIGHT / 4))
        assertColour(Color.BLUE, pixel(whole, WIDTH, WIDTH / 2, HEIGHT * 3 / 4))

        // The lower half alone, at half its size: blue throughout.
        val lower = gl.read(matrix, 0f, 0.5f, 1f, 1f, WIDTH / 2, HEIGHT / 4)
        assertColour(Color.BLUE, pixel(lower, WIDTH / 2, 4, 4))
        assertColour(Color.BLUE, pixel(lower, WIDTH / 2, WIDTH / 2 - 4, HEIGHT / 4 - 4))
        // The left half of the upper half: the corner is in it, and no blue.
        val corner = gl.read(matrix, 0f, 0f, 0.5f, 0.5f, WIDTH / 2, HEIGHT / 2)
        assertColour(Color.GREEN, pixel(corner, WIDTH / 2, CORNER / 2, CORNER / 2))
        assertColour(Color.RED, pixel(corner, WIDTH / 2, WIDTH / 2 - 16, HEIGHT / 2 - 16))
    }

    /**
     * Each picture drawn into the encoder comes out as an Annex B unit with
     * the sample time it was drawn with, the first a keyframe with its
     * parameter sets, and a keyframe asked for later comes too: what the
     * host's video source rests on.
     */
    @Test
    fun picturesDrawnIntoTheEncoderComeOutWithTheirSampleTimes() {
        picture()
        val choices = ScreenEncoder.encoders(MediaFormat.MIMETYPE_VIDEO_AVC, WIDTH, HEIGHT)
        assertTrue("this Android has an H.264 encoder for the size", choices.any { it.first.sizeSupported })
        val sink = Sink()
        val encoder = ScreenEncoder.open(false, WIDTH, HEIGHT, 2_000_000, 30, callbacks, sink)
        val window = gl.window(encoder.inputSurface)
        try {
            val submitted = ArrayList<Long>()
            val pictures = ArrayList<Handed>()
            var sets = false
            fun collect(timeoutMs: Long) {
                while (true) {
                    val unit = sink.units.poll(timeoutMs, TimeUnit.MILLISECONDS) ?: return
                    assertTrue("a unit is Annex B", unit.bytes.size > 4 && hasStartCode(unit.bytes))
                    sets = sets || hasNal(unit.bytes, SPS)
                    if (!unit.config) pictures.add(unit)
                }
            }
            for (index in 0 until PICTURES) {
                val ptsUs = 1_000L + index * 33_333L
                // Past the first few, ask for a keyframe once.
                if (index == KEYFRAME_AT) encoder.requestKeyframe()
                gl.present(window, matrix, WIDTH, HEIGHT, ptsUs * 1000)
                submitted.add(ptsUs)
                collect(40)
            }
            val deadline = System.currentTimeMillis() + 10_000
            while (pictures.size < PICTURES && System.currentTimeMillis() < deadline) collect(200)

            assertTrue(sink.failures.toString(), sink.failures.isEmpty())
            assertEquals("every picture came out, in order, with its sample time", submitted, pictures.map { it.ptsUs })
            assertTrue("the parameter sets came", sets)
            assertTrue("the first picture is a keyframe", hasNal(pictures.first().bytes, IDR))
            // None comes on a timer, so a second one is the one asked for,
            // whichever picture the encoder had reached by then.
            val keyframes = pictures.count { hasNal(it.bytes, IDR) }
            assertEquals("the keyframe asked for came, and no other", 2, keyframes)
            assertTrue(encoder.name.isNotEmpty())
        } finally {
            gl.release(window)
            encoder.release()
        }
    }

    private fun hasStartCode(bytes: ByteArray): Boolean =
        bytes[0].toInt() == 0 && bytes[1].toInt() == 0 && (bytes[2].toInt() == 1 || (bytes[2].toInt() == 0 && bytes[3].toInt() == 1))

    private companion object {
        const val WIDTH = 480
        const val HEIGHT = 640
        const val CORNER = 64
        const val PICTURES = 12
        const val KEYFRAME_AT = 6
        const val SPS = 7
        const val IDR = 5
        const val TOLERANCE = 12
    }
}
