package dtt.a800s

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.logic.VoiceChoice
import dtt.a800s.camera.logic.VoicePackRef
import dtt.a800s.camera.logic.VoicePacks
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.voice.VoiceSource
import dtt.a800s.voice.VoiceSync
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** A `DTTVOX01` pack header as `dtt_core::voicepack::build` writes it. */
private fun testVoicePack(language: String, label: String): ByteArray {
    val header = """{"v":1,"language":"$language","label":"$label","source":"test","clips":[]}""".toByteArray(Charsets.UTF_8)
    val n = header.size
    return "DTTVOX01".toByteArray(Charsets.US_ASCII) + byteArrayOf(n.toByte(), (n shr 8).toByte(), (n shr 16).toByte(), (n shr 24).toByte()) + header
}

/** UI-13: the app replaces the camera's voice; English is the built-in one. */
@OptIn(ExperimentalCoroutinesApi::class)
class VoiceSyncTest {
    private class Packs(vararg files: ByteArray) : VoiceSource {
        val byId = files.associateBy { VoicePacks.sha256(it) }
        override suspend fun packs(): List<VoicePackRef> = byId.values.map { VoicePacks.read(it)!! }
        override suspend fun bytes(id: String): ByteArray? = byId[id]
    }

    private val hindi = testVoicePack("hi", "हिन्दी · Ritu")

    private suspend fun TestScope.connected(language: () -> String, voices: VoiceSource = Packs(hindi), voiceFeature: Boolean = true): Pair<TestRig, VoiceSync> {
        val rig = TestRig(this)
        if (!voiceFeature) rig.fake.features = Feature.entries.toSet() - Feature.VOICE
        rig.pairDirectly()
        val sync = VoiceSync(rig.fake, rig.manager, rig.prefs, voices, backgroundScope, language)
        sync.start()
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        return rig to sync
    }

    @Test
    fun englishAppKeepsTheBuiltInVoice() = runTest {
        val (rig, sync) = connected({ "en" })
        assertTrue(sync.status.value!!.active.builtin)
        assertEquals(0, rig.fake.voiceInstalls)
        rig.manager.release(Want.UI)
    }

    @Test
    fun hindiAppSendsItsPackOnceAndEnglishPutsTheBuiltInBack() = runTest {
        var lang = "hi"
        val (rig, sync) = connected({ lang })
        assertEquals("hi", sync.status.value!!.active.language)
        assertEquals(VoicePacks.sha256(hindi), sync.status.value!!.active.id)
        sync.languageChanged()
        advanceTimeBy(200)
        assertEquals(1, rig.fake.voiceInstalls, "an active pack is not sent again")
        lang = "en"
        sync.languageChanged()
        advanceTimeBy(200)
        assertTrue(sync.status.value!!.active.builtin)
        rig.manager.release(Want.UI)
    }

    @Test
    fun aHandPickedVoiceWinsUntilFollowingIsBack() = runTest {
        val (rig, sync) = connected({ "hi" })
        rig.prefs.setVoice(followApp = false, choice = VoiceChoice.BUILTIN)
        advanceTimeBy(200)
        assertTrue(sync.status.value!!.active.builtin)
        sync.languageChanged()
        advanceTimeBy(200)
        assertTrue(sync.status.value!!.active.builtin, "the app language does not override a hand-picked voice")
        rig.prefs.setVoice(followApp = true, choice = null)
        advanceTimeBy(200)
        assertEquals("hi", sync.status.value!!.active.language)
        rig.manager.release(Want.UI)
    }

    @Test
    fun cameraRefusalReachesTheCaller() = runTest {
        val junk = "not a pack".toByteArray()
        val broken = object : VoiceSource {
            override suspend fun packs() = listOf(VoicePackRef("x", "hi", "Broken"))
            override suspend fun bytes(id: String) = junk
        }
        val (rig, sync) = connected({ "hi" }, voices = broken)
        val e = assertFailsWith<CameraApiException> { sync.sync() }
        assertEquals(ErrorCodes.BAD_VOICE_PACK, e.code)
        assertTrue(sync.status.value!!.active.builtin, "a refused pack leaves the camera's voice as it was")
        rig.manager.release(Want.UI)
    }

    @Test
    fun stockCameraWithoutVoiceIsLeftAlone() = runTest {
        val (rig, sync) = connected({ "hi" }, voiceFeature = false)
        assertNull(sync.status.value)
        assertEquals(0, rig.fake.voiceInstalls)
        rig.manager.release(Want.UI)
    }
}
