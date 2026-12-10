package com.pb_mapper.ui

/** One of this phone's encoders for a codec, as far as choosing among them goes. */
internal data class EncoderChoice(
    val name: String,
    val hardware: Boolean,
    /** It takes the wanted size. */
    val sizeSupported: Boolean,
    /** It lists H.264's High profile. */
    val highProfile: Boolean,
    /** Its rate control offers a constant bitrate. */
    val constantBitrate: Boolean,
)

/** One way to build an encoder; they are tried in order until one starts. */
internal data class EncoderAttempt(
    val name: String,
    val hardware: Boolean,
    /**
     * With the hints a live picture wants: no B-frames, realtime priority,
     * the frame rate as the operating rate, one frame of latency, parameter
     * sets with every keyframe, and, where [highProfile] and
     * [constantBitrate] say, those. Without them the encoder's own defaults.
     */
    val hinted: Boolean,
    val highProfile: Boolean,
    val constantBitrate: Boolean,
)

/**
 * Which encoder to build, and how, in the order to try: hardware before
 * Android's software encoder, and each first with its hints and then without,
 * since an encoder may refuse a format that carries a key or a profile it
 * lists and still encode a plain one. H.265 only on hardware: in software it
 * is slower than the screen changes.
 */
internal object EncoderPlan {
    /** No encoder of this phone takes a picture of the wanted size. */
    class SizeUnsupported(message: String) : Exception(message)

    fun attempts(encoders: List<EncoderChoice>, hevc: Boolean): List<EncoderAttempt> {
        val usable = encoders.filter { it.hardware || !hevc }
        if (usable.isEmpty()) throw IllegalStateException("this phone has no encoder for the codec")
        val fitting = usable.filter { it.sizeSupported }
        if (fitting.isEmpty()) throw SizeUnsupported("no encoder of this phone takes that size")
        return fitting.sortedByDescending { it.hardware }.flatMap { encoder ->
            listOf(
                EncoderAttempt(encoder.name, encoder.hardware, true, encoder.highProfile && !hevc, encoder.constantBitrate),
                EncoderAttempt(encoder.name, encoder.hardware, false, false, false),
            )
        }
    }
}
