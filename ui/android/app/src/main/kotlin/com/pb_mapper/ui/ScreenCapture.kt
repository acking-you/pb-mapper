package com.pb_mapper.ui

import android.annotation.TargetApi
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.SurfaceTexture
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaFormat
import android.opengl.EGLSurface
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.util.DisplayMetrics
import android.util.Log
import android.view.Display
import android.view.Surface
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import org.json.JSONObject

/**
 * The phone's screen as the host's video: the display, mirrored by the
 * owner's consent ([virtualDisplay]) into a texture, drawn into a hardware
 * encoder one picture for each of the host's submits ([ScreenGl],
 * [ScreenEncoder]).
 *
 * One thread owns the GL context and does every command ([CaptureLoop]);
 * the mirrored display's arrivals and the encoder's output come on a second
 * one and go straight to Rust. While no encoder is open, and while every
 * viewer is paused, the display is not mirrored at all, so a phone that is
 * shared but not watched pays nothing for it.
 *
 * A screen that is off composes nothing. A viewer who opens on one is lit
 * the screen where Android allows ([PhoneScreen.wake]); where it stays dark
 * the host is still given a picture, a black one, rather than left to take
 * the missing picture for a failure.
 *
 * [onAttached] is called once, on the capture thread: true when the session
 * is attached and the host may start, false when the screen share could not
 * be set up; never for a capture that was stopped before it attached.
 * [onEnded] is called once the thread is done, when the host let go of the
 * session or [stop] was called.
 */
