package dtt.a800s.core

import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraUpdate
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipIndex
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.FragmentCheck
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.UpdateState
import dtt.a800s.camera.Feature
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.PairingWindowState
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.SdState
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.TimeSource
import dtt.a800s.camera.logic.Fmp4Index
import kotlinx.coroutines.runBlocking
import org.testng.annotations.Test
import uniffi.dtt_core.CameraSection
import uniffi.dtt_core.CamerasSection
import uniffi.dtt_core.ClipEntry
import uniffi.dtt_core.ClipFragment
import uniffi.dtt_core.ClipIndex as CoreClipIndex
import uniffi.dtt_core.DeviceSection
import uniffi.dtt_core.CursorStep
import uniffi.dtt_core.DttException
import uniffi.dtt_core.EventMessage
import uniffi.dtt_core.MessageType
import uniffi.dtt_core.Event
import uniffi.dtt_core.EventKind
import uniffi.dtt_core.FileEntry
import uniffi.dtt_core.PerfGpsSection
import uniffi.dtt_core.PerfLapSection
import uniffi.dtt_core.PerfSatSystems
import uniffi.dtt_core.ResultDetail
import uniffi.dtt_core.ResultSummary
import uniffi.dtt_core.TestSetup as CoreTestSetup
import uniffi.dtt_core.FilesPage
import uniffi.dtt_core.GpsSection
import uniffi.dtt_core.PerformanceSection
import uniffi.dtt_core.FolderSummary
import uniffi.dtt_core.GpsLogInfo
import uniffi.dtt_core.GpsPoint
import uniffi.dtt_core.Hello
import uniffi.dtt_core.HistoryEntry
import uniffi.dtt_core.ItemError
import uniffi.dtt_core.LiveMessage
import uniffi.dtt_core.PairingInfo
import uniffi.dtt_core.RecordingSection
import uniffi.dtt_core.SdSection
import uniffi.dtt_core.Status
import uniffi.dtt_core.UpdateCurrent
import uniffi.dtt_core.UpdateStaged
import uniffi.dtt_core.Verification
import java.io.File
import java.time.Instant
import java.time.LocalDateTime
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** dtt-core records → app model. Builds UniFFI records only; libdtt_core is never loaded. */
class CoreMappingTest {

    private fun status(
        device: DeviceSection? = null, recording: RecordingSection? = null, cameras: CamerasSection? = null,
        sd: SdSection? = null, gps: GpsSection? = null, performance: PerformanceSection? = null,
    ) = Status(device, recording, cameras, sd, gps, null, null, null, null, null, performance)

    @Test
    fun helloKeepsWhatTheRealCameraOffers() {
        // A46: hello.features of the run-3 image (cardv boot, then the recorderd switch boot).
        for (wire in listOf(
            "events,live,files,gps,settings,actions,time,clients,performance,speedcams",
            "events,still,live,files,gps,thumbs,moments,not_event,incident,settings,actions,time,clients,performance,speedcams",
            "events,still,live,files,gps,thumbs,clip_index,moments,not_event,incident,settings,actions,time,clients,performance,speedcams",
        )) {
            val offered = wire.split(',')
            val h = CoreMapping.hello(
                Hello(1u, "1.1", "dtt-os-a800s", "A800S", "7f2c1c0e5b7d2468", "DTT-A800S-7F2C", "e1", "2026-12-20T08:10:00+05:30", true, true, null, offered),
            )
            assertEquals(Feature.parse(offered), h.features, wire)
            assertTrue(Feature.SPEEDCAMS in h.features, "Settings › Speed cameras and SpeedcamPush need it")
        }
    }

    /** A second list of features here hid speed cameras once (A46) and the start picture later. */
    @Test
    fun everyFeatureTheAppKnowsGetsThrough() {
        val h = CoreMapping.hello(
            Hello(1u, "1.1", "dtt-os-a800s", "A800S", "7f2c1c0e5b7d2468", "DTT-A800S-7F2C", "e1", "2026-12-20T08:10:00+05:30", true, true, null, Feature.entries.map { it.wire }),
        )
        assertEquals(Feature.entries.toSet(), h.features)
    }

