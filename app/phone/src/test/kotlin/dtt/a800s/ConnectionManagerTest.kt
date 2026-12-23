package dtt.a800s

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraUpdate
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.TimeSource
import dtt.a800s.connection.ConnectionManager
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.data.PairedCamera
import dtt.a800s.data.PairingStore
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class ConnectionManagerTest {

    @Test
    fun notPairedUntilAPairingIsStored() = runTest {
        val rig = TestRig(this)
        rig.manager.want(Want.UI)
        runCurrent()
        assertEquals(ConnectionState.NotPaired, rig.manager.connection.value)
    }

    @Test
    fun connectsWhenWantedAndMapsCameraState() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        val s = assertNotNull(rig.manager.state.value)
        assertEquals(FeedState.OK, s.cameras.values.first().state)
        assertTrue(rig.manager.features.value.isNotEmpty())
    }

    @Test
    fun remembersWhenTheDeviceSectionArrived() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        val at = assertNotNull(rig.manager.deviceReceivedAt.value, "Health counts Up on from here")
        assertNotNull(rig.manager.state.value?.device)
        // Later state messages without a new device section keep the time (API §5.1).
        advanceTimeBy(5_000)
        assertEquals(at, rig.manager.deviceReceivedAt.value)
    }

    @Test
    fun releaseKeepsTheLinkForTheGraceThenDrops() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        rig.manager.release(Want.UI)
        advanceTimeBy(9_000)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value, "kept during the 10 s grace (rotation, quick app switch)")
        advanceTimeBy(1_500)
        assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        assertNotNull(rig.prefs.lastSeenMs.value, "last seen remembered for Home and the widget")
    }

    @Test
    fun androidAutosLiveAppGetsTheSameGraceAsTheScreens() = runTest {
        // The live app's pipes close for a moment when it or the full app restarts: the link
        // stays, so the reopened pipe finds it up instead of joining the camera's Wi-Fi again.
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.CAR)
        advanceTimeBy(100)
        val joins = rig.link.joins
        rig.manager.release(Want.CAR)
        advanceTimeBy(3_000)
        rig.manager.want(Want.CAR)
        advanceTimeBy(20_000)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        assertEquals(joins, rig.link.joins, "no new join")
        rig.manager.release(Want.CAR)
        advanceTimeBy(10_500)
        assertIs<ConnectionState.Disconnected>(rig.manager.connection.value, "the car session really ended")
    }

    @Test
    fun anotherReasonKeepsTheLinkUp() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        rig.manager.want(Want.SERVICE)
        advanceTimeBy(100)
        rig.manager.release(Want.UI)
        advanceTimeBy(30_000)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
    }

    @Test
    fun reconnectsAfterTheWifiIsLost() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        rig.link.dropAll()
        runCurrent()
        assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        advanceTimeBy(1_100) // first backoff step is 1 s
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
    }

    /** Runs until the state is [wanted]; the time it took, in ms of the test's clock. */
    private fun TestScope.untilState(rig: TestRig, wanted: (ConnectionState) -> Boolean): Long {
        val from = testScheduler.currentTime
        while (!wanted(rig.manager.connection.value)) {
            check(testScheduler.currentTime - from < 60_000) { "still ${rig.manager.connection.value}" }
            advanceTimeBy(100)
        }
        return testScheduler.currentTime - from
    }

    @Test
    fun everyDropAfterAGoodConnectionWaitsOneSecond() = runTest {
        // app-security-3, app-perf-0: the steps used to carry over, so the fifth drop of a drive
        // cost 15 s however long the link had been fine in between.
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.CAR)
        advanceTimeBy(100)
        repeat(7) { drop ->
            advanceTimeBy(60_000)
            assertIs<ConnectionState.Connected>(rig.manager.connection.value)
            rig.link.dropAll()
            runCurrent()
            assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
            val waited = untilState(rig) { it is ConnectionState.Connected }
            assertTrue(waited in 900..1_200, "drop ${drop + 1} waited $waited ms")
        }
    }

    @Test
    fun aGoodConnectionAlsoForgetsTheFailedTriesBeforeIt() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.link.failJoinsWith = dtt.a800s.connection.JoinFailure.NOT_FOUND // the camera is off
        rig.manager.want(Want.CAR)
        advanceTimeBy(60_000)
        rig.link.failJoinsWith = null
        untilState(rig) { it is ConnectionState.Connected }
        advanceTimeBy(60_000)
        rig.link.dropAll()
        runCurrent()
        assertTrue(untilState(rig) { it is ConnectionState.Connected } <= 1_200)
    }

    @Test
    fun aCameraThatAnswersHelloButFailsTheEventsStillBacksOff() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        val broken = object : CameraRepository by rig.fake {
            override fun events(performance: Boolean) = flow<CameraUpdate> {
                throw CameraApiException(ErrorCodes.NOT_CONNECTED, "the events socket was refused")
            }
        }
        val manager = ConnectionManager(broken, rig.link, rig.store, rig.prefs, backgroundScope, rig.clock, { ZONE })
        manager.want(Want.UI)
        runCurrent()
        val joins = rig.link.joins
        advanceTimeBy(30_500) // 1 + 2 + 4 + 8 + 15 s
        assertEquals(5, rig.link.joins - joins, "the steps climb: no join every second")
        advanceTimeBy(60_000)
        assertEquals(9, rig.link.joins - joins, "one every 15 s")
    }

    @Test
    fun aConnectionThatDiesAtOnceStillBacksOff() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        val waits = (1..5).map {
            untilState(rig) { c -> c is ConnectionState.Connected }
            rig.link.dropAll() // connected with events, but only for a moment
            runCurrent()
            untilState(rig) { c -> c is ConnectionState.Connected }
        }
        assertEquals(listOf(1_000L, 2_000L, 4_000L, 8_000L, 15_000L), waits.map { it / 500 * 500 })
    }

    @Test
    fun backoffFollowsTheApi() {
        assertEquals(listOf(1_000L, 2_000, 4_000, 8_000, 15_000, 15_000), (1..6).map(ConnectionManager::backoffMs))
    }

    @Test
    fun setsTheCameraClockWhenItIsNotSet() = runTest {
        val rig = TestRig(this) // the simulated camera boots with no valid time and no GPS fix
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        val d = assertNotNull(rig.manager.state.value?.device)
        assertTrue(d.timeValid, "the phone set the unset camera clock (API §10.3)")
        assertEquals(TimeSource.PHONE, d.timeSource)
        assertEquals(19_800, d.utcOffsetS)
        assertEquals("IN", d.country, "the phone's country goes with the time (the camera's anti-flicker)")
    }

    @Test
    fun unpairingStopsAndShowsNotPaired() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        rig.store.clear()
        rig.manager.reloadPairing()
        runCurrent()
        assertEquals(ConnectionState.NotPaired, rig.manager.connection.value)
    }

    @Test
    fun aPairingThatCouldNotBeReadAtFirstIsReadAgainByTheNextTrigger() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.disconnectNow()
        // The Keystore fails while the process starts, and once more for the first trigger.
        var failures = 2
        val store = object : PairingStore by rig.store {
            override fun load(): PairedCamera? = if (failures-- > 0) null else rig.store.load()
        }
        val manager = ConnectionManager(rig.fake, rig.link, store, rig.prefs, backgroundScope, rig.clock, { ZONE })
        assertEquals(ConnectionState.NotPaired, manager.connection.value)
        assertNull(manager.pairedNow())
        assertNotNull(manager.pairedNow())
        assertIs<ConnectionState.Disconnected>(manager.connection.value)

        failures = 1
        val opened = ConnectionManager(rig.fake, rig.link, store, rig.prefs, backgroundScope, rig.clock, { ZONE })
        assertEquals(ConnectionState.NotPaired, opened.connection.value)
        opened.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(opened.connection.value)
    }

    @Test
    fun removedOnTheCameraStopsRetryingAndAsksToPairAgain() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        // The camera's own screen removes this phone (Paired phones › Remove).
        rig.fake.revokeFromCamera(rig.store.load()!!.credentials.kid)
        runCurrent()
        val c = assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        assertTrue(c.needsPairing, "problem: ${c.problem}")
        val joins = rig.link.joins
        advanceTimeBy(120_000)
        assertEquals(joins, rig.link.joins, "no more joins: the camera would refuse every one")
        assertTrue(assertIs<ConnectionState.Disconnected>(rig.manager.connection.value).needsPairing)
    }

    @Test
    fun pairingProblemsAreRecognised() {
        assertTrue(dtt.a800s.connection.isPairingProblem("unknown_key: Unknown or revoked key."))
        assertTrue(dtt.a800s.connection.isPairingProblem("revoked: This phone was unpaired from the camera"))
        assertTrue(!dtt.a800s.connection.isPairingProblem("not_connected: The camera did not answer in time"))
        assertTrue(!dtt.a800s.connection.isPairingProblem(null))
    }
}
