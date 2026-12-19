package dtt.a800s.camera

import dtt.a800s.camera.logic.OnTheVideo
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** H3: the camera screen's "On the video" group (Logo, Speed, Place) built from camweb's schema. */
class OnTheVideoTest {
    private fun spec(id: String, group: String, label: String = id, apply: ApplyMode = ApplyMode.LIVE) =
        SettingSpec(id, group, label, null, SettingType.ENUM, listOf(SettingOption("ON", "On"), SettingOption("OFF", "Off")), apply = apply)

    /** Phase 1 camweb's order (camweb/src/settings.rs, then the web UI and watermark rows). */
    private val camweb = listOf(
        spec("VideoRes", "Recording"),
        spec("GSensor", "Safety"),
        spec("SpeedStamp", "Watermark", "Speed watermark"),
        spec("GpsStamp", "Watermark", "GPS coordinates watermark"),
        spec("SpeedUnit", "Watermark", "Speed unit"),
        spec("DateTimeFormat", "Watermark", "Date format"),
        spec("LCDPower", "Device"),
        spec("web_on_home_wifi", "Web UI"),
        spec("watermark", "Watermark", "DTT OS logo on clips", ApplyMode.RESTART),
    )

    @Test
    fun camwebSchemaGetsTheCameraScreensGroup() {
        val groups = OnTheVideo.regroup(camweb)
        assertEquals(listOf("Recording", "Safety", "On the video", "Device", "Web UI"), groups.map { it.first })
        val video = groups.first { it.first == "On the video" }.second
        assertEquals(listOf("watermark", "SpeedStamp", "GpsStamp", "SpeedUnit", "DateTimeFormat"), video.map { it.id })
        assertEquals(listOf("Logo", "Speed", "Place", "Speed unit", "Date format"), video.map { it.label })
        assertTrue(video.take(3).all { it.help!!.endsWith("Applies at next camera start") })
        assertTrue(video.all { it.group == "On the video" || it.id in setOf("SpeedUnit", "DateTimeFormat") })
        assertEquals(camweb.size, groups.sumOf { it.second.size }, "nothing lost or shown twice")
    }

    @Test
    fun aCameraWithoutTheLogoShowsSpeedAndPlace() {
        val groups = OnTheVideo.regroup(camweb.filter { it.id != "watermark" })
        assertEquals(listOf("Speed", "Place", "Speed unit", "Date format"), groups.first { it.first == "On the video" }.second.map { it.label })
    }

    @Test
    fun aSchemaWithoutOnVideoSettingsIsUnchanged() {
        val plain = listOf(spec("A", "Recording"), spec("B", "Device"), spec("C", "Recording"))
        assertEquals(listOf("Recording" to listOf("A", "C"), "Device" to listOf("B")), OnTheVideo.regroup(plain).map { (g, s) -> g to s.map { it.id } })
    }

    @Test
    fun aCameraThatNamesTheGroupItselfWorksToo() {
        val groups = OnTheVideo.regroup(listOf(spec("A", "Recording"), spec("watermark", "On the video"), spec("SpeedStamp", "On the video")))
        assertEquals(listOf("Recording", "On the video"), groups.map { it.first })
        assertEquals(listOf("Logo", "Speed"), groups[1].second.map { it.label })
    }

    @Test
    fun logoSpeedAndPlaceApplyAtTheNextStart() {
        assertTrue(OnTheVideo.appliesAtNextStart("watermark", ApplyMode.RESTART))
        assertTrue(OnTheVideo.appliesAtNextStart("SpeedStamp", ApplyMode.LIVE), "like the camera screen: not verified live")
        assertTrue(OnTheVideo.appliesAtNextStart("GpsStamp", null))
        assertTrue(OnTheVideo.appliesAtNextStart("VideoRes", ApplyMode.RESTART))
        assertFalse(OnTheVideo.appliesAtNextStart("SpeedUnit", ApplyMode.LIVE))
    }
}