    @Test
    fun helloDropsOnlyUnknownFeatures() {
        val h = CoreMapping.hello(
            Hello(
                1u, "1.0", "dtt-os-a800s", "A800S", "7f2c1c0e5b7d2468", "DTT-A800S-7F2C", "e1",
                "2026-12-17T10:15:00+05:30", true, false, PairingInfo("open", 87u, 5u, "pending"),
                listOf("events", "still", "live", "files", "gps", "moments", "incident", "settings", "time", "update", "clients", "network", "performance", "brand_new"),
            ),
        )
        assertEquals(
            setOf(
                Feature.EVENTS, Feature.STILL, Feature.LIVE, Feature.FILES, Feature.GPS, Feature.MOMENTS, Feature.INCIDENT,
                Feature.SETTINGS, Feature.TIME, Feature.UPDATE, Feature.CLIENTS, Feature.NETWORK, Feature.PERFORMANCE,
            ),
            h.features,
            "unknown flags dropped",
        )
        assertEquals(PairingWindowState.OPEN, h.pairing.state)
        assertEquals(5, h.pairing.attemptsLeft)
        assertEquals("pending", h.pairing.approval)
        assertEquals(Instant.parse("2026-12-17T04:45:00Z"), h.time)
    }

    @Test
    fun stateMergeReplacesWholeSections() {
        val first = status(
            device = DeviceSection("id", "A800S", "0.2.4", "1.0", 10u, "2026-12-17T04:45:00Z", false, "unset", 0, "e1", "IN"),
            recording = RecordingSection("recording", "normal", true, "2026-12-17T04:40:00Z", false),
            sd = SdSection("ok", 64_000_000_000u, 20_000_000_000u, 1_000_000_000u, 12.5, true),
        )
        val delta = status(sd = SdSection("slow", 64_000_000_000u, 19_000_000_000u, null, null, null))
        val s = CoreMapping.state(CoreMapping.merge(first, delta))
        assertEquals(RecordingState.RECORDING, s.recording?.state, "untouched section kept")
        assertEquals(SdState.SLOW, s.sd?.state)
        assertEquals(0L, s.sd?.protectedBytes, "a section is replaced whole, not field by field")
        assertEquals(TimeSource.UNSET, s.device?.timeSource)
        assertEquals("IN", s.device?.country)
    }

