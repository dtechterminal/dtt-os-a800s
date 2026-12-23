package dtt.a800s.speedcam

import dtt.a800s.camera.SpeedcamStatus
import dtt.a800s.camera.SpeedcamVoiceStatus
import dtt.a800s.camera.VoicePackInfo
import dtt.a800s.camera.logic.VoicePackRef
import dtt.a800s.ui.common.SettingGate
import dtt.a800s.ui.settings.SpeedcamSettings
import dtt.a800s.ui.settings.SpeedcamText
import org.testng.annotations.Test
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** What the Speed cameras section says, and which settings the S9 check covers. */
class SpeedcamUiTest {
    private val zone = ZoneId.of("Asia/Kolkata")
    private val now = Instant.parse("2026-12-20T04:00:00Z").toEpochMilli() // 09:30 IST
    private fun ui(s: NetbusState, cam: CameraSpeedcams = CameraSpeedcams(), checking: Boolean = false) = SpeedcamText.ui(s, checking, cam, now, zone, Locale.UK)

    private val have = NetbusState(
        updated = "2026-12-15", version = "2026-12-15-0123456789ab", count = 3837,
        lastCheckMs = Instant.parse("2026-12-19T19:45:00Z").toEpochMilli(),
        sources = listOf(StoredSource("netbus.in OpenStreetMap layer", "ODbL 1.0", "© OpenStreetMap contributors via Geofabrik", "2026-12-15")),
    )

    @Test
    fun theListLine() {
        val u = ui(have)
        assertEquals("netbus.in", u.listTitle)
        assertEquals("3,837 cameras · updated 15 Dec 2026 · checked today 01:15", u.listSub)
        assertEquals("Not downloaded yet · checked once a day on any network", ui(NetbusState()).listSub)
        assertEquals("3,837 cameras · updated 15 Dec 2026 · checking…", ui(have, checking = true).listSub)
        val failing = ui(have.copy(lastError = "Couldn't reach netbus.in (timeout)", nextAttemptMs = now + 3600_000))
        assertEquals("3,837 cameras · updated 15 Dec 2026 · Couldn't reach netbus.in (timeout) · tries again today 10:30", failing.listSub)
        assertTrue(failing.listError)
    }

    @Test
    fun theCameraLine() {
        val synced = SpeedcamStatus(have.version!!, 3837, Instant.parse("2026-12-19T19:45:00Z"))
        assertEquals("Shows when the camera is connected", ui(have).camera)
        assertEquals("This camera's software has no speed-camera alerts yet", ui(have, CameraSpeedcams(connected = true)).camera)
        val on = CameraSpeedcams(connected = true, supported = true, read = true)
        assertEquals("Not synced yet", ui(have, on).camera)
        assertEquals("3,837 cameras, synced today 09:00", ui(have, on.copy(status = synced, sentAtMs = now - 30 * 60_000)).camera)
        assertEquals("3,837 cameras, list fetched today 01:15", ui(have, on.copy(status = synced)).camera)
        assertEquals(
            "4,120 cameras, list fetched 2 Dec 14:00 (an older list)",
            ui(have, on.copy(status = dtt.a800s.camera.fake.FakeSpeedcams.OLDER)).camera,
        )
        assertEquals("Sending to the camera…", ui(have, on.copy(sending = true)).camera)
    }

    @Test
    fun theOtherCamerasLine() {
        assertFalse(ui(NetbusState()).includeOther, "off until the driver turns it on")
        assertEquals("OpenStreetMap traffic-surveillance cameras. Not sent to the camera; many don't enforce speed", ui(NetbusState()).otherSub)
        assertEquals(
            "OpenStreetMap traffic-surveillance cameras (2,593). Not sent to the camera; many don't enforce speed",
            ui(have.copy(otherCount = 2593)).otherSub,
        )
        val on = ui(have.copy(includeOther = true, otherCount = 2593))
        assertTrue(on.includeOther)
        assertEquals("OpenStreetMap traffic-surveillance cameras (2,593). Sent to the camera; many don't enforce speed", on.otherSub)
    }

    @Test
    fun creditsBeforeAndAfterTheFirstDownload() {
        assertEquals(2, ui(NetbusState()).sources.size, "the licences' credits show before anything is fetched")
        assertEquals(
            "OpenStreetMap layer: © OpenStreetMap contributors via Geofabrik (ODbL 1.0)",
            SpeedcamText.credits(ui(have).sources),
        )
    }

    @Test
    fun theGateSwitch() {
        assertTrue(SettingGate.needsCheck("speedcam_volume"), "S9 as written: every camera setting")
        assertFalse(SettingGate.needsCheck("speedcam_volume", harmlessGated = false))
        assertFalse(SettingGate.needsCheck("speedcam_alerts", harmlessGated = false))
        assertTrue(SettingGate.needsCheck("watermark", harmlessGated = false), "only the harmless ones open up")
        assertTrue(SettingGate.needsCheck("speedcams_evil", harmlessGated = false))
    }

