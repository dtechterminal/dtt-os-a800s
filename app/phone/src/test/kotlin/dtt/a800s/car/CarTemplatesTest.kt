package dtt.a800s.car

import androidx.car.app.OnDoneCallback
import androidx.car.app.model.Action
import androidx.car.app.model.CarIcon
import androidx.car.app.model.OnClickDelegate
import androidx.car.app.model.MessageTemplate
import androidx.car.app.model.PaneTemplate
import androidx.car.app.navigation.model.MapWithContentTemplate
import dtt.a800s.camera.CameraSide
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * Builds the real Car App Library template of "A800S live" on the JVM (androidx.car.app model
 * classes are plain Java; android.jar stubs return defaults). `androidx.car.app:app-testing` is not used: its
 * runtime pulls Robolectric and so JUnit (EPL).
 */
class CarTemplatesTest {
    private val templates = CarTemplates { CarIcon.APP_ICON }

    private fun click(d: OnClickDelegate?) {
        assertNotNull(d, "item is clickable").sendClick(object : OnDoneCallback {})
    }

    private fun rear(
        side: CameraSide = CameraSide.REAR,
        fullScreen: Boolean = false,
        view: String = "Rear camera · live",
        onSwitch: () -> Unit = {},
        onMark: () -> Unit = {},
        onFullScreen: (Boolean) -> Unit = {},
    ) = templates.rearView(RearViewCard(view, "Recording · card 62%", side, fullScreen), onSwitch, onMark, onFullScreen)

    @Test
    fun cameraViewIsAPaneBesideTheLiveVideo() {
        val pane = rear().contentTemplate as PaneTemplate
        assertEquals("Camera view", pane.header!!.title.toString())
        assertEquals(listOf(CarTemplates.LIVE_VIEW), pane.pane!!.rows.map { it.title.toString() })
        assertEquals(listOf("Rear camera · live", "Recording · card 62%"), pane.pane!!.rows[0].texts.map { it.toString() })
        assertNull(pane.pane!!.image, "the picture is on the map surface, not in the card")
        assertNull(rear().mapController, "no floating buttons in the normal view")
    }

    @Test
    fun cameraViewActionsAreLockClipAndTheOtherCamera() {
        var marked = 0
        var switched = 0
        val (lock, other) = (rear(onSwitch = { switched++ }, onMark = { marked++ }).contentTemplate as PaneTemplate).pane!!.actions
        assertEquals("Lock clip", lock.title.toString())
        assertEquals("Front", other.title.toString(), "rear by default: the button offers the front camera")
        click(lock.onClickDelegate)
        click(other.onClickDelegate)
        assertEquals(1 to 1, marked to switched)
        assertEquals("Rear", (rear(CameraSide.FRONT).contentTemplate as PaneTemplate).pane!!.actions[1].title.toString())
    }

    @Test
    fun normalViewUpdatesKeepTitlesSoTheyAreRefreshes() {
        fun titles(t: MapWithContentTemplate) = (t.contentTemplate as PaneTemplate).let { p -> listOf(p.header!!.title.toString()) + p.pane!!.rows.map { it.title.toString() } }
        assertEquals(titles(rear()), titles(rear(CameraSide.FRONT, view = "Front · Reconnecting…")))
    }

    @Test
    fun fullScreenHasNoCardAndFloatingButtons() {
        var exits = 0
        var switched = 0
        var marked = 0
        val t = rear(fullScreen = true, onSwitch = { switched++ }, onMark = { marked++ }, onFullScreen = { if (!it) exits++ })
        val m = t.contentTemplate as MessageTemplate
        assertNull(m.header, "no header: the host then draws no card")
        assertEquals(" ", m.message.toString())
        assertTrue(m.actions.isEmpty())
        val map = t.mapController!!.mapActionStrip!!.actions
        assertEquals(listOf(Action.TYPE_PAN), map.map { it.type }, "PAN makes the host send taps on the video")
        assertNotNull(t.mapController!!.panModeDelegate, "with a pan listener a tap brings hidden buttons back")
        val buttons = t.actionStrip!!.actions
        assertEquals(3, buttons.size, "exit, other camera, Lock clip: top right, inside the screen")
        buttons.forEach { click(it.onClickDelegate) }
        assertEquals(Triple(1, 1, 1), Triple(exits, switched, marked))
    }

    @Test
    fun theNormalHeaderEntersFullScreen() {
        var on: Boolean? = null
        val pane = rear(onFullScreen = { on = it }).contentTemplate as PaneTemplate
        click(pane.header!!.endHeaderActions.single().onClickDelegate)
        assertEquals(true, on)
    }

    @Test
    fun nothingIsParkedOnly() {
        val all = (rear().contentTemplate as PaneTemplate).pane!!.actions + rear(fullScreen = true).actionStrip!!.actions
        assertTrue(all.none { it.onClickDelegate?.isParkedOnly == true }, "UI-11: the live view works while driving")
    }
}
