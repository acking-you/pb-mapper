package com.pb_mapper.ui

import android.annotation.TargetApi
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.EditText
import android.widget.FrameLayout
import java.util.concurrent.CopyOnWriteArrayList

/**
 * The emulator job's screen to share and work (`PhoneEndToEndTest`): red
 * above and blue below, so a picture of it shows which way up it is; a bar
 * that keeps moving, so the display keeps composing; a text field; and a
 * record of every touch. It asks Android for the consent to share the
 * screen as the app's own page does, and starts the screen-share service on
 * it. Only in the app's debug build.
 */
@TargetApi(Build.VERSION_CODES.R)
class ProbeActivity : Activity() {
    /** One touch event as the window got it, in the display's pixels. */
    class Touch(val action: Int, val x: Float, val y: Float)

    val touches = CopyOnWriteArrayList<Touch>()
    lateinit var field: EditText
        private set
    private var answer: ((Boolean) -> Unit)? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        field = EditText(this).apply {
            setBackgroundColor(Color.WHITE)
            setTextColor(Color.BLACK)
        }
        val root = FrameLayout(this)
        root.addView(Picture(this), FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        root.addView(field, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.CENTER))
        setContentView(root)
    }

    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        touches.add(Touch(event.actionMasked, event.rawX, event.rawY))
        return super.dispatchTouchEvent(event)
    }

    /**
     * Ask Android to share the whole screen and start the screen-share
     * service on its answer; [answer] hears once whether the service
     * attached. On the main thread.
     */
    fun share(answer: (Boolean) -> Unit) {
        this.answer = answer
        val manager = getSystemService(MediaProjectionManager::class.java)
        val intent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            manager.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
        } else {
            manager.createScreenCaptureIntent()
        }
        startActivityForResult(intent, REQUEST_SHARE)
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQUEST_SHARE) return
        val heard = answer ?: return
        answer = null
        if (resultCode != RESULT_OK || data == null) {
            heard(false)
            return
        }
        try {
            ScreenShareService.start(this, resultCode, data, heard)
        } catch (_: Exception) {
            heard(false)
        }
    }

    /** Red above, blue below, and a white bar across the middle that moves with every frame. */
    private class Picture(context: Context) : View(context) {
        private val paint = Paint()
        private var frame = 0

        override fun onDraw(canvas: Canvas) {
            val (wide, tall) = width.toFloat() to height.toFloat()
            paint.color = Color.RED
            canvas.drawRect(0f, 0f, wide, tall / 2, paint)
            paint.color = Color.BLUE
            canvas.drawRect(0f, tall / 2, wide, tall, paint)
            paint.color = Color.WHITE
            val left = (frame * 7 % width.coerceAtLeast(1)).toFloat()
            canvas.drawRect(left, tall / 4 - 6, left + 48, tall / 4 + 6, paint)
            frame += 1
            // After a pause, not with the next frame: an emulator that
            // draws slower than its display refreshes would otherwise
            // never leave the main thread idle, which is what the
            // instrumentation waits for when it starts this activity.
            postInvalidateDelayed(FRAME_MS)
        }
    }

    private companion object {
        const val REQUEST_SHARE = 7700

        /** The pause between two of the bar's steps: some thirty a second. */
        const val FRAME_MS = 33L
    }
}
