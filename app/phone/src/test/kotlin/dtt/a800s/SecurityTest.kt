package dtt.a800s

import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import dtt.a800s.camera.HotspotSecurity
import dtt.a800s.camera.logic.PairingQr
import dtt.a800s.media.ArtAccess
import dtt.a800s.ui.common.GatePolicy
import dtt.a800s.ui.pair.QrDecoder
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The scanner's decoder (UI-12), the S9 prompt policy and the S14 artwork access rule. */
class SecurityTest {
    private val payload = PairingQr(
        "93a075e27a7b7052", ByteArray(16) { it.toByte() }, "02:3c:7a:91:3f:9a", HotspotSecurity.WPA2_PSK,
        "DTT-A800S-3F9A", "k7m2p-xq4rt-9hnwe-c3vja",
    ).encode()

    /** A camera frame's Y plane with the code drawn in it, rows [stride] bytes apart. */
    private fun frame(text: String, size: Int, stride: Int, inverted: Boolean = false): ByteArray {
        val m = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, size, size, mapOf(EncodeHintType.ERROR_CORRECTION to ErrorCorrectionLevel.M))
        val dark: Byte = if (inverted) 0xf0.toByte() else 0x10
        val light: Byte = if (inverted) 0x10 else 0xf0.toByte()
        return ByteArray(stride * size) { i ->
            val x = i % stride
            val y = i / stride
            if (x < size && m[x, y]) dark else light
        }
    }

    @Test
    fun decodesThePairingCodeFromAFrame() {
        assertEquals(payload, QrDecoder().decode(frame(payload, 320, 384), 384, 320, 320))
    }

    @Test
    fun decodesLightOnDarkCodes() {
        assertEquals(payload, QrDecoder().decode(frame(payload, 320, 320, inverted = true), 320, 320, 320))
    }

    @Test
    fun emptyOrShortFramesGiveNothing() {
        assertNull(QrDecoder().decode(ByteArray(64 * 64) { 0x80.toByte() }, 64, 64, 64))
        assertNull(QrDecoder().decode(ByteArray(10), 64, 64, 64))
    }

    @Test
    fun gateAsksOnceThenTrustsForTheGraceWindow() {
        val g = GatePolicy(graceMs = 60_000)
        assertTrue(g.needsPrompt(1_000, deviceSecure = true))
        g.passed(1_000)
        assertFalse(g.needsPrompt(30_000, deviceSecure = true))
        assertTrue(g.needsPrompt(61_000, deviceSecure = true))
        assertTrue(g.needsPrompt(500, deviceSecure = true), "a clock that went back asks again")
    }

    @Test
    fun gateDoesNotAskWithoutAScreenLock() {
        assertFalse(GatePolicy().needsPrompt(1_000, deviceSecure = false))
    }

    @Test
    fun artworkOnlyForKnownReadersOrThisProcess() {
        val me = 10_123
        assertTrue(ArtAccess.allowed("com.google.android.projection.gearhead", 10_050, me, "dtt.a800s"))
        assertTrue(ArtAccess.allowed("dtt.a800s", me, me, "dtt.a800s"))
        assertFalse(ArtAccess.allowed("com.example.snoop", 10_777, me, "dtt.a800s"))
        // An unidentified caller: only this app's own process.
        assertTrue(ArtAccess.allowed(null, me, me, "dtt.a800s"))
        assertFalse(ArtAccess.allowed(null, 10_777, me, "dtt.a800s"))
    }
}
