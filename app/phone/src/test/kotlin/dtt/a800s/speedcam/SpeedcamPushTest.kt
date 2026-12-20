package dtt.a800s.speedcam

import dtt.a800s.TestRig
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.camera.logic.VoicePacks
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import java.nio.file.Files
import java.time.Instant
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The camera gets the phone's list when, and only when, its version differs. */
@OptIn(ExperimentalCoroutinesApi::class)
class SpeedcamPushTest {
    private val sources = listOf(SpeedcamSource("netbus.in OpenStreetMap layer", "ODbL 1.0", "© OpenStreetMap contributors via Geofabrik", "2026-12-15"))

    /** A phone-side list of [n] cameras. */
    private class Local(private val sources: List<SpeedcamSource>) : LocalSpeedcams {
        override val current = MutableStateFlow<LocalList?>(null)
        private var doc: ByteArray? = null
        var reads = 0

        fun set(n: Int, date: String = "2026-12-15") {
            val cams = List(n) { Speedcam("osm_$it", 12.9 + it * 0.01, 77.5, "speed_fixed", null, null, false, "osm") }
            val v = SpeedcamVersion.of(cams, sources, date)
            doc = ByteArrayOutputStream().also { SpeedcamDoc.write(it, v, Instant.parse("2026-12-20T08:00:00Z"), sources, cams) }.toByteArray()
            current.value = LocalList(v, n)
        }

        fun corrupt() {
            doc = byteArrayOf(0x1f, 0x8b.toByte(), 1, 2, 3)
            current.value = LocalList("broken", 1)
        }

        override suspend fun document(): ByteArray? = doc.also { reads++ }

        /** What a netbus fetch does in this test (nothing by default), and how often one was asked for. */
        var onRefresh: () -> Unit = {}
        var refreshes = 0

        override suspend fun refreshIfDue() {
            refreshes++
            onRefresh()
        }
    }

    private fun voicePack(label: String = "English alerts"): ByteArray {
        val header = """{"v":1,"language":"en","label":"$label","source":"test","clips":[]}""".toByteArray()
        val n = header.size
        return "DTTVOX01".toByteArray() + byteArrayOf(n.toByte(), (n shr 8).toByte(), (n shr 16).toByte(), (n shr 24).toByte()) + header
    }

    private suspend fun TestScope.rig(
        local: Local, feature: Boolean = true, voice: ByteArray? = null, cameraList: dtt.a800s.camera.SpeedcamStatus? = dtt.a800s.camera.fake.FakeSpeedcams.OLDER,
    ): Pair<TestRig, SpeedcamPush> {
        val rig = TestRig(this, speedcams = cameraList)
        if (!feature) rig.fake.features = Feature.entries.toSet() - Feature.SPEEDCAMS
        rig.pairDirectly()
        val store = SpeedcamStore(Files.createTempDirectory("push").toFile())
        val push = SpeedcamPush(rig.fake, rig.manager, local, { voice }, store, backgroundScope, clock = { testScheduler.currentTime })
        push.start()
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        return rig to push
    }

    @Test
    fun anOlderListOnTheCameraIsReplacedOnConnect() = runTest {
        val local = Local(sources).apply { set(5) }
        val (rig, push) = rig(local)
        assertEquals(1, rig.fake.speedcamPushes)
        val cam = push.camera.value
        assertEquals(local.current.value!!.version, cam.status!!.version)
        assertEquals(5, cam.status.count)
        assertNotNull(cam.sentAtMs)
        assertNull(cam.error)
        rig.manager.release(Want.UI)
    }

    @Test
    fun theSameVersionIsNotSentAgainOnReconnect() = runTest {
        val local = Local(sources).apply { set(5) }
        val (rig, push) = rig(local)
        rig.manager.release(Want.UI)
        advanceTimeBy(20_000)
        assertFalse(push.camera.value.connected)
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        assertTrue(push.camera.value.read)
        assertEquals(1, rig.fake.speedcamPushes, "equal versions: nothing sent")
        assertEquals(1, local.reads, "the document is not even read")
        rig.manager.release(Want.UI)
    }

    @Test
    fun aCameraWithoutAListGetsOne() = runTest {
        val local = Local(sources).apply { set(3) }
        val (rig, push) = rig(local, cameraList = null)
        assertEquals(1, rig.fake.speedcamPushes)
        assertEquals(3, push.camera.value.status!!.count)
        rig.manager.release(Want.UI)
    }

    @Test
    fun aNewListWhileConnectedIsSentAtOnce() = runTest {
        val local = Local(sources).apply { set(5) }
        val (rig, push) = rig(local)
        local.set(6, date = "2026-12-22")
        advanceTimeBy(200)
        assertEquals(2, rig.fake.speedcamPushes)
        assertTrue(push.camera.value.status!!.version.startsWith("2026-12-22-"))
        rig.manager.release(Want.UI)
    }

    @Test
    fun noPhoneListYetLeavesTheCameraAlone() = runTest {
        val local = Local(sources)
        val (rig, push) = rig(local)
        assertEquals(0, rig.fake.speedcamPushes)
        assertEquals("2026-12-01-0123456789ab", push.camera.value.status!!.version, "shows what the camera has")
        local.set(2)
        advanceTimeBy(200)
        assertEquals(1, rig.fake.speedcamPushes)
        rig.manager.release(Want.UI)
    }

