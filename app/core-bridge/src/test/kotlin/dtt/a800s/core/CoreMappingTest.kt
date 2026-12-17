package dtt.a800s.core

import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.PairingWindowState
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.SdState
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.TimeSource
import kotlinx.coroutines.runBlocking
import org.testng.annotations.Test
import uniffi.dtt_core.CameraSection
import uniffi.dtt_core.CamerasSection
import uniffi.dtt_core.ClipEntry
import uniffi.dtt_core.DeviceSection
import uniffi.dtt_core.DttException
import uniffi.dtt_core.EventKind
import uniffi.dtt_core.FileEntry
import uniffi.dtt_core.FilesPage
import uniffi.dtt_core.GpsSection
import uniffi.dtt_core.Hello
import uniffi.dtt_core.PairingInfo
import uniffi.dtt_core.RecordingSection
import uniffi.dtt_core.SdSection
import uniffi.dtt_core.Status
import java.time.Instant
import java.time.LocalDateTime
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** dtt-core records → app model. Builds UniFFI records only; libdtt_core is never loaded. */
class CoreMappingTest {

    private fun status(
        device: DeviceSection? = null, recording: RecordingSection? = null, cameras: CamerasSection? = null,
        sd: SdSection? = null, gps: GpsSection? = null,
    ) = Status(device, recording, cameras, sd, gps, null, null, null, null, null)

    @Test
    fun helloKeepsOnlyImplementedFeatures() {
        val h = CoreMapping.hello(
            Hello(
                1u, "1.0", "dtt-os-a800s", "A800S", "7f2c1c0e5b7d2468", "DTT-A800S-7F2C", "e1",
                "2026-12-17T10:15:00+05:30", true, false, PairingInfo("open", 87u, 5u),
                listOf("events", "still", "live", "files", "gps", "moments", "incident", "settings", "time", "update", "brand_new"),
            ),
        )
        assertEquals(setOf(Feature.EVENTS, Feature.STILL, Feature.FILES, Feature.MOMENTS, Feature.SETTINGS, Feature.TIME), h.features)
        assertEquals(PairingWindowState.OPEN, h.pairing.state)
        assertEquals(5, h.pairing.attemptsLeft)
        assertEquals(Instant.parse("2026-12-17T04:45:00Z"), h.time)
    }

    @Test
    fun stateMergeReplacesWholeSections() {
        val first = status(
            device = DeviceSection("id", "A800S", "0.2.4", "1.0", 10u, "2026-12-17T04:45:00Z", false, "unset", 0, "e1"),
            recording = RecordingSection("recording", "normal", true, "2026-12-17T04:40:00Z", false),
            sd = SdSection("ok", 64_000_000_000u, 20_000_000_000u, 1_000_000_000u, 12.5, true),
        )
        val delta = status(sd = SdSection("slow", 64_000_000_000u, 19_000_000_000u, null, null, null))
        val s = CoreMapping.state(CoreMapping.merge(first, delta))
        assertEquals(RecordingState.RECORDING, s.recording?.state, "untouched section kept")
        assertEquals(SdState.SLOW, s.sd?.state)
        assertEquals(0L, s.sd?.protectedBytes, "a section is replaced whole, not field by field")
        assertEquals(TimeSource.UNSET, s.device?.timeSource)
    }

    @Test
    fun unknownWireValuesMapToUnknown() {
        val s = CoreMapping.state(
            status(
                recording = RecordingSection("rebooting", null, null, null, null),
                cameras = CamerasSection(CameraSection("ok", "1920x1080", 30.0, "h265"), CameraSection("weird", null, null, null)),
                gps = GpsSection("3d", 9u, 12.9, 77.6, 10.0, 90.0, 0.9),
            ),
        )
        assertEquals(RecordingState.UNKNOWN, s.recording?.state)
        assertEquals(dtt.a800s.camera.FeedState.UNKNOWN, s.cameras[CameraSide.REAR]?.state)
        assertEquals(30, s.cameras[CameraSide.FRONT]?.fps)
        assertEquals(GpsFix.FIX_3D, s.gps?.fix)
    }

    @Test
    fun filesAndEvents() {
        val page = CoreMapping.page(
            FilesPage(
                listOf(
                    ClipEntry(
                        "EV20261217-101642-000201", "Event", "EV", "2026-12-17T10:16:42", 201u, 60.0, true, "gsensor", true,
                        listOf(
                            FileEntry("front", "EV20261217-101642-000201F.mp4", "Event/Front/EV20261217-101642-000201F.mp4", 123u, "2026-12-17T04:47:42Z", "video", false, true, null),
                            FileEntry("side", "x", "x", 1u, null, null, null, null, null),
                        ),
                    ),
                ),
                "next", null,
            ),
        )
        val c = page.items.single()
        assertEquals(ClipCategory.EVENT, c.category)
        assertEquals(LocalDateTime.of(2026, 12, 17, 10, 16, 42), c.localTime)
        assertEquals(1, c.files.size, "unknown camera side dropped")
        assertEquals("next", page.nextCursor)
        val e = CoreMapping.event(EventKind.Gsensor(1.4, false, listOf("a")), Instant.EPOCH, 7)
        assertIs<CameraEvent.GSensor>(e)
        assertEquals(7L, e.historyId)
    }

    @Test
    fun settingsAreSchemaDriven() {
        val doc = CoreMapping.settings(
            """{"schema":[{"id":"Audio","group":"Recording","label":"Microphone","type":"bool","apply":"live"},
               {"id":"VideoRes","group":"Recording","label":"Video","type":"enum","options":[{"value":"4K","label":"4K 2160p"}],"apply":"restart"},
               {"id":"Gain","group":"x","label":"Gain","type":"int","min":0,"max":5,"apply":"live"}],
               "values":{"Audio":true,"VideoRes":"4K","Gain":3}}""",
        )
        assertEquals(listOf(SettingType.BOOL, SettingType.ENUM, SettingType.INT), doc.schema.map { it.type })
        assertEquals(mapOf("Audio" to "true", "VideoRes" to "4K", "Gain" to "3"), doc.values)
        assertEquals("""{"Audio":false,"Gain":4,"VideoRes":"4K"}""", CoreMapping.settingsPatch(mapOf("Audio" to "false", "Gain" to "4", "VideoRes" to "4K"), doc.schema))
        assertEquals(mapOf("VideoRes" to ApplyMode.RESTART), CoreMapping.applied("""{"VideoRes":"restart"}"""))
    }

    @Test
    fun errorsKeepCodeStatusAndDetail() {
        val e = CoreMapping.error(DttException.Api(429u, "rate_limited", "one start per second", 1u))
        assertEquals("rate_limited", e.code)
        assertEquals(429, e.httpStatus)
        assertEquals(1, e.retryAfterS)
        assertTrue("one start per second" in (e.message ?: ""))
        assertEquals(ErrorCodes.NOT_CONNECTED, CoreMapping.error(DttException.Timeout()).code)
        assertEquals("bad_signature", CoreMapping.error(DttException.Pairing("bad_signature", "wrong code")).code)
    }

    @Test
    fun bindRejectsHostNamesWithANetworkHandle() {
        val repo = CoreCameraRepository()
        val e = assertFailsWith<CameraApiException> { repo.bind(LinkBinding(42, address = "camera.local")) }
        assertEquals(ErrorCodes.INVALID_VALUE, e.code)
        repo.bind(null)
        val notBound = assertFailsWith<CameraApiException> { runBlocking { repo.hello() } }
        assertEquals(ErrorCodes.NOT_CONNECTED, notBound.code)
        assertNull(CoreMapping.instant("not a time"))
    }
}
