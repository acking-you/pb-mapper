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

    /**
     * Hardware before software, and each encoder first with its hints (the
     * High profile and a constant bitrate only where it lists them), then
     * plain: one that refuses a hinted format may still encode.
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
                "c2.qti.avc.encoder",
                "c2.exynos.h264.encoder+hints",
                "c2.exynos.h264.encoder",
                "c2.android.avc.encoder+hints+cbr",
                "c2.android.avc.encoder",
            ),
            EncoderPlan.attempts(encoders, hevc = false).summary(),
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
            listOf("c2.qti.hevc.encoder+hints+cbr", "c2.qti.hevc.encoder"),
            EncoderPlan.attempts(encoders, hevc = true).summary(),
        )
        assertThrows(IllegalStateException::class.java) {
            EncoderPlan.attempts(encoders.take(1), hevc = true)
        }
    }

    /** A size no encoder takes is said as such, so the host asks for a smaller one. */
    @Test
    fun aSizeNoEncoderTakesIsRefusedAsASize() {
        val encoders = listOf(
            encoder("c2.qti.avc.encoder", hardware = true, fits = false),
            encoder("c2.android.avc.encoder", hardware = false, fits = false),
        )
        assertThrows(EncoderPlan.SizeUnsupported::class.java) {
            EncoderPlan.attempts(encoders, hevc = false)
        }
        // One that takes it is enough, whichever it is.
        val software = encoders.map { if (it.hardware) it else it.copy(sizeSupported = true) }
        assertEquals(
            listOf("c2.android.avc.encoder+hints", "c2.android.avc.encoder"),
            EncoderPlan.attempts(software, hevc = false).summary(),
        )
    }
}
