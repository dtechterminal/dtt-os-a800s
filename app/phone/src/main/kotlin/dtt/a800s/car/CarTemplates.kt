package dtt.a800s.car

import androidx.car.app.model.Action
import androidx.car.app.model.CarColor
import androidx.car.app.model.CarIcon
import androidx.car.app.model.GridItem
import androidx.car.app.model.GridTemplate
import androidx.car.app.model.Header
import androidx.car.app.model.ItemList
import androidx.car.app.model.MessageTemplate
import androidx.car.app.model.Pane
import androidx.car.app.model.PaneTemplate
import androidx.car.app.model.Row
import androidx.car.app.navigation.model.MapWithContentTemplate
import dtt.a800s.camera.CameraSide
import java.time.ZoneId

/**
 * Builds the Car App Library templates from [CarModel] data. Icons come from [icon], so tests
 * can pass standard icons without a Context. Everything here needs Car API 7 (`Header` on grid,
 * pane and message templates; the grid's floating action button), which the manifest declares
 * as `androidx.car.app.minCarApiLevel`.
 *
 * Template budget (template-restrictions): Home is a `GridTemplate` refreshed in place, the
 * camera view a `MapWithContentTemplate` (a `PaneTemplate` card beside the live video) refreshed
 * in place, and Not an event a `MessageTemplate` that pops back. The deepest task is Home → camera view or Home → confirm: two of the five steps.
 */
class CarTemplates(private val icon: (CarIconId) -> CarIcon) {

    /** AutoHome / AutoSplitStatus boards. [gridLimit]: `ConstraintManager.CONTENT_LIMIT_TYPE_GRID`. */
    fun home(home: CarHome, gridLimit: Int, onCommand: (CarCommand) -> Unit): GridTemplate {
        val items = ItemList.Builder()
        for (t in home.visibleTiles(gridLimit)) {
            val b = GridItem.Builder().setTitle(t.title).setText(t.text).setImage(icon(t.icon), GridItem.IMAGE_TYPE_ICON)
            if (t.command != CarCommand.NONE) b.setOnClickListener { onCommand(t.command) }
            items.addItem(b.build())
        }
        val fab = Action.Builder()
            .setIcon(icon(home.fab.icon))
            .setBackgroundColor(CarColor.RED)
            .setOnClickListener { onCommand(home.fab.command) }
            .build()
        return GridTemplate.Builder()
            .setHeader(Header.Builder().setTitle(home.title).setStartHeaderAction(Action.APP_ICON).build())
            .setSingleList(items.build())
            .addAction(fab)
            .build()
    }

    /** No camera paired (or the camera forgot this phone): pairing happens on the phone only (IT-1: no setup while driving). */
    fun pairOnPhone(again: Boolean, onCheck: () -> Unit): MessageTemplate {
        val text = if (again) {
            "The camera no longer knows this phone. ${CarModel.PAIR_ON_PHONE}"
        } else {
            "No camera is paired yet. ${CarModel.PAIR_ON_PHONE}"
        }
        return MessageTemplate.Builder(text)
            .setHeader(Header.Builder().setTitle(CarModel.TITLE).setStartHeaderAction(Action.APP_ICON).build())
            .setIcon(icon(CarIconId.CAMERA))
            .addAction(Action.Builder().setTitle("Check again").setOnClickListener(onCheck).build())
            .build()
    }

    /** UI-8 Not an event, confirmed: unlocking by a stray tap while driving would be hard to undo. */
    fun notEventConfirm(last: LastImpact, zone: ZoneId, onConfirm: () -> Unit, onKeep: () -> Unit): MessageTemplate =
        MessageTemplate.Builder(
            "Unlock the ${CarModel.time(last.time, zone)} impact clip (${CarModel.g(last.gPeak)})? " +
                "It goes back into the loop and can be overwritten.",
        )
            .setHeader(Header.Builder().setTitle(TileKey.NOT_EVENT.title).setStartHeaderAction(Action.BACK).build())
            .setIcon(icon(CarIconId.EVENT))
            .addAction(Action.Builder().setTitle("Not an event").setFlags(Action.FLAG_PRIMARY).setOnClickListener(onConfirm).build())
            .addAction(Action.Builder().setTitle("Keep").setOnClickListener(onKeep).build())
            .build()

    /**
     * AutoLive / AutoSplitLive boards (UI-11): the live rear view on the car's map surface
     * (`MapWithContentTemplate`, POI category, `MAP_TEMPLATES` + `ACCESS_SURFACE`), works while
     * driving. The video is drawn by the app on the surface ([CarVideoSurface]); this template is
     * the content card beside it: which camera and why it isn't live, the camera's status,
     * storage and heat ([CarModel.rearCard]), Lock clip and the other camera. Header and row titles
     * never change, so each update is a refresh, not a new step.
     */
    fun rearView(view: String, card: Pair<String, String>, side: CameraSide, onSwitch: () -> Unit, onMark: () -> Unit): MapWithContentTemplate {
        val pane = Pane.Builder()
            .addRow(Row.Builder().setTitle(LIVE_VIEW).addText(view).build())
            .addRow(Row.Builder().setTitle(TileKey.STATUS.title).addText(card.first).build())
            .addRow(Row.Builder().setTitle(STORAGE_HEAT).addText(card.second).build())
            .addAction(Action.Builder().setTitle("Lock clip").setIcon(icon(CarIconId.LOCK)).setFlags(Action.FLAG_PRIMARY).setOnClickListener(onMark).build())
            .addAction(Action.Builder().setTitle(if (side == CameraSide.FRONT) "Rear" else "Front").setOnClickListener(onSwitch).build())
            .build()
        val content = PaneTemplate.Builder(pane)
            .setHeader(Header.Builder().setTitle(TileKey.CAMERA_VIEW.title).setStartHeaderAction(Action.BACK).build())
            .build()
        return MapWithContentTemplate.Builder().setContentTemplate(content).build()
    }

    companion object {
        const val LIVE_VIEW = "Live view"
        const val STORAGE_HEAT = "Storage · heat"
    }
}