    @Test
    fun theCamerasSpeedcamSettings() {
        val specs = dtt.a800s.camera.fake.FakeData(Instant.ofEpochMilli(now), zone).schema
        assertEquals(
            listOf(
                "speedcam_alerts", "speedcam_volume", "speedcam_speak_when_speaker_off", "speedcam_types",
                "speedcam_overspeed", "speedcam_overspeed_tolerance", "speedcam_rest_reminder",
            ),
            specs.filter { SpeedcamSettings.owns(it.id) }.map { it.id },
        )
        assertTrue(SpeedcamSettings.isLevel(specs.first { it.id == "speedcam_volume" }), "0…100 in tens is a slider")
        assertTrue(SpeedcamSettings.isLevel(specs.first { it.id == "speedcam_overspeed_tolerance" }))
        assertFalse(SpeedcamSettings.isLevel(specs.first { it.id == "speedcam_types" }))
        assertFalse(SpeedcamSettings.isLevel(specs.first { it.id == "speedcam_rest_reminder" }), "Off is not a number")
        assertFalse(SpeedcamSettings.isLevel(specs.first { it.id == "ScreenTimeout" }), "30, 60, 300, 0 is not rising")
    }

    @Test
    fun speakWithTheSpeakerOff() {
        val data = dtt.a800s.camera.fake.FakeData(Instant.ofEpochMilli(now), zone)
        val spec = data.schema.first { it.id == "speedcam_speak_when_speaker_off" }
        assertTrue(SpeedcamSettings.owns(spec.id), "in Settings › Speed cameras, not a group of its own")
        assertEquals("Speed cameras", spec.group)
        assertEquals(listOf("ON", "OFF"), spec.options.map { it.value })
        assertFalse(SpeedcamSettings.isLevel(spec), "an On/Off choice, not a slider")
        assertEquals("OFF", data.initialValues[spec.id], "off by default: with the speaker off, alerts stay on the screen only")
        assertEquals(dtt.a800s.camera.ApplyMode.LIVE, spec.apply)
        assertFalse(SettingGate.needsCheck(spec.id, harmlessGated = false), "harmless like the other speed-camera settings")
    }

    private val en = VoicePackRef("e1", "en", "English · Kokoro Heart")
    private val hi = VoicePackRef("h1", "hi", "हिन्दी · Kokoro Alpha")

    @Test
    fun theAlertVoiceLine() {
        val carried = listOf(hi, en)
        val on = CameraSpeedcams(connected = true, supported = true, read = true)
        fun voice(cam: CameraSpeedcams, language: String = "en") = SpeedcamText.ui(have, false, cam, now, zone, Locale.UK, carried, language).voice!!
        assertEquals("English · Kokoro Heart\nThe camera's voice shows when it is connected", voice(CameraSpeedcams()).sub)
        assertEquals("हिन्दी · Kokoro Alpha\nReading the camera…", voice(on, "hi").sub)
        assertEquals("हिन्दी · Kokoro Alpha\nOn the camera: none yet (it chimes)", voice(on.copy(voice = SpeedcamVoiceStatus(null)), "hi").sub)
        val enOnCamera = on.copy(voice = SpeedcamVoiceStatus(VoicePackInfo("e1", "en", "English · Kokoro Heart")))
        assertEquals("हिन्दी · Kokoro Alpha\nOn the camera: English · Kokoro Heart", voice(enOnCamera, "hi").sub)
        assertEquals("हिन्दी · Kokoro Alpha\nSending to the camera…", voice(enOnCamera.copy(voiceSending = true), "hi").sub)
        val hiOnCamera = on.copy(voice = SpeedcamVoiceStatus(VoicePackInfo("h1", "hi", "हिन्दी · Kokoro Alpha")))
        assertEquals("हिन्दी · Kokoro Alpha\nOn the camera: हिन्दी · Kokoro Alpha", voice(hiOnCamera, "hi").sub)
        // English first; each with its label in English words; the chosen one selected.
        val options = voice(hiOnCamera, "hi").options
        assertEquals(listOf("en", "hi"), options.map { it.language })
        assertEquals(listOf("English · Kokoro Heart", "हिन्दी · Kokoro Alpha"), options.map { it.label })
        assertEquals(listOf("English · Kokoro Heart", "Hindi · Kokoro Alpha"), options.map { it.sub })
        assertEquals(listOf(false, true), options.map { it.selected })
        // A language the app does not carry shows (and sends) English.
        assertEquals(listOf(true, false), voice(on, "ta").options.map { it.selected })
        // No carried voice: no row (the camera chimes).
        assertEquals(null, SpeedcamText.ui(have, false, on, now, zone, Locale.UK).voice)
    }

    @Test
    fun voiceNames() {
        assertEquals("Hindi · Kokoro Alpha", SpeedcamVoices.englishLabel(hi))
        assertEquals("English · Kokoro Heart", SpeedcamVoices.englishLabel(en))
        assertEquals("Hindi", SpeedcamVoices.englishLabel(VoicePackRef("x", "hi", "हिन्दी")))
        assertEquals(hi, SpeedcamVoices.pick(listOf(en, hi), "hi"))
        assertEquals(en, SpeedcamVoices.pick(listOf(hi, en), "fr"))
        assertEquals(hi, SpeedcamVoices.pick(listOf(hi), "en"))
        assertEquals(null, SpeedcamVoices.pick(emptyList(), "en"))
        val fa = VoicePackRef("f", "fa", "فارسی · Ava")
        val es = VoicePackRef("s", "es", "Español · Kokoro Dora")
        assertEquals("Persian · Ava", SpeedcamVoices.englishLabel(fa))
        assertEquals(listOf(en, hi, es, fa), SpeedcamVoices.ordered(listOf(fa, es, hi, en)))
    }
}
