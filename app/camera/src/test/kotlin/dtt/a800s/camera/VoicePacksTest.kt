package dtt.a800s.camera

import dtt.a800s.camera.logic.VoiceAction
import dtt.a800s.camera.logic.VoiceChoice
import dtt.a800s.camera.logic.VoicePackRef
import dtt.a800s.camera.logic.VoicePacks
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotEquals
import kotlin.test.assertNull

/** A `DTTVOX01` pack as `dtt_core::voicepack::build` writes it (header only matters here). */
fun testVoicePack(language: String, label: String, filler: Int = 0): ByteArray {
    val header = """{"v":1,"language":"$language","label":"$label","source":"test","clips":[]}""".toByteArray(Charsets.UTF_8)
    val len = header.size
    val lenBytes = byteArrayOf(len.toByte(), (len shr 8).toByte(), (len shr 16).toByte(), (len shr 24).toByte())
    return "DTTVOX01".toByteArray(Charsets.US_ASCII) + lenBytes + header + ByteArray(filler) { 7 }
}

class VoicePacksTest {
    private val builtin = VoicePackInfo(null, "en", "English", builtin = true)
    private val hi = VoicePackRef("h1", "hi", "हिन्दी · Ritu")
    private val enAlt = VoicePackRef("e2", "en", "English · Kokoro")
    private fun status(active: VoicePackInfo = builtin) = VoiceStatus(active, builtin)
    private fun activeHi(id: String = "h1") = VoicePackInfo(id, "hi", "हिन्दी · Ritu")

    @Test
    fun readsLanguageLabelAndId() {
        val f = testVoicePack("hi", "हिन्दी · Ritu")
        val r = VoicePacks.read(f)!!
        assertEquals("hi", r.language)
        assertEquals("हिन्दी · Ritu", r.label)
        assertEquals(VoicePacks.sha256(f), r.id)
        assertEquals("Say \"hi\"", VoicePacks.read(testVoicePack("en", "Say \\\"hi\\\""))!!.label)
        assertNotEquals(r.id, VoicePacks.read(testVoicePack("hi", "हिन्दी · Ritu", filler = 1))!!.id)
    }

    @Test
    fun refusesWhatIsNotAPack() {
        assertNull(VoicePacks.read(ByteArray(0)))
        assertNull(VoicePacks.read("RIFF0000WAVEfmt ".toByteArray()))
        val f = testVoicePack("hi", "x")
        assertNull(VoicePacks.read(f.copyOf(f.size - 30)), "header cut short")
        assertNull(VoicePacks.read(testVoicePack("Hindi", "x")), "language must be a 2-3 letter code")
    }

    @Test
    fun followingTheAppLanguage() {
        val carried = listOf(hi)
        // English app: built-in voice; nothing to do when it is already active.
        assertEquals(VoiceAction.None, VoiceChoice.decide("en", true, null, status(), carried))
        assertEquals(VoiceAction.UseBuiltin, VoiceChoice.decide("en", true, null, status(activeHi()), carried))
        // Hindi app: install the carried pack once, then leave it.
        assertEquals(VoiceAction.Install(hi), VoiceChoice.decide("hi", true, null, status(), carried))
        assertEquals(VoiceAction.None, VoiceChoice.decide("hi", true, null, status(activeHi()), carried))
        // A newer Hindi pack in a new app version replaces the old one.
        assertEquals(VoiceAction.Install(hi), VoiceChoice.decide("hi", true, null, status(activeHi("old")), carried))
        // A language the app carries no voice for: English.
        assertEquals(VoiceAction.UseBuiltin, VoiceChoice.decide("ta", true, null, status(activeHi()), carried))
    }

    @Test
    fun aHandPickedVoiceStays() {
        val carried = listOf(hi, enAlt)
        assertEquals(VoiceAction.Install(enAlt), VoiceChoice.decide("hi", false, "e2", status(activeHi()), carried))
        assertEquals(VoiceAction.UseBuiltin, VoiceChoice.decide("hi", false, VoiceChoice.BUILTIN, status(activeHi()), carried))
        assertEquals(VoiceAction.None, VoiceChoice.decide("hi", false, VoiceChoice.BUILTIN, status(), carried))
        // Picked pack gone from this app version: leave the camera alone.
        assertEquals(VoiceAction.None, VoiceChoice.decide("en", false, "gone", status(activeHi()), carried))
    }

    /** A speed-camera pack that sets its word order (the Hindi one) reads the same. */
    @Test
    fun aHeaderWithAnOrderReads() {
        val header = """{"v":1,"language":"hi","label":"हिन्दी · Kokoro Alpha","source":"import:kokoro-82m:hf_alpha:speed1","order":["distance","type","limit"],"clips":[]}""".toByteArray(Charsets.UTF_8)
        val n = header.size
        val file = "DTTVOX01".toByteArray(Charsets.US_ASCII) + byteArrayOf(n.toByte(), (n shr 8).toByte(), (n shr 16).toByte(), (n shr 24).toByte()) + header
        val ref = VoicePacks.read(file)!!
        assertEquals("hi", ref.language)
        assertEquals("हिन्दी · Kokoro Alpha", ref.label)
    }
}
