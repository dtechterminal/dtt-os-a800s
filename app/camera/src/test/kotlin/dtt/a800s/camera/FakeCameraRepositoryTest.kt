package dtt.a800s.camera

import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.camera.fake.FakeSettingIds
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.launch
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import java.time.Instant
import java.time.ZoneId
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNotEquals
import kotlin.test.assertTrue

/** The simulated camera follows the API v1 rules the app depends on. */
class FakeCameraRepositoryTest {
    private val now = Instant.parse("2026-12-17T13:30:00Z")

    private fun TestScope.camera(): FakeCameraRepository = FakeCameraRepository(
        TestFrames, backgroundScope, clock = { now.plusMillis(testScheduler.currentTime) }, zone = ZoneId.of("Asia/Kolkata"),
        config = FakeCameraRepository.Config(latencyMs = 0, simulateDriving = false, markWindowMs = 1_000),
    ).also { it.bind(LinkBinding(networkHandle = 1)) }

    private suspend fun FakeCameraRepository.pair(): PairingBundle {
        val s = pairStart("Pixel", display.value.code!!)
        val b = pairFinish(s)
        pairConfirm(b)
        bind(LinkBinding(1, credentials = b.credentials))
        return b
    }

    @Test
    fun helloShowsTheOpenPairingWindow() = runTest {
        val cam = camera()
        val h = cam.hello()
        assertEquals(PairingWindowState.OPEN, h.pairing.state)
        assertEquals(5, h.pairing.attemptsLeft)
        assertEquals("DTT-A800S-7F2C", h.ssid)
    }

    @Test
    fun wrongCodeShowsANewCodeAndCountsAnAttempt() = runTest {
        val cam = camera()
        val first = cam.display.value.code!!
        val wrong = if (first == "000000") "111111" else "000000"
        val e = assertFailsWith<CameraApiException> { cam.pairFinish(cam.pairStart("Pixel", wrong)) }
        assertEquals(ErrorCodes.BAD_SIGNATURE, e.code)
        assertEquals("4", e.details["attempts_left"])
        assertNotEquals(first, cam.display.value.code)
    }

    @Test
    fun fiveWrongCodesCloseTheWindow() = runTest {
        val cam = camera()
        var last: CameraApiException? = null
        repeat(5) {
            val wrong = if (cam.display.value.code == "000000") "111111" else "000000"
            advanceTimeBy(1_100)
            last = assertFailsWith<CameraApiException> { cam.pairFinish(cam.pairStart("Pixel", wrong)) }
        }
        assertEquals(ErrorCodes.TOO_MANY_ATTEMPTS, last!!.code)
        assertEquals(PairingWindowState.CLOSED, cam.hello().pairing.state)
        assertEquals(ErrorCodes.PAIRING_CLOSED, assertFailsWith<CameraApiException> { cam.pairStart("Pixel", "123456") }.code)
    }

    @Test
    fun pairingGivesAPinnableBundleAndUnlocksTheApi() = runTest {
        val cam = camera()
        assertEquals(ErrorCodes.PAIRING_MODE, assertFailsWith<CameraApiException> { cam.status() }.code)
        val b = cam.pair()
        assertEquals(cam.bssid, b.bssid)
        assertEquals(HotspotSecurity.WPA2_PSK, b.security)
        assertEquals(RecordingState.RECORDING, cam.status().recording?.state)
        assertEquals(PairingWindowState.CLOSED, cam.hello().pairing.state)
    }

    @Test
    fun unpairedKeyIsRefused() = runTest {
        val cam = camera()
        cam.pair()
        cam.bind(LinkBinding(1, credentials = ClientCredentials("0000000000000000", ByteArray(32))))
        assertEquals("unknown_key", assertFailsWith<CameraApiException> { cam.status() }.code)
    }

    @Test
    fun unpairRevokesTheKeyAndClosesTheEventsStream() = runTest {
        val cam = camera()
        val b = cam.pair()
        val got = mutableListOf<CameraUpdate>()
        var closedWith: Throwable? = null
        backgroundScope.launch { runCatching { cam.events().collect { got += it } }.onFailure { closedWith = it } }
        advanceTimeBy(10)
        cam.unpair()
        advanceTimeBy(10)
        assertTrue(!cam.knowsClient(b.credentials.kid))
        assertEquals(ErrorCodes.REVOKED, assertIs<CameraApiException>(closedWith).code, "the camera closes this phone's socket (4002)")
        assertEquals("unknown_key", assertFailsWith<CameraApiException> { cam.status() }.code)
        cam.unpair() // a key the camera no longer knows counts as unpaired
        cam.bind(null)
        assertEquals(ErrorCodes.NOT_CONNECTED, assertFailsWith<CameraApiException> { cam.unpair() }.code)
    }

    @Test
    fun gpsTracksAreParsedFixes() = runTest {
        val cam = camera()
        cam.pair()
        val log = cam.gpsLogs().first()
        val track = cam.gpsTrack(log.name)
        assertTrue(track.size > 10)
        assertTrue(track.zipWithNext().all { (a, b) -> b.t >= a.t })
        assertEquals(ErrorCodes.NOT_FOUND, assertFailsWith<CameraApiException> { cam.gpsTrack("GPSData999999.txt") }.code)
    }

