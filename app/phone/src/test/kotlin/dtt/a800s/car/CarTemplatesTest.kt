package dtt.a800s.car

import androidx.car.app.OnDoneCallback
import androidx.car.app.model.CarIcon
import androidx.car.app.model.GridItem
import androidx.car.app.model.GridTemplate
import androidx.car.app.model.OnClickDelegate
import dtt.a800s.T0
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Feature
import dtt.a800s.camera.Recording
import dtt.a800s.camera.RecordingMode
import dtt.a800s.camera.RecordingState
import dtt.a800s.connection.ConnectionState
import org.testng.annotations.Test
import java.time.ZoneId
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * Builds the real Car App Library templates on the JVM (androidx.car.app model classes are plain
 * Java; android.jar stubs return defaults). `androidx.car.app:app-testing` is not used: its
 * runtime pulls Robolectric and so JUnit (EPL).
 */
class CarTemplatesTest {
    private val templates = CarTemplates { CarIcon.APP_ICON }
    private val zone = ZoneId.of("Asia/Kolkata")
    private val connected = ConnectionState.Connected(1, T0)
    private val recording = CameraState(recording = Recording(RecordingState.RECORDING, RecordingMode.NORMAL, audio = true, since = T0, eventActive = false))

    private fun home(c: ConnectionState = connected, s: CameraState? = recording, f: Set<Feature> = Feature.entries.toSet(), last: LastImpact? = null) =
        CarModel.home(CarInputs(c, s, f, last, zone))

    private fun items(t: GridTemplate): List<GridItem> = t.singleList!!.items.map { it as GridItem }

    private fun click(d: OnClickDelegate?) {
        assertNotNull(d, "item is clickable").sendClick(object : OnDoneCallback {})
    }

    @Test
    fun homeIsTheBoardWithinTheGridLimit() {
        val t = templates.home(home(), gridLimit = 6) { }
        assertEquals(listOf("Camera", "Storage", "Heat", "Photo", "Mic", "Camera view"), items(t).map { it.title.toString() })
        assertEquals("A800S", t.header!!.title.toString())
        assertEquals(1, t.actions.size, "Lock clip is the floating action button")
        assertNull(t.actions.single().title, "FABs take an icon, no title (ACTIONS_CONSTRAINTS_FAB)")
        assertNotNull(t.actions.single().backgroundColor)
    }

    @Test
    fun largerGridLimitShowsEveryTile() {
        val t = templates.home(home(), gridLimit = 100) { }
        assertEquals(TileKey.entries.map { it.title }, items(t).map { it.title.toString() })
    }

    @Test
    fun titlesAndCountStayTheSameAcrossStatesSoUpdatesAreRefreshes() {
        val states = listOf(
            home(),
            home(c = ConnectionState.Connecting(2), s = null),
            home(c = ConnectionState.Disconnected(null, "timeout")),
            home(c = ConnectionState.NotPaired, s = null),
            home(f = emptySet(), last = LastImpact(T0, 0.9, listOf("c1"), 3)),
        ).map { h -> templates.home(h, 6) { }.let { t -> t.header!!.title.toString() to items(t).map { it.title.toString() } } }
        assertEquals(1, states.toSet().size, "GridTemplate refresh rule: same title, same item count and titles")
    }

    @Test
    fun clicksReachTheirCommands() {
        val got = mutableListOf<CarCommand>()
        val t = templates.home(home(), 100) { got += it }
        click(t.actions.single().onClickDelegate)
        for (i in items(t)) i.onClickDelegate?.let(::click)
        assertEquals(
            listOf(CarCommand.MARK, CarCommand.PHOTO, CarCommand.MIC, CarCommand.CAMERA_VIEW, CarCommand.NOT_EVENT),
            got,
        )
    }

    @Test
    fun onlyCameraViewIsParkedOnly() {
        val t = templates.home(home(), 100) { }
        val parked = items(t).filter { it.onClickDelegate?.isParkedOnly == true }.map { it.title.toString() }
        assertEquals(listOf("Camera view"), parked)
        assertFalse(t.actions.single().onClickDelegate!!.isParkedOnly, "Lock clip works while driving")
    }

    @Test
    fun statusTileRetriesWhenNotConnected() {
        val got = mutableListOf<CarCommand>()
        val t = templates.home(home(c = ConnectionState.Disconnected(null, "timeout"), s = null), 6) { got += it }
        click(items(t).first().onClickDelegate)
        assertEquals(listOf(CarCommand.RECONNECT), got)
        assertNull(items(templates.home(home(), 6) { }).first().onClickDelegate, "no action on the status tile when connected")
    }

    @Test
    fun cameraViewShowsAPictureOnlyWhenTheGateIsOpen() {
        for (g in GateState.entries) {
            val p = templates.cameraView(g, CameraSide.FRONT, CarIcon.APP_ICON, null, {}, {})
            if (g == GateState.OPEN) assertNotNull(p.pane!!.image) else assertNull(p.pane!!.image, "no imagery when $g")
            assertEquals(CarTemplates.PARKED_ONLY, p.pane!!.rows.single().title.toString())
            assertEquals("Camera view", p.header!!.title.toString())
        }
    }

    @Test
    fun cameraViewActionsAreLockClipAndTheOtherCamera() {
        var marked = 0
        var switched = 0
        val p = templates.cameraView(GateState.OPEN, CameraSide.FRONT, CarIcon.APP_ICON, null, { switched++ }, { marked++ })
        val (lock, other) = p.pane!!.actions
        assertEquals("Lock clip", lock.title.toString())
        assertEquals("Rear", other.title.toString())
        click(lock.onClickDelegate)
        click(other.onClickDelegate)
        assertEquals(1 to 1, marked to switched)
        assertEquals("Front", templates.cameraView(GateState.OPEN, CameraSide.REAR, null, null, {}, {}).pane!!.actions[1].title.toString())
    }

    @Test
    fun notEventAsksBeforeUnlocking() {
        var yes = 0
        var no = 0
        val m = templates.notEventConfirm(LastImpact(T0, 0.9, listOf("c1"), 3), zone, { yes++ }, { no++ })
        assertTrue(m.message.toString().contains("19:00"), m.message.toString()) // 13:30Z in Asia/Kolkata
        val (confirm, keep) = m.actions
        assertEquals("Not an event", confirm.title.toString())
        click(confirm.onClickDelegate)
        click(keep.onClickDelegate)
        assertEquals(1 to 1, yes to no)
    }

    @Test
    fun pairOnPhoneSaysWhereToGo() {
        var checks = 0
        val m = templates.pairOnPhone(again = false) { checks++ }
        assertTrue(m.message.toString().contains("on your phone"))
        click(m.actions.single().onClickDelegate)
        assertEquals(1, checks)
        assertTrue(templates.pairOnPhone(again = true) { }.message.toString().contains("no longer knows"))
    }
}
