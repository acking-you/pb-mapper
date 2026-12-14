package com.pb_mapper.ui

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer

/** Where an encoder's output goes: Rust, through the capture bridge. */
internal interface EncodedSink {
    /** One unit, or the parameter sets alone ([config]), in a direct [buffer]. */
    fun unit(buffer: ByteBuffer, offset: Int, size: Int, ptsUs: Long, config: Boolean)
    fun failed(message: String)
}

/**
 * A video encoder fed from its input surface, which the capture draws each
 * picture into on the GPU. Its output arrives on the callback thread and is
 * handed to the sink there, each unit copied once out of the codec's own
 * buffer.
 *
 * One keyframe starts the stream and none follows on a timer: the host asks
 * for each one it needs ([requestKeyframe]). The bitrate changes live
 * ([setBitrate]).
 */
internal class ScreenEncoder private constructor(
    private val codec: MediaCodec,
    val inputSurface: Surface,
    val hardware: Boolean,
    private val output: Output,
) {
    val name: String = codec.name

    fun requestKeyframe() {
        codec.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })
    }

    fun setBitrate(bitsPerSecond: Int) {
        codec.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, bitsPerSecond) })
    }

    /**
     * Stops and frees the encoder. A unit being handed over is waited for
     * first, and none is handed over after: the sink reads the codec's own
     * memory, which is gone once the codec is released.
     */
    fun release() {
        output.close()
        try {
            codec.stop()
        } catch (_: IllegalStateException) {
            // Already failed: release is all that is left.
        }
        codec.release()
        inputSurface.release()
    }

    companion object {
        private const val TAG = "PbMapperPhone"

        /** Keyframes come when asked for, never on a timer: an hour apart at the least. */
        private const val KEYFRAME_INTERVAL_S = 3600

        fun mime(hevc: Boolean): String =
            if (hevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC

        /** This phone's encoders for [mime], each as [EncoderPlan] chooses among them. */
        fun encoders(mime: String, width: Int, height: Int): List<Pair<EncoderChoice, MediaCodecInfo>> =
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
                .filter { info -> info.isEncoder && info.supportedTypes.any { it.equals(mime, ignoreCase = true) } }
                .mapNotNull { info ->
                    val capabilities = try {
                        info.getCapabilitiesForType(mime)
                    } catch (_: IllegalArgumentException) {
                        return@mapNotNull null
                    }
                    val video = capabilities.videoCapabilities ?: return@mapNotNull null
                    val high = capabilities.profileLevels.any {
                        it.profile == MediaCodecInfo.CodecProfileLevel.AVCProfileHigh
                    }
                    val constant = capabilities.encoderCapabilities
                        ?.isBitrateModeSupported(MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR) == true
                    EncoderChoice(
                        info.name,
                        Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && info.isHardwareAccelerated,
                        video.isSizeSupported(width, height),
                        high,
                        constant,
                    ) to info
                }

        /**
         * An encoder for [width] x [height], started, the first of
         * [EncoderPlan]'s attempts that configures and starts. Throws
         * [EncoderPlan.SizeUnsupported] when none takes the size or none
         * starts at it, and `IllegalStateException` when the phone has no
         * encoder for the codec at all.
         */
        fun open(
            hevc: Boolean,
            width: Int,
            height: Int,
            bitrate: Int,
            fps: Int,
            callbacks: Handler,
            sink: EncodedSink,
        ): ScreenEncoder {
            val mime = mime(hevc)
            val attempts = EncoderPlan.attempts(encoders(mime, width, height).map { it.first }, hevc, width, height)
            var last: Exception? = null
            for (attempt in attempts) {
                val how = "hints ${attempt.hinted}, high ${attempt.highProfile}, constant ${attempt.constantBitrate}"
                try {
                    val started = start(attempt, format(mime, width, height, bitrate, fps, attempt), callbacks, sink)
                    Log.i(TAG, "encoder ${attempt.name} started at $width x $height ($how)")
                    return started
                } catch (failure: Exception) {
                    Log.w(TAG, "encoder ${attempt.name} did not start ($how): $failure")
                    last = failure
                }
            }
            // Every encoder that lists the size refused it plain as well: its
            // limits are per side, and some also bound the picture's area or
            // its rate. The host asks for a smaller one.
            throw EncoderPlan.SizeUnsupported(last?.message ?: "no encoder started at that size")
        }

        private fun format(
            mime: String,
            width: Int,
            height: Int,
            bitrate: Int,
            fps: Int,
            attempt: EncoderAttempt,
        ): MediaFormat = MediaFormat.createVideoFormat(mime, width, height).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, KEYFRAME_INTERVAL_S)
            if (attempt.hinted && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, fps)
                setInteger(MediaFormat.KEY_LATENCY, 1)
                setInteger(MediaFormat.KEY_PREPEND_HEADER_TO_SYNC_FRAMES, 1)
                if (attempt.constantBitrate) {
                    setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR)
                }
                if (attempt.highProfile) {
                    setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileHigh)
                }
            }
        }

        private fun start(
            attempt: EncoderAttempt,
            format: MediaFormat,
            callbacks: Handler,
            sink: EncodedSink,
        ): ScreenEncoder {
            val codec = MediaCodec.createByCodecName(attempt.name)
            var surface: Surface? = null
            try {
                val output = Output(sink)
                codec.setCallback(output, callbacks)
                codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                surface = codec.createInputSurface()
                codec.start()
                return ScreenEncoder(codec, surface, attempt.hardware, output)
            } catch (failure: Exception) {
                codec.release()
                surface?.release()
                throw failure
            }
        }
    }

    /**
     * The codec's callbacks, on the callback thread. Each unit is handed
     * over under [lock], which [close] takes: the encoder is not released
     * while the sink reads the codec's buffer.
     */
    private class Output(private val sink: EncodedSink) : MediaCodec.Callback() {
        private val lock = Any()
        private var closed = false

        /** No unit is handed over after this returns. */
        fun close() = synchronized(lock) { closed = true }

        override fun onInputBufferAvailable(codec: MediaCodec, index: Int) = Unit

        override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
            synchronized(lock) {
                if (closed) return
                try {
                    val buffer = codec.getOutputBuffer(index)
                    if (buffer != null && info.size > 0) {
                        val config = info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
                        sink.unit(buffer, info.offset, info.size, info.presentationTimeUs, config)
                    }
                    codec.releaseOutputBuffer(index, false)
                } catch (_: IllegalStateException) {
                    // The codec failed under this callback: nothing to hand over.
                }
            }
        }

        /**
         * The parameter sets, which an encoder may give here alone and never
         * in a buffer of their own: Annex B in `csd-0` (and `csd-1` for
         * H.264's PPS).
         */
        override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {
            val sets = listOfNotNull(format.getByteBuffer("csd-0"), format.getByteBuffer("csd-1"))
            val size = sets.sumOf { it.remaining() }
            if (size == 0) return
            // Direct, as the bridge reads a unit; a format's buffers need not be.
            val direct = ByteBuffer.allocateDirect(size)
            sets.forEach { direct.put(it.duplicate()) }
            synchronized(lock) {
                if (!closed) sink.unit(direct, 0, size, 0, true)
            }
        }

        override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
            synchronized(lock) {
                if (!closed) sink.failed(e.diagnosticInfo ?: e.message ?: "the encoder failed")
            }
        }
    }
}