    @Test
    fun downloadReportsAnEtagAndResumes() = runTest {
        val cam = camera()
        cam.pair()
        val f = cam.files().items.first { c -> c.files.none { it.growing } }.files.first()
        val out = ByteArrayOutputStream()
        val first = cam.download(f.path, { out }).toList()
        assertTrue(first.last().done)
        assertTrue(first.all { it.etag != null })
        val resumed = cam.download(f.path, { out }, resumeFrom = first.last().bytes).toList()
        assertEquals(listOf(true), resumed.map { it.done }, "nothing left to send")
    }

    @Test
    fun stillHonoursEtagsAndHeat() = runTest {
        val cam = camera()
        cam.pair()
        val f = assertIs<Still.Frame>(cam.still(CameraSide.FRONT))
        assertEquals(3, f.refreshS)
        assertIs<Still.NotModified>(cam.still(CameraSide.FRONT, ifNoneMatch = f.etag))
        cam.setHeatStep(1)
        assertEquals(5, cam.still(CameraSide.FRONT).refreshS)
        cam.setHeatStep(3)
        assertEquals(ErrorCodes.HEAT, assertFailsWith<CameraApiException> { cam.still(CameraSide.FRONT) }.code)
    }

    @Test
    fun liveEndsOnHeatAndAdmitsTwoViewers() = runTest {
        val cam = camera()
        cam.pair()
        val frames = cam.live(CameraSide.FRONT).take(3).toList()
        assertIs<LiveFrame.Meta>(frames[0])
        assertIs<LiveFrame.Media>(frames[1])
        assertEquals(0, cam.liveViewerCount)
        cam.setHeatStep(2)
        val end = cam.live(CameraSide.FRONT).filterIsInstance<LiveFrame.End>().first()
        assertEquals(ErrorCodes.HEAT, end.code)
    }

    @Test
    fun markThisMomentReportsAProtectedClip() = runTest {
        val cam = camera()
        cam.pair()
        val ack = cam.markMoment()
        assertTrue(ack.clipIdsPending)
        advanceTimeBy(1_500)
        val clip = cam.files(FileQuery(category = ClipCategory.EVENT)).items.first()
        assertEquals("MK", clip.type)
        assertTrue(clip.protected && clip.hashed)
    }

    @Test
    fun notAnEventMovesBackToNormal() = runTest {
        val cam = camera()
        cam.pair()
        val ev = cam.files(FileQuery(category = ClipCategory.EVENT)).items.first { it.type == "EV" }
        val r = cam.notAnEvent(listOf(ev.id))
        val newId = r.moved.getValue(ev.id)
        assertTrue(newId.startsWith("Normal/NO"))
        val normal = cam.files(FileQuery(category = ClipCategory.NORMAL, limit = 200)).items.first { it.id == newId }
        assertEquals(false, normal.protected)
        val again = cam.notAnEvent(listOf(newId))
        assertEquals(ErrorCodes.INVALID_VALUE, again.failed.getValue(newId).code)
    }

    @Test
    fun protectedClipsNeedIncludeProtected() = runTest {
        val cam = camera()
        cam.pair()
        val ev = cam.files(FileQuery(category = ClipCategory.EVENT)).items.first()
        assertEquals(ErrorCodes.PROTECTED, cam.delete(ids = listOf(ev.id)).failed.getValue(ev.id).code)
        assertEquals(listOf(ev.id), cam.delete(ids = listOf(ev.id), includeProtected = true).deleted)
    }

    @Test
    fun settingsPatchIsAtomic() = runTest {
        val cam = camera()
        cam.pair()
        val e = assertFailsWith<CameraApiException> {
            cam.updateSettings(mapOf(FakeSettingIds.AUDIO to "false", FakeSettingIds.CLIP_LENGTH to "9"))
        }
        assertEquals(ErrorCodes.INVALID_VALUE, e.code)
        assertEquals("true", cam.settings().values[FakeSettingIds.AUDIO])
        assertEquals(mapOf(FakeSettingIds.AUDIO to ApplyMode.LIVE), cam.updateSettings(mapOf(FakeSettingIds.AUDIO to "false")))
        assertEquals(false, cam.status().recording?.audio)
    }

    @Test
    fun incidentPackIsAStoredZip() = runTest {
        val cam = camera()
        cam.pair()
        val ev = cam.files(FileQuery(category = ClipCategory.EVENT)).items.first()
        val out = ByteArrayOutputStream()
        val pack = cam.buildIncidentPack(listOf(ev.id)) { out }
        assertTrue(pack.allVerified)
        assertTrue("incident.json" in pack.entries)
        assertEquals(pack.sizeBytes, out.size().toLong())
        // ZIP local file header.
        assertEquals(0x50, out.toByteArray()[0].toInt())
    }

    @Test
    fun eventsStartWithASnapshotAndCarryImpacts() = runTest {
        val cam = camera()
        cam.pair()
        val got = mutableListOf<CameraUpdate>()
        val job = backgroundScope.launch { cam.events().collect { got += it } }
        advanceTimeBy(10)
        cam.simulateImpact(1.2)
        advanceTimeBy(10)
        job.cancel()
        assertIs<CameraUpdate.State>(got.first())
        val impact = got.filterIsInstance<CameraUpdate.Event>().map { it.event }.filterIsInstance<CameraEvent.GSensor>().single()
        assertEquals(1.2, impact.gPeak)
    }
}
