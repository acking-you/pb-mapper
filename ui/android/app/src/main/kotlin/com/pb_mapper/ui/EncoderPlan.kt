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
 * Which encoder to build, and how, in the order to try: a hardware encoder
 * that takes the size, first with every hint, then with the hints but
 * without the profile and the rate mode it lists, then plain. An encoder
 * may refuse a format that carries a profile or a mode it lists and still
 * take the rest, which is what keeps it from holding pictures back; and one
 * that refuses those too may still encode a plain format. (Android's own
 * software H.264 encoder refuses the first, on an emulator.)
 *
 * Android's software encoder is the fallback, and only for H.264 (in
 * software H.265 is slower than the screen changes) and for a picture no
 * longer than [SOFTWARE_LONG_SIDE], above which it is too slow as well. A
 * larger picture that no hardware encoder takes is refused as a size, so
 * the host asks for a smaller one, which a hardware encoder may take; the
 * software one is reached at the smallest size the host asks for.
 */
internal object EncoderPlan {
    /** No encoder of this phone takes a picture of the wanted size. */
    class SizeUnsupported(message: String) : Exception(message)

    /**
     * The longest side the software encoder is asked for: the smallest the
     * host falls back to (`SMALLER_LONG_SIDES` in the `video.rs` of
     * `pb-mapper-desktop-android`).
     */
    const val SOFTWARE_LONG_SIDE = 1280

    fun attempts(encoders: List<EncoderChoice>, hevc: Boolean, width: Int, height: Int): List<EncoderAttempt> {
        val usable = encoders.filter { it.hardware || !hevc }
        if (usable.isEmpty()) throw IllegalStateException("this phone has no encoder for the codec")
        val software = maxOf(width, height) <= SOFTWARE_LONG_SIDE
        val fitting = usable.filter { it.sizeSupported && (it.hardware || software) }
        if (fitting.isEmpty()) throw SizeUnsupported("no encoder of this phone takes that size")
        return fitting.sortedByDescending { it.hardware }.flatMap { encoder ->
            val high = encoder.highProfile && !hevc
            listOfNotNull(
                EncoderAttempt(encoder.name, encoder.hardware, true, high, encoder.constantBitrate)
                    .takeIf { high || encoder.constantBitrate },
                EncoderAttempt(encoder.name, encoder.hardware, true, false, false),
                EncoderAttempt(encoder.name, encoder.hardware, false, false, false),
            )
        }
    }
}