    @Test
    fun performanceSectionSurvivesMergesAndResultsMap() {
        val perf = PerformanceSection("armed", "gps_fix", null, null, null, null, "r1")
        val merged = CoreMapping.merge(status(performance = perf), status(sd = SdSection("ok", 1u, 1u, null, null, null)))
        assertEquals(perf, merged.performance, "a delta without the section keeps it")
        val e = CoreMapping.event(EventKind.PerformanceResult("r1", "accel", 4.2, "good"), Instant.EPOCH, 3)
        assertEquals(CameraEvent.PerformanceResult(Instant.EPOCH, 3, "r1", "accel", 4.2, "good"), e)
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

    /** The camera's answers are not authenticated: a name must not become a path on the phone. */
    @Test
    fun fileNamesThatAreNotPlainNamesAreDropped() {
        fun file(name: String, camera: String = "front") = FileEntry(camera, name, "Event/Front/x.mp4", 1u, null, "video", false, true, null)
        fun clip(id: String, vararg files: FileEntry) =
            ClipEntry(id, "Event", "EV", "2026-12-17T10:16:42", 201u, 60.0, true, "gsensor", true, files.toList())
        val good = "EV20261217-101642-000201F.mp4"
        val page = CoreMapping.page(
            FilesPage(
                listOf(
                    clip("Event/a", file("../../../data/data/dtt.a800s/no_backup/pairing.bin"), file(good, "rear")),
                    clip("Event/b", file("../x.mp4")),
                    clip("Event/c", file(good)),
                ),
                null, null,
            ),
        )
        assertEquals(listOf("Event/a", "Event/c"), page.items.map { it.id }, "a clip without a usable file is left out")
        assertEquals(listOf(good), page.items.first().files.map { it.name })
        for (bad in listOf("", ".", "..", ".hidden", "a/b", "a\\b", "a\u0000b", "a\nb")) assertFalse(CoreMapping.plainName(bad), bad)
        assertTrue(CoreMapping.plainName(good))
    }

    /** recorderd's schema: number options go back as numbers, strings of digits stay strings. */
    @Test
    fun clipIndexKeepsEveryNumber() {
        val ix = CoreMapping.clipIndex(
            CoreClipIndex(
                5_000_000_000uL, "\"5-1\"", 1_204uL, 1u, 90_000u,
                listOf(ClipFragment(1_204uL, 2_000uL, 0uL, 45_000uL, 3_000uL), ClipFragment(4_999_990_000uL, 10_000uL, 45_000uL, 45_000uL, null)),
            ),
        )
        assertEquals(
            ClipIndex(
                5_000_000_000, "\"5-1\"", 1_204, 1, 90_000,
                listOf(Fmp4Index.Fragment(1_204, 2_000, 0, 45_000, 3_000), Fmp4Index.Fragment(4_999_990_000, 10_000, 45_000, 45_000, null)),
            ),
            ix,
        )
    }

    @Test
    fun numberOptionsArePatchedAsNumbers() {
        val doc = CoreMapping.settings(
            """{"schema":[{"id":"clip_length_s","type":"enum","options":[{"value":60,"label":"1 minute"},{"value":120,"label":"2 minutes"}],"apply":"live"},
               {"id":"anti_flicker","type":"enum","options":[{"value":"off"},{"value":"50"},{"value":"60"}],"apply":"live"},
               {"id":"name","type":"string","apply":"live"}],
               "values":{"clip_length_s":60,"anti_flicker":"60","name":"7"}}""",
        )
        assertEquals("60", doc.values["clip_length_s"])
        assertEquals("60", doc.schema.first().options.first().value, "the row finds its chosen option")
        assertEquals(
            """{"clip_length_s":120,"anti_flicker":"50","name":"7"}""",
            CoreMapping.settingsPatch(linkedMapOf("clip_length_s" to "120", "anti_flicker" to "50", "name" to "7"), doc.schema),
        )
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
    fun revocationAndClosedObjectsMapToTheErrorModel() {
        assertEquals(ErrorCodes.REVOKED, CoreMapping.error(DttException.Closed(4002u, "revoked")).code)
        assertEquals(ErrorCodes.NOT_CONNECTED, CoreMapping.error(DttException.Closed(1006u, "")).code, "other closes reconnect")
        assertEquals(ErrorCodes.AUTH_REQUIRED, CoreMapping.error(DttException.NotPaired()).code)
        assertEquals("no_thumbnail", CoreMapping.error(DttException.Api(404u, "no_thumbnail", "none", null)).code)
        assertEquals(ErrorCodes.NOT_CONNECTED, CoreMapping.error(IllegalStateException("DttClient object has already been destroyed")).code)
        assertEquals("io_error", CoreMapping.error(java.io.IOException("disk full")).code)
        assertEquals(ErrorCodes.PHONE_FULL, CoreMapping.error(DttException.File(true, "no space")).code)
        assertEquals("io_error", CoreMapping.error(DttException.File(false, "denied")).code)
        assertFailsWith<IllegalArgumentException> { CoreMapping.error(IllegalArgumentException("a bug, not a camera error")) }
    }

    @Test
    fun liveMessagesAndLists() {
        assertEquals(LiveFrame.Meta("avc1.640028", 1920, 1080, "h264"), CoreMapping.liveFrame(LiveMessage.Meta("avc1.640028", "h264", 1920u, 1080u)))
        val f = assertIs<LiveFrame.Media>(CoreMapping.liveFrame(LiveMessage.Fragment(byteArrayOf(1), true)))
        assertTrue(f.keyFrame)
        assertEquals(LiveFrame.End("heat", "too hot"), CoreMapping.liveFrame(LiveMessage.Stopped("heat", "too hot")))
        val sum = CoreMapping.summary(listOf(FolderSummary("Event", "front", 3u, 300u, 20u), FolderSummary("Mystery", "front", 1u, 1u, 0u)))
        assertEquals(listOf(dtt.a800s.camera.FilesSummary(ClipCategory.EVENT, CameraSide.FRONT, 3, 300, 20)), sum)
        val del = CoreMapping.deleted(uniffi.dtt_core.DeleteResult(listOf("a"), mapOf("b" to ItemError("protected", "locked"))))
        assertEquals("protected", del.failed.getValue("b").code)
        val log = CoreMapping.gpsLog(GpsLogInfo("GPSData000001.txt", 10u, "2026-12-17T04:47:42Z"))
        assertEquals(Instant.parse("2026-12-17T04:47:42Z"), log.modifiedAt)
        val p = CoreMapping.gpsPoint(GpsPoint(1_766_000_000, 12.97, 77.59, null, null, listOf(0.1, null, null), null))
        assertEquals(null, p.speed)
        assertEquals(null, p.heading)
        // Core has converted the A800S line `…,8282,564,…` (lab; the video read 20 km/h) to
        // 20.304 km/h and 82.82°: the mapping passes them on unchanged (one conversion only).
        val a800s = CoreMapping.gpsPoint(GpsPoint(1_797_154_509, 12.97, 77.59, 20.304, 82.82, emptyList(), null))
        assertEquals(20.304, a800s.speed)
        assertEquals(82.82, a800s.heading)
        val h = CoreMapping.history(HistoryEntry("2026-12-17T04:47:42Z", Event(9u, EventKind.Gsensor(1.1, true, listOf("c")))))
        assertEquals(9L, h.historyId)
        assertEquals(Instant.parse("2026-12-17T04:47:42Z"), h.time)
    }

    @Test
    fun verificationActionsAndUpdates() {
        val ok = CoreMapping.verification("Event/Front/x.mp4", Verification(true, true, true, listOf(true, true), true, null))
        assertTrue(ok.ok)
        val badFragment = CoreMapping.verification("p", Verification(true, true, true, listOf(true, false), true, "fragment 1"))
        assertEquals(listOf(FragmentCheck.OK, FragmentCheck.MISMATCH), badFragment.fragments)
        assertFalse(badFragment.ok)
        assertFalse(CoreMapping.verification("p", Verification(true, false, false, emptyList(), false, "format")).ok, "a bad manifest fails the file")
        assertFalse(CoreMapping.verification("p", Verification(false, false, false, emptyList(), false, "signature")).ok)
        assertEquals(CameraAction.entries.size, CameraAction.entries.map(CoreMapping::action).toSet().size)
        val u = CoreMapping.update(uniffi.dtt_core.UpdateStatus("verified", UpdateCurrent("0.2.4", 2u), UpdateStaged("0.3.0", "ab"), 100.0, null, false))
        assertEquals(UpdateState.VERIFIED, u.state)
        assertEquals(false, u.armed, "a camera that is not armed says so")
        assertEquals("0.2.4" to 2, u.currentVersion to u.currentCounter)
        assertEquals("ab", u.stagedSha256)
    }

    @Test
    fun resumeTagsLiveNextToTheFile() {
        val dir = File.createTempFile("dtt-dl", "").apply { delete(); mkdirs() }
        try {
            val f = File(dir, "EV20261217-101642-000201F.mp4")
            assertNull(ResumeTags.read(f))
            ResumeTags.write(f, "\"1766-61234567\"")
            assertEquals(File(dir, ".EV20261217-101642-000201F.mp4.etag"), ResumeTags.fileFor(f))
            assertEquals("\"1766-61234567\"", ResumeTags.read(f))
            ResumeTags.write(f, null)
            assertNull(ResumeTags.read(f), "a growing file has no ETag: nothing to resume against")
        } finally {
            dir.deleteRecursively()
        }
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

    // ---- performance (API §17) ----

    private val quarter = CoreTestSetup("accel", "custom", 0.0, 0.0, true, null, null, "mph", 402.336)

    @Test
    fun performanceSectionMergesAndMaps() {
        val perf = PerformanceSection(
            "armed", null, quarter, PerfGpsSection(10.0, "3d", 14u, "good", "chip", PerfSatSystems(8u, null, 2u, 4u)), null,
            PerfLapSection("off", null, 0u, null, null, null, null), "20261217-101500-a",
        )
        val first = status(performance = perf)
        val merged = CoreMapping.state(CoreMapping.merge(first, status(sd = SdSection("ok", 1u, 1u, null, null, null))))
        val p = merged.performance!!
        assertEquals("armed", p.state)
        assertEquals(402.336, p.test?.endDistanceM)
        assertEquals(mapOf("gps" to 8, "galileo" to 2, "bds" to 4), p.gps?.used)
        assertEquals("20261217-101500-a", p.lastResultId)
        assertNull(CoreMapping.state(status()).performance)
    }

    @Test
    fun performanceResultEventAndRecordsMap() {
        val e = CoreMapping.event(EventKind.PerformanceResult("20261217-101500-a", "accel", 12.81, "good"), Instant.EPOCH, 3)
        assertEquals(CameraEvent.PerformanceResult(Instant.EPOCH, 3, "20261217-101500-a", "accel", 12.81, "good"), e)
        val app = CorePerfMapping.test(quarter)
        assertEquals(quarter, CorePerfMapping.test(app), "a setup goes to the camera as it came")
        val r = CorePerfMapping.result(
            ResultSummary(
                "20261217-101500-a", "accel", quarter, "2026-12-17T04:45:00Z", "2026-12-17T10:15:00", 12.81, 402.34, 0.0, null, null, 0.61,
                49.2, -1.2, -0.3, "fair", listOf("gap"), "gps", 10.0, 0.4, 9u, 1.1, null, emptyList(),
            ),
        )
        assertEquals(Instant.parse("2026-12-17T04:45:00Z"), r.startedAt)
        assertEquals(49.2, r.trapSpeedMps)
        assertEquals(-0.3, r.slopePct)
        assertEquals(listOf("gap"), r.qualityNotes)
        val d = CorePerfMapping.detail(ResultDetail(ResultSummary(
            "x", "lap", null, "2026-12-17T04:45:00Z", null, 25.1, 1500.0, null, null, null, null, null, null, null, "good", emptyList(), "gps", 10.0, 0.1, null, null, 3u, emptyList(),
        ), emptyList(), null, listOf(uniffi.dtt_core.TracePoint(-0.5, 0.0, 0.0, null, null, null, null, 921.5))))
        assertEquals(3, d.result.laps)
        assertEquals(921.5, d.trace.single().altM)
    }

    @Test
    fun speedcamStatusMapsAndClampsTheCount() {
        val s = CoreMapping.speedcams(
            uniffi.dtt_core.SpeedcamStatus(
                "2026-12-15-0123456789ab", 3837uL, "2026-12-20T08:00:00Z",
                listOf(uniffi.dtt_core.SpeedcamSource("netbus.in OpenStreetMap layer", "ODbL 1.0", "© OpenStreetMap contributors via Geofabrik", "2026-12-15")),
            ),
        )
        assertEquals("2026-12-15-0123456789ab", s.version)
        assertEquals(3837, s.count)
        assertEquals(Instant.parse("2026-12-20T08:00:00Z"), s.fetchedAt)
        assertEquals("ODbL 1.0", s.sources.single().licence)
        val odd = CoreMapping.speedcams(uniffi.dtt_core.SpeedcamStatus("v", ULong.MAX_VALUE, "yesterday", emptyList()))
        assertEquals(Int.MAX_VALUE, odd.count)
        assertNull(odd.fetchedAt)
    }

    @Test
    fun performanceSamplesBecomeUpdatesAndLeaveTheStatusAlone() {
        // A47: the camera sends about 8 `performance` frames a second (unnumbered, §17.2); they
        // used to be dropped, so Performance showed "–" while the camera streamed valid fixes.
        val sample = uniffi.dtt_core.LiveSample(
            "2026-12-20T02:30:47.400Z", true, 12.5, 88.0, null, null, 5u, 10.0, 0.1, null, "gps", 27.9, 14.2, 1830.0, 129.0, null, null,
        )
        val m = EventMessage(MessageType.PERFORMANCE, "5e7e129d5c93835d", 414uL, "2026-12-20T02:30:46Z", null, null, null, null, sample)
        val before = status(recording = RecordingSection("recording", "normal", false, null, false))
        val (after, update) = CoreMapping.onMessage(CursorStep.Sample, m, before) { Instant.EPOCH }
        assertEquals(before, after, "a sample never changes the status")
        val p = assertIs<CameraUpdate.Performance>(update)
        assertEquals(12.5, p.sample.speedMps)
        assertEquals(27.9, p.sample.maxSpeedMps)
        assertEquals(Instant.parse("2026-12-20T02:30:47.400Z"), p.sample.time)
        assertEquals(RecordingState.RECORDING, p.state.recording?.state)
        // Steps that are not for display emit nothing.
        for (step in listOf(CursorStep.Ignore, CursorStep.Duplicate, CursorStep.Gap)) {
            assertNull(CoreMapping.onMessage(step, m, before) { Instant.EPOCH }.second, "$step")
        }
    }

    @Test
    fun snapshotStateAndEventMessagesStillApply() {
        val snap = EventMessage(MessageType.SNAPSHOT, "s", 1uL, "2026-12-20T02:30:46Z", null, true, status(recording = RecordingSection("recording", "normal", false, null, false)), null, null)
        val (s1, u1) = CoreMapping.onMessage(CursorStep.Snapshot(true), snap, null) { Instant.EPOCH }
        assertTrue(assertIs<CameraUpdate.State>(u1).lost)
        val delta = EventMessage(MessageType.STATE, "s", 2uL, "2026-12-20T02:30:47Z", null, null, status(sd = SdSection("ok", 128uL, 64uL, 0uL, null, true)), null, null)
        val (s2, u2) = CoreMapping.onMessage(CursorStep.Apply, delta, s1) { Instant.EPOCH }
        val st = assertIs<CameraUpdate.State>(u2).state
        assertEquals(RecordingState.RECORDING, st.recording?.state, "merged with the snapshot")
        assertEquals(SdState.OK, st.sd?.state)
        val ev = EventMessage(MessageType.EVENT, "s", 3uL, "2026-12-20T02:30:48Z", null, null, null, Event(7uL, EventKind.RecordingError("x")), null)
        val (s3, u3) = CoreMapping.onMessage(CursorStep.Apply, ev, s2) { Instant.EPOCH }
        assertEquals(s2, s3)
        assertIs<CameraEvent.RecordingError>(assertIs<CameraUpdate.Event>(u3).event)
    }
}
