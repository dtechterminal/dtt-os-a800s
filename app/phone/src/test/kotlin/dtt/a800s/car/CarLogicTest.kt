package dtt.a800s.car

import dtt.a800s.T0
import dtt.a800s.camera.Battery
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Feature
import dtt.a800s.camera.Feed
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.Gps
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.Power
import dtt.a800s.camera.PowerSource
import dtt.a800s.camera.Recording
import dtt.a800s.camera.RecordingMode
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.SdCard
import dtt.a800s.camera.SdState
import dtt.a800s.camera.Thermal
import dtt.a800s.connection.ConnectionState
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.time.ZoneId
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class ParkedGateTest {
    private val gate = ParkedGate()

    @Test
    fun failsClosedOnAnythingButAKnownStop() {
        assertEquals(GateState.WAITING, gate.evaluate(null), "no reading yet")
        assertEquals(GateState.NO_SIGNAL, gate.evaluate(SpeedReading.Unknown))
        assertEquals(GateState.NO_SIGNAL, gate.evaluate(SpeedReading.Unavailable))
        assertEquals(GateState.NO_PERMISSION, gate.evaluate(SpeedReading.NoPermission))
        assertEquals(GateState.MOVING, gate.evaluate(SpeedReading.Known(Float.NaN)))
        assertEquals(GateState.OPEN, gate.evaluate(SpeedReading.Known(0f)))
    }

    @Test
    fun anyMotionCloses() {
        assertEquals(GateState.MOVING, gate.evaluate(SpeedReading.Known(1.2f)))
        assertEquals(GateState.MOVING, gate.evaluate(SpeedReading.Known(-0.8f)), "reversing is moving")
        assertEquals(GateState.OPEN, gate.evaluate(SpeedReading.Known(0.2f)), "sensor noise at a standstill")
    }

    @Test
    fun theCameraGpsCanCloseButNeverOpen() {
        val moving = CameraState(gps = Gps(GpsFix.FIX_3D, 9, 1.0, 2.0, speedMps = 8.0))
        val parked = CameraState(gps = Gps(GpsFix.FIX_3D, 9, 1.0, 2.0, speedMps = 0.4))
        val noFix = CameraState(gps = Gps(GpsFix.NONE, 0, speedMps = 30.0))
        assertEquals(GateState.MOVING, gate.evaluate(SpeedReading.Known(0f), moving))
        assertEquals(GateState.OPEN, gate.evaluate(SpeedReading.Known(0f), parked))
        assertEquals(GateState.OPEN, gate.evaluate(SpeedReading.Known(0f), noFix), "a speed without a fix is ignored")
        assertEquals(GateState.NO_SIGNAL, gate.evaluate(SpeedReading.Unavailable, parked), "a parked camera does not open the gate")
    }

    @Test
    fun everyClosedStateSaysWhy() {
        for (g in GateState.entries) assertTrue(ParkedGate.message(g).isNotBlank())
    }
}

class CarModelTest {
    private val zone = ZoneId.of("Asia/Kolkata")
    private val connected = ConnectionState.Connected(1, T0)
    private val state = CameraState(
        recording = Recording(RecordingState.RECORDING, RecordingMode.NORMAL, audio = false, since = T0, eventActive = false),
        cameras = mapOf(CameraSide.FRONT to Feed(FeedState.OK, "3840x2160", 30, "h265"), CameraSide.REAR to Feed(FeedState.OK, "1920x1080", 30, "h265")),
        sd = SdCard(SdState.OK, 128_000_000_000, 48_640_000_000, 0, 20, loopOk = true),
        thermal = Thermal(0, "normal", 52.0, 41.0, emptySet()),
        gps = Gps(GpsFix.FIX_3D, 9),
        power = Power(PowerSource.ACC, acc = true, parking = false, battery = Battery(4100, charging = true)),
    )

    private fun text(h: CarHome, k: TileKey) = h.tiles.single { it.key == k }.text

    @Test
    fun connectedTilesMatchTheBoard() {
        val h = CarModel.home(CarInputs(connected, state, Feature.entries.toSet(), null, zone))
        assertEquals("Recording · 4K + 1080p", text(h, TileKey.STATUS))
        assertEquals("62% · loop recording", text(h, TileKey.STORAGE))
        assertEquals("41° · Normal", text(h, TileKey.HEAT))
        assertEquals("Muted", text(h, TileKey.MIC))
        assertEquals(CarIconId.MIC_OFF, h.tiles.single { it.key == TileKey.MIC }.icon)
        assertEquals("When parked", text(h, TileKey.CAMERA_VIEW))
        assertEquals("3D fix · 9 sat", text(h, TileKey.GPS))
        assertEquals("Car power", text(h, TileKey.POWER))
        assertEquals("No recent impact", text(h, TileKey.NOT_EVENT))
        assertEquals(CarCommand.MARK, h.fab.command)
    }

    @Test
    fun lastImpactIsOfferedForNotAnEvent() {
        val h = CarModel.home(CarInputs(connected, state, Feature.entries.toSet(), LastImpact(T0, 0.9, listOf("c"), 1), zone))
        assertEquals("Impact 0.9 g · 19:00", text(h, TileKey.NOT_EVENT))
    }

