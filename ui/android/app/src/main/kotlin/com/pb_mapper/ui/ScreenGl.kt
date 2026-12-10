package com.pb_mapper.ui

import android.annotation.TargetApi
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLDisplay
import android.opengl.EGLExt
import android.opengl.EGLSurface
import android.opengl.GLES11Ext
import android.opengl.GLES20
import android.os.Build
import android.view.Surface
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.FloatBuffer

/**
 * The capture thread's OpenGL: the mirrored display arrives in one external
 * texture, and each picture the host asks for is that texture drawn once
 * into the encoder's input surface, on the GPU, with the sample time the
 * host gave it. A still is the same texture drawn into a framebuffer and
 * read back.
 *
 * Drawing each picture ourselves, rather than letting the display write into
 * the encoder directly, is what lets the host pace the pictures, date them,
 * repeat the last one for a keyframe on a still screen, and stop without
 * restarting the encoder.
 *
 * Everything here runs on the thread that made it.
 */
@TargetApi(Build.VERSION_CODES.R)
internal class ScreenGl {
    private val display: EGLDisplay = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
    private val config: EGLConfig
    private val context: EGLContext

    /**
     * What is current while no encoder is drawn into: a pixel buffer of one
     * pixel, or no surface at all where the GPU has no such buffer for a
     * config an encoder takes.
     */
    private val offscreen: EGLSurface
    private val program: Int
    private val positionAt: Int
    private val texCoordAt: Int
    private val texMatrixAt: Int

    /** The external texture the mirrored display is latched into. */
    val texture: Int
    private val positions = floats(-1f, -1f, 1f, -1f, -1f, 1f, 1f, 1f)
    private val whole = floats(0f, 0f, 1f, 0f, 0f, 1f, 1f, 1f)
    private val cropped = floats(0f, 0f, 1f, 0f, 0f, 1f, 1f, 1f)

