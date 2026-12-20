package dtt.a800s

import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.camera.fake.FrameSource
import dtt.a800s.camera.fake.Scene
import dtt.a800s.connection.AssociationUi
import dtt.a800s.connection.ChooserResult
import dtt.a800s.connection.ConnectionManager
import dtt.a800s.connection.SimulatedCameraLink
import dtt.a800s.data.InMemoryPairingStore
import dtt.a800s.data.InMemoryPrefs
import dtt.a800s.data.PairedCamera
import android.content.IntentSender
import kotlinx.coroutines.test.TestScope
import java.time.Instant
import java.time.ZoneId

object TestFrames : FrameSource {
    override fun count(scene: Scene) = 4
    override fun frame(scene: Scene, index: Int) = byteArrayOf(scene.ordinal.toByte(), index.toByte())
}

val T0: Instant = Instant.parse("2026-12-17T13:30:00Z")
val ZONE: ZoneId = ZoneId.of("Asia/Kolkata")

/** The simulated camera, its link and a connection manager, all on the test's virtual clock. */
class TestRig(
    val scope: TestScope,
    pairingMode: Boolean = true,
    bssid: (() -> String)? = null,
    liveSessionLimitMs: Long = 10 * 60_000L,
    otherClients: List<Pair<String, String>> = emptyList(),
    /** BSSIDs the simulated CDM already holds associations for (ids 1, 2, …). */
    associated: List<String> = emptyList(),
    /** The speed-camera list the simulated camera starts with. */
    speedcams: dtt.a800s.camera.SpeedcamStatus? = dtt.a800s.camera.fake.FakeSpeedcams.OLDER,
    /** A real MP4 the simulated camera sends for every video file (null: filler bytes). */
    sampleClip: (() -> ByteArray?)? = null,
) {
    val clock: () -> Instant = { T0.plusMillis(scope.testScheduler.currentTime) }
    val fake = FakeCameraRepository(
        TestFrames, scope.backgroundScope, clock, ZONE,
        FakeCameraRepository.Config(latencyMs = 0, simulateDriving = false, markWindowMs = 1_000, startInPairingMode = pairingMode,
            liveSessionLimitMs = liveSessionLimitMs, otherClients = otherClients, speedcams = speedcams, sampleClip = sampleClip),
    )
    val link = SimulatedCameraLink(fake, joinDelayMs = 0, reportedBssid = bssid ?: { fake.bssid }, associated = associated)
    val store = InMemoryPairingStore()
    val prefs = InMemoryPrefs()
    val manager = ConnectionManager(fake, link, store, prefs, scope.backgroundScope, clock, { ZONE }, releaseGraceMs = 10_000, country = { "IN" })

    /** Pairs directly against the fake (no UI) and tells the manager. */
    suspend fun pairDirectly() {
        fake.bind(dtt.a800s.camera.LinkBinding(99))
        val b = fake.pairFinish(fake.pairStart("Test phone", dtt.a800s.camera.PairingPassword.Code(fake.display.value.code!!)))
        check(fake.pressApprove())
        check(fake.pairConfirm(b) == dtt.a800s.camera.Confirmation.Approved)
        fake.bind(null)
        store.save(PairedCamera.from(b, 1))
        manager.reloadPairing()
    }
}

/** An AssociationUi that answers the simulated CDM question with [allow]. */
class AnswerUi(private val allow: Boolean) : AssociationUi {
    override suspend fun launchSystemChooser(sender: IntentSender): ChooserResult = error("not used with the simulated link")
    override suspend fun confirmSimulated(deviceName: String): Boolean = allow
}