    @Test
    fun connectionStatesAreWordedForTheDriver() {
        fun status(c: ConnectionState) = text(CarModel.home(CarInputs(c, null, emptySet(), null, zone)), TileKey.STATUS)
        assertEquals("Not paired · pair on your phone", status(ConnectionState.NotPaired))
        assertEquals("Connecting…", status(ConnectionState.Connecting(1)))
        assertEquals("Not reachable · tap to retry", status(ConnectionState.Disconnected(null, "LinkException: timeout")))
        assertEquals("Pair again on your phone", status(ConnectionState.Disconnected(null, "unknown_key: The camera does not know this key.")))
    }

    @Test
    fun staleStateIsNotShownWhileDisconnected() {
        val h = CarModel.home(CarInputs(ConnectionState.Disconnected(T0), state, Feature.entries.toSet(), null, zone))
        assertEquals("–", text(h, TileKey.STORAGE))
        assertEquals("–", text(h, TileKey.HEAT))
    }

    @Test
    fun missingFeaturesAreSaid() {
        val h = CarModel.home(CarInputs(connected, state, setOf(Feature.EVENTS, Feature.STILL, Feature.MOMENTS, Feature.SETTINGS), null, zone))
        assertEquals(CarModel.NOT_AVAILABLE, text(h, TileKey.PHOTO))
        assertEquals(CarModel.NOT_AVAILABLE, text(h, TileKey.NOT_EVENT))
        assertEquals("When parked", text(h, TileKey.CAMERA_VIEW))
    }

    @Test
    fun cardAndCameraTrouble() {
        val s = state.copy(
            sd = state.sd!!.copy(state = SdState.FULL),
            cameras = state.cameras + (CameraSide.REAR to Feed(FeedState.ABSENT, null, null, null)),
        )
        val h = CarModel.home(CarInputs(connected, s, Feature.entries.toSet(), null, zone))
        assertEquals("Card full", text(h, TileKey.STORAGE))
        assertEquals("Recording · rear camera off", text(h, TileKey.STATUS))
    }
}

class CarAlertsTest {
    private val zone = ZoneId.of("Asia/Kolkata")

    @Test
    fun impactMatchesTheAlertBoard() {
        val a = assertNotNull(CarAlertPolicy.forEvent(CameraEvent.GSensor(T0, 1, 0.9, false, listOf("c")), zone))
        assertEquals("Impact saved · 0.9 g", a.title)
        assertEquals("The 19:00 clip is locked, front and rear. Review it on your phone once parked.", a.text)
    }

    @Test
    fun heatAlertsOnlyOnTheWayUp() {
        val up = assertNotNull(CarAlertPolicy.forEvent(CameraEvent.Heat(T0, 1, 3, 2, setOf("rear_off", "shutdown_pending"))))
        assertEquals("Camera is very hot", up.title)
        assertTrue(up.text.contains("rear camera off"))
        assertNull(CarAlertPolicy.forEvent(CameraEvent.Heat(T0, 2, 1, 2, emptySet())), "cooling down is not an alert")
    }

    @Test
    fun storageTrouble() {
        assertEquals("Storage full", CarAlertPolicy.forEvent(CameraEvent.Storage(T0, 1, "critical", "low_space", 0))?.title)
        assertNull(CarAlertPolicy.forEvent(CameraEvent.Storage(T0, 1, "warning", "low_space", 0)), "loop recording handles a warning")
        assertEquals("Card removed", CarAlertPolicy.forEvent(CameraEvent.Storage(T0, 1, "critical", "card_removed", null))?.title)
        val ok = SdCard(SdState.OK, 1, 1, 0, null, true)
        assertEquals("Storage full", CarAlertPolicy.forStorageState(ok, ok.copy(state = SdState.FULL))?.title)
        assertNull(CarAlertPolicy.forStorageState(null, ok.copy(state = SdState.FULL)), "no alert for the state found at session start")
        assertNull(CarAlertPolicy.forStorageState(ok.copy(state = SdState.FULL), ok.copy(state = SdState.FULL)))
    }

    @Test
    fun marksAreToastsNotAlerts() {
        val e = CameraEvent.MomentMarked(T0, 1, 1, listOf("c"))
        assertNull(CarAlertPolicy.forEvent(e))
        assertEquals("Clip locked", CarAlertPolicy.toastFor(e))
    }

    @Test
    fun disconnectedAlertWaitsOutTheRetriesAndIsWithdrawn() = runTest {
        val posted = mutableListOf<CarAlert>()
        val cancelled = mutableListOf<CarAlert.Kind>()
        val d = DisconnectAlerter(backgroundScope, 20_000, { posted += it }, { cancelled += it })
        d.onConnection(ConnectionState.Disconnected(null)) // never connected this session: no alert
        advanceTimeBy(30_000)
        assertTrue(posted.isEmpty())

        d.onConnection(ConnectionState.Connected(1, T0))
        d.onConnection(ConnectionState.Disconnected(null, "lost"))
        advanceTimeBy(5_000)
        d.onConnection(ConnectionState.Connected(1, T0)) // a quick reconnect: nothing
        advanceTimeBy(30_000)
        assertTrue(posted.isEmpty())

        d.onConnection(ConnectionState.Disconnected(null, "lost"))
        d.onConnection(ConnectionState.Connecting(2))
        advanceTimeBy(20_001)
        runCurrent()
        assertEquals(listOf(CarAlertPolicy.DISCONNECTED), posted)
        d.onConnection(ConnectionState.Connected(1, T0))
        assertEquals(listOf(CarAlert.Kind.DISCONNECTED), cancelled)
    }
}