@TargetApi(Build.VERSION_CODES.R)
internal class ScreenCapture(
    context: Context,
    /** Made by the owner's consent, mirroring nowhere yet. */
    private val virtualDisplay: VirtualDisplay,
    private val api: CaptureApi,
    private val screen: PhoneScreen,
    private val onAttached: (Boolean) -> Unit,
    private val onEnded: () -> Unit,
) : CapturePipeline {
    private val thread = Thread(::run, "pb-mapper-capture")
    private val callbackThread = HandlerThread("pb-mapper-encoder", Process.THREAD_PRIORITY_DISPLAY)
    private lateinit var callbacks: Handler
    private val displays = context.getSystemService(DisplayManager::class.java)

    @Volatile private var session = 0L
    @Volatile private var loop: CaptureLoop? = null
    @Volatile private var stopped = false

    /**
     * Held to stop and to attach: a capture stopped before it attached
     * never attaches. Its session would take the place of one started
     * after it, and end that one when this thread let go of its own.
     */
    private val attaching = Any()

    /** Pictures the mirrored display composed so far. */
    private val frames = AtomicLong()
    private val frameLock = ReentrantLock()
    private val frameArrived = frameLock.newCondition()

    // The capture thread's own from here on.
    private lateinit var gl: ScreenGl
    private lateinit var texture: SurfaceTexture
    private lateinit var surface: Surface
    private var encoder: ScreenEncoder? = null
    private var window: EGLSurface? = null
    private var epoch = 0L
    private var width = 0
    private var height = 0
    private var mirrored = false
    private var mirrorWidth = 0
    private var mirrorHeight = 0

    /** [frames] when the display was last given the texture to mirror into. */
    private var framesAtMirror = 0L
    private val matrix = FloatArray(16)

    /** The epoch of the encoder that is open, 0 for none: read on the callback thread. */
    private val openEpoch = AtomicLong()

    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) = Unit
        override fun onDisplayRemoved(displayId: Int) = Unit
        override fun onDisplayChanged(displayId: Int) {
            if (displayId != Display.DEFAULT_DISPLAY || session == 0L) return
            val now = geometry()
            api.geometry(session, now.width, now.height, now.rotation, now.densityDpi, now.refreshMilliHz)
        }
    }

    fun start() {
        callbackThread.start()
        callbacks = Handler(callbackThread.looper)
        thread.start()
    }

    /** Stops the capture: detaching wakes the loop's pull at once. */
    fun stop() {
        val attached = synchronized(attaching) {
            stopped = true
            session
        }
        loop?.running = false
        if (attached != 0L) api.detach(attached)
    }

    private fun run() {
        var attached = false
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_DISPLAY)
            gl = ScreenGl()
            val display = geometry()
            // Asked of Android before the lock is taken: listing the
            // encoders takes a while, and a stop must not wait for it.
            val info = describe(display)
            val taken = synchronized(attaching) {
                if (stopped) null else api.attach(info).also { session = it }
            }
            // Stopped while it was setting up: nothing attaches, and
            // whoever stopped it has said so already.
            if (taken == null) return
            check(taken != 0L) { "the native bridge took no session" }
            displays.registerDisplayListener(displayListener, callbacks)
            attached = true
            onAttached(true)
            val commands = CaptureLoop(api, taken, this).also { loop = it }
            // A stop that came before the loop was there is seen here.
            if (!stopped) commands.run()
        } catch (failure: Throwable) {
            Log.e(TAG, "the screen share stopped", failure)
            if (!attached) onAttached(false)
        } finally {
            release()
            onEnded()
        }
    }

    /** The mirrored display composed a picture: on the callback thread. */
    private fun arrived(source: SurfaceTexture) {
        frameLock.withLock {
            // A callback queued before a resize belongs to the old surface.
            if (source !== texture) return
            frames.incrementAndGet()
            frameArrived.signalAll()
        }
        val attached = session
        if (attached != 0L) api.frame(attached)
    }

    // ---- the host's commands, on the capture thread ----

    override fun open(epoch: Long, hevc: Boolean, width: Int, height: Int, bitrate: Int, fps: Int) {
        closeEncoder()
        val sink = object : EncodedSink {
            override fun unit(buffer: ByteBuffer, offset: Int, size: Int, ptsUs: Long, config: Boolean) {
                api.unit(session, epoch, buffer, offset, size, ptsUs, config)
            }
            override fun failed(message: String) = api.failed(session, epoch, PhoneNative.FAILED_ENCODER, message)
        }
        val built = try {
            ScreenEncoder.open(hevc, width, height, bitrate, fps, callbacks, sink)
        } catch (refused: EncoderPlan.SizeUnsupported) {
            api.openFailed(session, epoch, PhoneNative.FAILED_SIZE, refused.message ?: "size not supported")
            return
        } catch (failure: Exception) {
            api.openFailed(session, epoch, PhoneNative.FAILED_ENCODER, failure.message ?: failure.javaClass.simpleName)
            return
        }
        try {
            window = gl.window(built.inputSurface)
            mirror(width, height)
        } catch (failure: Exception) {
            runCatching { unmirror() }
            runCatching { window?.let(gl::release) }
            window = null
            built.release()
            api.openFailed(session, epoch, PhoneNative.FAILED_CAPTURE, failure.message ?: failure.javaClass.simpleName)
            return
        }
        encoder = built
        this.epoch = epoch
        this.width = width
        this.height = height
        openEpoch.set(epoch)
        // A viewer arrived: a dark screen is lit.
        screen.wake()
        api.opened(session, epoch, built.name, built.hardware)
        announceDark(epoch)
    }

    /**
     * A screen that stays dark composes nothing for the newly mirrored
     * display: once that has shown, the host is told of a picture all the
     * same, and is drawn a black one ([dark]).
     */
    private fun announceDark(epoch: Long) {
        val before = framesAtMirror
        callbacks.postDelayed({
            val attached = session
            if (attached != 0L && openEpoch.get() == epoch && frames.get() == before) api.frame(attached)
        }, FIRST_PICTURE_MS)
    }

    /** The display composed nothing since it was mirrored, and its screen is off. */
    private fun dark() = frames.get() == framesAtMirror && !screen.interactive

    override fun close() = closeEncoder()

    /**
     * The encoder goes, and the display is mirrored no more. Every step is
     * taken whatever became of the one before: a GL that failed must not
     * keep the codec. The first failure is the one thrown.
     */
    private fun closeEncoder() {
        openEpoch.set(0)
        val steps = listOf(
            runCatching { unmirror() },
            runCatching { window?.let(gl::release) }.also { window = null },
            runCatching { encoder?.release() }.also { encoder = null },
        )
        steps.firstNotNullOfOrNull { it.exceptionOrNull() }?.let { throw it }
    }

    override fun rate(bitrate: Int) {
        try {
            encoder?.setBitrate(bitrate)
        } catch (failure: Exception) {
            api.failed(session, epoch, PhoneNative.FAILED_ENCODER, failure.message ?: "the bitrate was refused")
        }
    }

    override fun pause(paused: Boolean) {
        if (encoder == null) return
        try {
            if (paused) {
                unmirror()
            } else {
                mirror(width, height)
                screen.wake()
                announceDark(epoch)
            }
        } catch (failure: Exception) {
            api.failed(session, epoch, PhoneNative.FAILED_CAPTURE, failure.message ?: "the display is not mirrored")
        }
    }

    override fun submit(ptsUs: Long, keyframe: Boolean) {
        val encoder = encoder ?: return
        val window = window ?: return
        try {
            gl.makeCurrent(window)
            texture.updateTexImage()
            texture.getTransformMatrix(matrix)
            if (keyframe) encoder.requestKeyframe()
            if (dark()) {
                gl.blank(window, ptsUs * 1000)
            } else {
                gl.present(window, matrix, width, height, ptsUs * 1000)
            }
        } catch (failure: Exception) {
            api.failed(session, epoch, PhoneNative.FAILED_CAPTURE, failure.message ?: "the picture was not drawn")
        }
    }

    override fun still(id: Long, x: Int, y: Int, cropWidth: Int, cropHeight: Int, width: Int, height: Int, quality: Int) {
        try {
            // Whoever asks for a picture is shown the screen: a dark one is
            // lit, as for a viewer that is sent video, and a later picture
            // shows it.
            screen.wakeForPicture()
            val display = geometry()
            // With no encoder open the display is not mirrored: mirror it for
            // this one picture, at its own size, and stop mirroring whatever
            // becomes of the picture, a display that gave none included.
            val borrowed = !mirrored
            try {
                if (borrowed) {
                    mirror(display.width, display.height)
                    // A screen that is off gives none: its picture is black.
                    val composed = awaitFrame(framesAtMirror)
                    check(composed || !screen.interactive) { "the display gave no picture" }
                }
                val outWidth = width.coerceIn(1, MAX_STILL_SIDE)
                val outHeight = height.coerceIn(1, MAX_STILL_SIDE)
                // A new bitmap is black, which is what a dark screen shows.
                val bitmap = Bitmap.createBitmap(outWidth, outHeight, Bitmap.Config.ARGB_8888)
                try {
                    if (dark()) {
                        bitmap.eraseColor(Color.BLACK)
                    } else {
                        texture.updateTexImage()
                        texture.getTransformMatrix(matrix)
                        val pixels = gl.read(
                            matrix,
                            x.toFloat() / display.width,
                            y.toFloat() / display.height,
                            (x + cropWidth).toFloat() / display.width,
                            (y + cropHeight).toFloat() / display.height,
                            outWidth,
                            outHeight,
                        )
                        bitmap.copyPixelsFromBuffer(pixels)
                    }
                    val out = ByteArrayOutputStream()
                    check(bitmap.compress(Bitmap.CompressFormat.JPEG, quality.coerceIn(1, 100), out)) {
                        "the picture did not encode"
                    }
                    api.still(session, id, out.toByteArray(), null)
                } finally {
                    bitmap.recycle()
                }
            } finally {
                if (borrowed) unmirror()
            }
        } catch (failure: Exception) {
            api.still(session, id, null, failure.message ?: failure.javaClass.simpleName)
        }
    }

    // ---- the mirrored display ----

    /** Mirror the display into the texture at [width] x [height]; a picture follows at once. */
    private fun mirror(width: Int, height: Int) {
        virtualDisplay.surface = null
        virtualDisplay.resize(width, height, geometry().densityDpi)
        if (width != mirrorWidth || height != mirrorHeight) {
            // Android 11 can draw the first frame with the old projection
            // into a resized buffer, leaving black bands. Use a fresh queue
            // for a new size, keeping the GL texture name and the consent.
            if (::surface.isInitialized) surface.release()
            if (::texture.isInitialized) texture.release()
            mirrorWidth = 0
            val next = SurfaceTexture(gl.texture)
            frameLock.withLock { texture = next }
            next.setDefaultBufferSize(width, height)
            next.setOnFrameAvailableListener(::arrived, callbacks)
            surface = Surface(next)
            mirrorWidth = width
            mirrorHeight = height
        } else {
            // Drain a waiting picture. Android replaces one without a
            // callback, which would leave us waiting for the first frame.
            texture.updateTexImage()
        }
        framesAtMirror = frames.get()
        virtualDisplay.surface = surface
        mirrored = true
    }

    private fun unmirror() {
        virtualDisplay.surface = null
        mirrored = false
    }

    /** Wait for a picture composed after [before], for [STILL_WAIT_MS] at most; whether one came. */
    private fun awaitFrame(before: Long): Boolean {
        var left = TimeUnit.MILLISECONDS.toNanos(STILL_WAIT_MS)
        frameLock.withLock {
            while (frames.get() == before) {
                if (left <= 0) return false
                left = frameArrived.awaitNanos(left)
            }
        }
        return true
    }

    private class Geometry(val width: Int, val height: Int, val rotation: Int, val densityDpi: Int, val refreshMilliHz: Int)

    /** The display now: its physical pixels in the current rotation. */
    private fun geometry(): Geometry {
        val display = displays.getDisplay(Display.DEFAULT_DISPLAY)
        val metrics = DisplayMetrics()
        @Suppress("DEPRECATION")
        display.getRealMetrics(metrics)
        return Geometry(
            metrics.widthPixels,
            metrics.heightPixels,
            display.rotation,
            metrics.densityDpi,
            (display.refreshRate * 1000).toInt(),
        )
    }

    /** What the host's planning needs of this phone: `CaptureInfo`. */
    private fun describe(display: Geometry): String {
        fun encoder(hevc: Boolean): Any {
            val mime = if (hevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
            val best = ScreenEncoder.encoders(mime, display.width, display.height)
                .sortedByDescending { it.first.hardware }
                .firstOrNull() ?: return JSONObject.NULL
            val video = best.second.getCapabilitiesForType(mime).videoCapabilities
            val (widest, tallest) = video.supportedWidths.upper to video.supportedHeights.upper
            return JSONObject()
                .put("hardware", best.first.hardware)
                .put("max_long", maxOf(widest, tallest))
                .put("max_short", minOf(widest, tallest))
                .put("alignment", maxOf(video.widthAlignment, video.heightAlignment))
        }
        return JSONObject()
            .put("sdk", Build.VERSION.SDK_INT)
            .put(
                "display",
                JSONObject()
                    .put("width", display.width)
                    .put("height", display.height)
                    .put("rotation", display.rotation)
                    .put("density_dpi", display.densityDpi)
                    .put("refresh_mhz", display.refreshMilliHz),
            )
            .put("h264", encoder(false))
            .put("h265", encoder(true))
            .toString()
    }

    /** Everything the capture thread made, let go of on it; the session last. */
    private fun release() {
        runCatching { displays.unregisterDisplayListener(displayListener) }
        runCatching { closeEncoder() }
        runCatching { virtualDisplay.release() }
        if (::surface.isInitialized) runCatching { surface.release() }
        if (::texture.isInitialized) runCatching { texture.release() }
        if (::gl.isInitialized) runCatching { gl.close() }
        val attached = session
        session = 0L
        if (attached != 0L) api.detach(attached)
        callbackThread.quitSafely()
    }

    companion object {
        private const val TAG = "PbMapperPhone"

        /** How long a still waits for the display's first picture. */
        const val STILL_WAIT_MS = 1500L

        /**
         * How long a newly mirrored display is given to compose its first
         * picture before the host is shown a dark screen's: well inside the
         * host's own wait for a first picture (`FIRST_SUBMIT_WAIT`).
         */
        const val FIRST_PICTURE_MS = 500L

        /** The largest side a still is read back at. */
        const val MAX_STILL_SIDE = 4096
    }
}
