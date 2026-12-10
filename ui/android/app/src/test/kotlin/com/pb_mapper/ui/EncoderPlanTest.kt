package com.pb_mapper.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class EncoderPlanTest {
    private fun encoder(name: String, hardware: Boolean, fits: Boolean = true, high: Boolean = false, constant: Boolean = false) =
        EncoderChoice(name, hardware, fits, high, constant)

    private fun List<EncoderAttempt>.summary() = map {
        "${it.name}${if (it.hinted) "+hints" else ""}${if (it.highProfile) "+high" else ""}${if (it.constantBitrate) "+cbr" else ""}"
    }

    /** A size small enough for the software encoder, and one too large for it. */
    private fun small(encoders: List<EncoderChoice>, hevc: Boolean = false) = EncoderPlan.attempts(encoders, hevc, 576, 1280)
    private fun large(encoders: List<EncoderChoice>, hevc: Boolean = false) = EncoderPlan.attempts(encoders, hevc, 1080, 2400)

    /**
     * Hardware before software, and each encoder first with every hint (the
     * High profile and a constant bitrate only where it lists them), then
     * with the hints alone, then plain: one that refuses a profile or a
     * mode it lists may still take the hints, and one that refuses those
     * may still encode.
     */
    @Test
    fun hardwareComesFirstAndEachEncoderIsTriedPlainAfterItsHints() {
        val encoders = listOf(
            encoder("c2.android.avc.encoder", hardware = false, constant = true),
            encoder("c2.qti.avc.encoder", hardware = true, high = true, constant = true),
            encoder("c2.exynos.h264.encoder", hardware = true),
        )
        assertEquals(
            listOf(
                "c2.qti.avc.encoder+hints+high+cbr",
                "c2.qti.avc.encoder+hints",
                "c2.qti.avc.encoder",
                "c2.exynos.h264.encoder+hints",
                "c2.exynos.h264.encoder",
                "c2.android.avc.encoder+hints+cbr",
                "c2.android.avc.encoder+hints",
                "c2.android.avc.encoder",
            ),
            small(encoders).summary(),
        )
    }

    /** H.265 only on hardware, and with no H.264 profile asked of it. */
    @Test
    fun h265IsEncodedOnHardwareAlone() {
        val encoders = listOf(
            encoder("c2.android.hevc.encoder", hardware = false),
            encoder("c2.qti.hevc.encoder", hardware = true, high = true, constant = true),
        )
        assertEquals(
            listOf("c2.qti.hevc.encoder+hints+cbr", "c2.qti.hevc.encoder+hints", "c2.qti.hevc.encoder"),
            small(encoders, hevc = true).summary(),
        )
        assertThrows(IllegalStateException::class.java) {
            small(encoders.take(1), hevc = true)
        }
    }

    /**
     * A size no encoder takes is said as such, so the host asks for a
     * smaller one. So is a large one only the software encoder takes: it is
     * too slow there, and a smaller size may be one hardware takes. Small
     * enough, the software encoder does it.
     */
    @Test
    fun aSizeNoEncoderShouldTakeIsRefusedAsASize() {
        val neither = listOf(
            encoder("c2.qti.avc.encoder", hardware = true, fits = false),
            encoder("c2.android.avc.encoder", hardware = false, fits = false),
        )
        assertThrows(EncoderPlan.SizeUnsupported::class.java) { small(neither) }

        val software = neither.map { if (it.hardware) it else it.copy(sizeSupported = true) }
        assertThrows(EncoderPlan.SizeUnsupported::class.java) { large(software) }
        assertEquals(
            listOf("c2.android.avc.encoder+hints", "c2.android.avc.encoder"),
            small(software).summary(),
        )
        // Large, with hardware that takes it: hardware alone.
        val both = software.map { it.copy(sizeSupported = true) }
        assertEquals(listOf("c2.qti.avc.encoder+hints", "c2.qti.avc.encoder"), large(both).summary())
    }
}