    init {
        check(display != EGL14.EGL_NO_DISPLAY) { "no EGL display" }
        val version = IntArray(2)
        check(EGL14.eglInitialize(display, version, 0, version, 1)) { "EGL did not initialise" }
        // A window an encoder takes, with a pixel buffer for when none is
        // drawn into; a GPU with no such config does without the buffer.
        val both = choose(EGL14.EGL_PBUFFER_BIT or EGL14.EGL_WINDOW_BIT)
        config = both ?: checkNotNull(choose(EGL14.EGL_WINDOW_BIT)) { "no EGL config an encoder takes" }
        context = EGL14.eglCreateContext(
            display,
            config,
            EGL14.EGL_NO_CONTEXT,
            intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE),
            0,
        )
        check(context != EGL14.EGL_NO_CONTEXT) { "no EGL context" }
        offscreen = if (both == null) {
            EGL14.EGL_NO_SURFACE
        } else {
            EGL14.eglCreatePbufferSurface(
                display,
                config,
                intArrayOf(EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE),
                0,
            )
        }
        // With no surface the context is current surfaceless, which every
        // Android that has `EGL_KHR_surfaceless_context` allows; one that
        // does not fails here, and the screen is not shared.
        makeCurrent(offscreen)
        program = link(VERTEX, FRAGMENT)
        positionAt = GLES20.glGetAttribLocation(program, "aPosition")
        texCoordAt = GLES20.glGetAttribLocation(program, "aTexCoord")
        texMatrixAt = GLES20.glGetUniformLocation(program, "uTexMatrix")
        val names = IntArray(1)
        GLES20.glGenTextures(1, names, 0)
        texture = names[0]
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texture)
        val target = GLES11Ext.GL_TEXTURE_EXTERNAL_OES
        GLES20.glTexParameteri(target, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR)
        GLES20.glTexParameteri(target, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR)
        GLES20.glTexParameteri(target, GLES20.GL_TEXTURE_WRAP_S, GLES20.GL_CLAMP_TO_EDGE)
        GLES20.glTexParameteri(target, GLES20.GL_TEXTURE_WRAP_T, GLES20.GL_CLAMP_TO_EDGE)
    }

    /** A config of 8-bit RGBA for OpenGL ES 2 that a video encoder takes, for [surfaces]. */
    private fun choose(surfaces: Int): EGLConfig? {
        val wanted = intArrayOf(
            EGL14.EGL_RED_SIZE, 8,
            EGL14.EGL_GREEN_SIZE, 8,
            EGL14.EGL_BLUE_SIZE, 8,
            EGL14.EGL_ALPHA_SIZE, 8,
            EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
            EGL14.EGL_SURFACE_TYPE, surfaces,
            EGLExt.EGL_RECORDABLE_ANDROID, 1,
            EGL14.EGL_NONE,
        )
        val configs = arrayOfNulls<EGLConfig>(1)
        val count = IntArray(1)
        val chosen = EGL14.eglChooseConfig(display, wanted, 0, configs, 0, 1, count, 0) && count[0] > 0
        return if (chosen) configs[0] else null
    }

    /** A surface to draw an encoder's pictures into. */
    fun window(surface: Surface): EGLSurface {
        val window = EGL14.eglCreateWindowSurface(display, config, surface, intArrayOf(EGL14.EGL_NONE), 0)
        check(window != EGL14.EGL_NO_SURFACE) { "no EGL surface for the encoder" }
        return window
    }

    /** Let go of [window], which must not be drawn into again. */
    fun release(window: EGLSurface) {
        makeCurrent(offscreen)
        EGL14.eglDestroySurface(display, window)
    }

    fun makeCurrent(surface: EGLSurface) {
        check(EGL14.eglMakeCurrent(display, surface, surface, context)) { "EGL surface not current" }
    }

    /** All of [window] black, shown with [ptsNs]: the picture of a screen that is off. */
    fun blank(window: EGLSurface, ptsNs: Long) {
        makeCurrent(window)
        GLES20.glClearColor(0f, 0f, 0f, 1f)
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT)
        EGLExt.eglPresentationTimeANDROID(display, window, ptsNs)
        check(EGL14.eglSwapBuffers(display, window)) { "the encoder took no picture" }
    }

    /** Draw the texture, placed by [matrix], over all of [window]; shown with [ptsNs]. */
    fun present(window: EGLSurface, matrix: FloatArray, width: Int, height: Int, ptsNs: Long) {
        makeCurrent(window)
        draw(matrix, width, height, whole)
        EGLExt.eglPresentationTimeANDROID(display, window, ptsNs)
        check(EGL14.eglSwapBuffers(display, window)) { "the encoder took no picture" }
    }

    /**
     * The part of the texture from ([left], [top]) to ([right], [bottom]),
     * each a share of the picture measured from its top left, as [width] x
     * [height] RGBA rows from the top down.
     */
    fun read(matrix: FloatArray, left: Float, top: Float, right: Float, bottom: Float, width: Int, height: Int): ByteBuffer {
        makeCurrent(offscreen)
        val names = IntArray(2)
        GLES20.glGenFramebuffers(1, names, 0)
        GLES20.glGenTextures(1, names, 1)
        val (framebuffer, target) = names[0] to names[1]
        try {
            GLES20.glBindTexture(GLES20.GL_TEXTURE_2D, target)
            GLES20.glTexImage2D(
                GLES20.GL_TEXTURE_2D, 0, GLES20.GL_RGBA, width, height, 0,
                GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, null,
            )
            GLES20.glTexParameteri(GLES20.GL_TEXTURE_2D, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR)
            GLES20.glTexParameteri(GLES20.GL_TEXTURE_2D, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR)
            GLES20.glBindFramebuffer(GLES20.GL_FRAMEBUFFER, framebuffer)
            GLES20.glFramebufferTexture2D(
                GLES20.GL_FRAMEBUFFER, GLES20.GL_COLOR_ATTACHMENT0, GLES20.GL_TEXTURE_2D, target, 0,
            )
            check(GLES20.glCheckFramebufferStatus(GLES20.GL_FRAMEBUFFER) == GLES20.GL_FRAMEBUFFER_COMPLETE) {
                "no framebuffer of that size"
            }
            // The texture's t runs up from the picture's bottom, and the
            // framebuffer's first row read is its bottom one: the picture's
            // top goes there, so the rows come out from the top down.
            cropped.position(0)
            cropped.put(floatArrayOf(left, 1 - top, right, 1 - top, left, 1 - bottom, right, 1 - bottom))
            draw(matrix, width, height, cropped)
            val pixels = ByteBuffer.allocateDirect(width * height * 4).order(ByteOrder.nativeOrder())
            GLES20.glReadPixels(0, 0, width, height, GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, pixels)
            pixels.rewind()
            return pixels
        } finally {
            GLES20.glBindFramebuffer(GLES20.GL_FRAMEBUFFER, 0)
            GLES20.glDeleteFramebuffers(1, names, 0)
            GLES20.glDeleteTextures(1, names, 1)
        }
    }

    private fun draw(matrix: FloatArray, width: Int, height: Int, texCoords: FloatBuffer) {
        GLES20.glViewport(0, 0, width, height)
        GLES20.glUseProgram(program)
        GLES20.glActiveTexture(GLES20.GL_TEXTURE0)
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texture)
        GLES20.glUniformMatrix4fv(texMatrixAt, 1, false, matrix, 0)
        positions.position(0)
        GLES20.glEnableVertexAttribArray(positionAt)
        GLES20.glVertexAttribPointer(positionAt, 2, GLES20.GL_FLOAT, false, 0, positions)
        texCoords.position(0)
        GLES20.glEnableVertexAttribArray(texCoordAt)
        GLES20.glVertexAttribPointer(texCoordAt, 2, GLES20.GL_FLOAT, false, 0, texCoords)
        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)
    }

    fun close() {
        EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
        if (offscreen != EGL14.EGL_NO_SURFACE) EGL14.eglDestroySurface(display, offscreen)
        EGL14.eglDestroyContext(display, context)
        EGL14.eglReleaseThread()
    }

    private fun link(vertex: String, fragment: String): Int {
        val program = GLES20.glCreateProgram()
        for ((kind, source) in listOf(GLES20.GL_VERTEX_SHADER to vertex, GLES20.GL_FRAGMENT_SHADER to fragment)) {
            val shader = GLES20.glCreateShader(kind)
            GLES20.glShaderSource(shader, source)
            GLES20.glCompileShader(shader)
            val compiled = IntArray(1)
            GLES20.glGetShaderiv(shader, GLES20.GL_COMPILE_STATUS, compiled, 0)
            check(compiled[0] != 0) { "shader: ${GLES20.glGetShaderInfoLog(shader)}" }
            GLES20.glAttachShader(program, shader)
        }
        GLES20.glLinkProgram(program)
        val linked = IntArray(1)
        GLES20.glGetProgramiv(program, GLES20.GL_LINK_STATUS, linked, 0)
        check(linked[0] != 0) { "program: ${GLES20.glGetProgramInfoLog(program)}" }
        return program
    }

    private fun floats(vararg values: Float): FloatBuffer =
        ByteBuffer.allocateDirect(values.size * 4).order(ByteOrder.nativeOrder()).asFloatBuffer().apply {
            put(values)
            position(0)
        }

    private companion object {
        const val VERTEX = """
            attribute vec4 aPosition;
            attribute vec4 aTexCoord;
            uniform mat4 uTexMatrix;
            varying vec2 vTexCoord;
            void main() {
                gl_Position = aPosition;
                vTexCoord = (uTexMatrix * aTexCoord).xy;
            }
        """
        const val FRAGMENT = """
            #extension GL_OES_EGL_image_external : require
            precision mediump float;
            varying vec2 vTexCoord;
            uniform samplerExternalOES sTexture;
            void main() {
                gl_FragColor = texture2D(sTexture, vTexCoord);
            }
        """
    }
}
