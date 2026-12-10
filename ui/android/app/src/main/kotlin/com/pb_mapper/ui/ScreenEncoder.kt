package com.pb_mapper.ui

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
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
 * A hardware video encoder fed from its input surface, which the capture
 * draws each picture into on the GPU. Its output arrives on [callbacks] and
 * is handed to the sink there, each unit copied once out of the codec's own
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
) {
    val name: String = codec.name

    fun requestKeyframe() {
        codec.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })
    }

    fun setBitrate(bitsPerSecond: Int) {
        codec.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, bitsPerSecond) })
    }

    fun release() {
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
                        info.isHardwareAccelerated,
                        video.isSizeSupported(width, height),
                        high,
                        constant,
                    ) to info
                }

        /**
         * An encoder for [width] x [height], started, the first of
         * [EncoderPlan]'s attempts that configures and starts. Throws
         * [EncoderPlan.SizeUnsupported] when none takes the size, and the last
         * attempt's failure when none starts.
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
            val attempts = EncoderPlan.attempts(encoders(mime, width, height).map { it.first }, hevc)
            var last: Exception? = null
            for (attempt in attempts) {
                try {
                    return start(attempt, format(mime, width, height, bitrate, fps, attempt), callbacks, sink)
                } catch (failure: Exception) {
                    Log.w(TAG, "encoder ${attempt.name} (hinted ${attempt.hinted}) did not start", failure)
                    last = failure
                }
            }
            throw last ?: IllegalStateException("no encoder started")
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
            if (attempt.hinted) {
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
            try {
                codec.setCallback(Output(sink), callbacks)
                codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                val surface = codec.createInputSurface()
                codec.start()
                return ScreenEncoder(codec, surface, attempt.hardware)
            } catch (failure: Exception) {
                codec.release()
                throw failure
            }
        }
    }

    /** The codec's callbacks, on the callback thread. */
    private class Output(private val sink: EncodedSink) : MediaCodec.Callback() {
        override fun onInputBufferAvailable(codec: MediaCodec, index: Int) = Unit

        override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
            try {
                val buffer = codec.getOutputBuffer(index)
                if (buffer != null && info.size > 0) {
                    val config = info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
                    sink.unit(buffer, info.offset, info.size, info.presentationTimeUs, config)
                }
                codec.releaseOutputBuffer(index, false)
            } catch (_: IllegalStateException) {
                // The codec was stopped under this callback: nothing to hand over.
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
            sink.unit(direct, 0, size, 0, true)
        }

        override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
            sink.failed(e.diagnosticInfo ?: e.message ?: "the encoder failed")
        }
    }
}
