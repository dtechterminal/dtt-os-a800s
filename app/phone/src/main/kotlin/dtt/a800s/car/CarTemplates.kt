package dtt.a800s.car

import androidx.car.app.model.Action
import androidx.car.app.model.ActionStrip
import androidx.car.app.model.CarIcon
import androidx.car.app.model.Header
import androidx.car.app.model.MessageTemplate
import androidx.car.app.model.Pane
import androidx.car.app.model.PaneTemplate
import androidx.car.app.model.Row
import androidx.car.app.model.Template
import androidx.car.app.navigation.model.MapController
import androidx.car.app.navigation.model.MapWithContentTemplate
import dtt.a800s.camera.CameraSide
import dtt.a800s.i18n.tr

/** The rear view's card: [view] says which camera and whether it is live, [status] the camera's line. */
data class RearViewCard(val view: String, val status: String, val side: CameraSide, val fullScreen: Boolean)

/**
 * Builds the "A800S live" car template. Icons come from [icon], so tests can pass standard icons
 * without a Context. Needs Car API 7 (`Header` on the pane), which the live manifest declares as
 * `androidx.car.app.minCarApiLevel`.
 *
 * Template budget (template-restrictions): one `MapWithContentTemplate` (a `PaneTemplate` card
 * beside the live video) refreshed in place, also when full screen is switched: one step.
 */
class CarTemplates(private val icon: (CarIconId) -> CarIcon) {

    /**
     * AutoLive / AutoSplitLive boards (UI-11): the live rear view on the car's map surface
     * (`MapWithContentTemplate`, POI category, `MAP_TEMPLATES` + `ACCESS_SURFACE`), parked or
     * driving. The video is drawn by the app on the surface ([CarVideoSurface], [RearLayout]);
     * this is the card beside it.
     *
     * Both modes are a `MapWithContentTemplate`, so the Full screen switch is a refresh, not a new
     * step (checked in the DHU: repeated switching never hit the step limit).
     * - Normal: a `PaneTemplate` card with one row titled [LIVE_VIEW] (which camera and whether
     *   it is live; recording, storage and heat), Lock clip and the other camera as buttons,
     *   Full screen in the header. Updates keep the row title, so they are refreshes.
     * - Full screen (the default): no card, only floating buttons top right (the template's action
     *   strip): Exit full screen, the other camera and Lock clip. In the map action strip they sat
     *   at the bottom right, where at 1280×720 the host put the last one partly below the screen
     *   edge whatever the order (DHU). The map action strip holds only `Action.PAN`, which draws
     *   nothing but makes the host send taps on the video (`SurfaceCallback.onClick`), which
     *   bring hidden buttons back or exit.
     */
    fun rearView(v: RearViewCard, onSwitch: () -> Unit, onMark: () -> Unit, onFullScreen: (Boolean) -> Unit): MapWithContentTemplate {
        val other = if (v.side == CameraSide.FRONT) tr("Rear") else tr("Front")
        val toggle = Action.Builder()
            .setIcon(icon(if (v.fullScreen) CarIconId.FULLSCREEN_EXIT else CarIconId.FULLSCREEN))
            .setOnClickListener { onFullScreen(!v.fullScreen) }
            .build()
        val pane = Pane.Builder().addRow(Row.Builder().setTitle(LIVE_VIEW).addText(v.view).addText(v.status).build())
        if (!v.fullScreen) {
            pane.addAction(Action.Builder().setTitle(tr("Lock clip")).setIcon(icon(CarIconId.LOCK)).setFlags(Action.FLAG_PRIMARY).setOnClickListener(onMark).build())
            pane.addAction(Action.Builder().setTitle(other).setIcon(icon(CarIconId.SWITCH_CAMERA)).setOnClickListener(onSwitch).build())
        }
        // Full screen: no card. The template needs content; a blank message with no header is the
        // least the host draws (an empty 50 px placeholder, DHU). Lists and grids draw a full
        // "No items" card, headers a card row ([RearLayout]).
        val content: Template = if (v.fullScreen) {
            MessageTemplate.Builder(" ").build()
        } else {
            PaneTemplate.Builder(pane.build())
                .setHeader(Header.Builder().setTitle(CAMERA_VIEW).setStartHeaderAction(Action.APP_ICON).addEndHeaderAction(toggle).build())
                .build()
        }
        val t = MapWithContentTemplate.Builder().setContentTemplate(content)
        if (v.fullScreen) {
            val buttons = ActionStrip.Builder()
                .addAction(Action.Builder().setIcon(icon(CarIconId.FULLSCREEN_EXIT)).setOnClickListener { onFullScreen(false) }.build())
                .addAction(Action.Builder().setIcon(icon(CarIconId.SWITCH_CAMERA)).setOnClickListener(onSwitch).build())
                .addAction(Action.Builder().setIcon(icon(CarIconId.LOCK)).setOnClickListener(onMark).build())
                .build()
            t.setActionStrip(buttons)
            val strip = ActionStrip.Builder().addAction(Action.PAN).build()
            // With a pan listener the host brings the buttons back on a tap after hiding them.
            // The app never pans: the listener only logs.
            t.setMapController(MapController.Builder().setMapActionStrip(strip).setPanModeListener { dtt.a800s.diag.AppLog.d("DttLive", "pan mode $it") }.build())
        }
        return t.build()
    }

    companion object {
        val CAMERA_VIEW: String get() = tr("Camera view")
        val LIVE_VIEW: String get() = tr("Live view")
    }
}