    @Test
    fun aCameraWithoutTheFeatureIsNeverAsked() = runTest {
        val local = Local(sources).apply { set(5) }
        val (rig, push) = rig(local, feature = false)
        assertFalse(push.camera.value.supported)
        assertFalse(push.camera.value.read)
        assertEquals(0, local.reads)
        rig.manager.release(Want.UI)
    }

    @Test
    fun aRefusedListIsReportedAndNotRetried() = runTest {
        val local = Local(sources).apply { corrupt() }
        val (rig, push) = rig(local)
        val e = runCatching { push.sync() }.exceptionOrNull()
        assertIs<CameraApiException>(e)
        assertEquals(ErrorCodes.BAD_SPEEDCAMS, e.code)
        assertFalse(SpeedcamPush.transient(e))
        assertTrue(push.camera.value.error!!.startsWith("The camera refused the list"))
        assertEquals(0, rig.fake.speedcamPushes)
        val reads = local.reads
        advanceTimeBy(15 * 60_000)
        assertEquals(reads, local.reads, "a refusal is not tried again on this connection")
        rig.manager.release(Want.UI)
    }

    @Test
    fun passingErrorsAreRetried() {
        assertTrue(SpeedcamPush.transient(CameraApiException(ErrorCodes.BUSY, "busy", 409)))
        assertTrue(SpeedcamPush.transient(CameraApiException(ErrorCodes.PAIRING_MODE, "pairing", 503)))
        assertTrue(SpeedcamPush.transient(CameraApiException("internal", "x", 500)))
        assertFalse(SpeedcamPush.transient(CameraApiException(ErrorCodes.NOT_SUPPORTED, "x", 501)))
        assertFalse(SpeedcamPush.transient(CameraApiException(ErrorCodes.TOO_LARGE, "x", 413)))
        assertFalse(SpeedcamPush.transient(CameraApiException("bad_request", "x", 400)))
    }

    @Test
    fun theAlertVoiceFollowsTheListOnceAndOnlyWhenDifferent() = runTest {
        val pack = voicePack()
        val local = Local(sources).apply { set(5) }
        val (rig, push) = rig(local, voice = pack)
        assertEquals(1, rig.fake.speedcamVoiceInstalls)
        assertEquals(VoicePacks.sha256(pack), push.camera.value.voice!!.active!!.id)
        rig.manager.release(Want.UI)
        advanceTimeBy(20_000)
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        assertEquals(1, rig.fake.speedcamVoiceInstalls, "an active pack is not sent again")
        rig.manager.release(Want.UI)
    }

    @Test
    fun noCarriedVoiceLeavesTheChime() = runTest {
        val local = Local(sources).apply { set(5) }
        val (rig, push) = rig(local, voice = null)
        assertEquals(0, rig.fake.speedcamVoiceInstalls)
        assertNull(push.camera.value.voice)
        rig.manager.release(Want.UI)
    }

    @Test
    fun connectingWithoutAPhoneListFetchesOneAtOnceAndSendsIt() = runTest {
        // A46: the first netbus fetch came about 18 h after install; now a connect asks for it.
        val local = Local(sources)
        local.onRefresh = { local.set(4) }
        val (rig, push) = rig(local)
        assertEquals(1, local.refreshes)
        assertEquals(1, rig.fake.speedcamPushes, "the fetched list goes to the camera on the same connection")
        assertEquals(4, push.camera.value.status!!.count)
        rig.manager.release(Want.UI)
    }

    @Test
    fun aCameraWithoutTheFeatureCausesNoFetch() = runTest {
        val local = Local(sources)
        rig(local, feature = false).first.manager.release(Want.UI)
        assertEquals(0, local.refreshes)
    }

    @Test
    fun theAlertVoiceGoesEvenBeforeThePhoneHasAList() = runTest {
        // A46: with no list the push stopped before the voice, so the camera had neither.
        val pack = voicePack()
        val (rig, push) = rig(Local(sources), voice = pack, cameraList = null)
        assertEquals(0, rig.fake.speedcamPushes)
        assertEquals(1, rig.fake.speedcamVoiceInstalls)
        assertEquals(VoicePacks.sha256(pack), push.camera.value.voice!!.active!!.id)
        rig.manager.release(Want.UI)
    }

    @Test
    fun anOlderAlertVoiceOnTheCameraIsReplaced() = runTest {
        val pack = voicePack()
        val local = Local(sources).apply { set(5) }
        val (rig, push) = rig(local, voice = pack)
        val older = voicePack("English alerts, an older build")
        rig.fake.installSpeedcamVoice(older)
        assertEquals(VoicePacks.sha256(older), rig.fake.speedcamVoice().active!!.id)
        push.poke()
        advanceTimeBy(200)
        assertEquals(VoicePacks.sha256(pack), rig.fake.speedcamVoice().active!!.id, "the app's pack is back")
        assertEquals(VoicePacks.sha256(pack), push.camera.value.voice!!.active!!.id)
        rig.manager.release(Want.UI)
    }
}
