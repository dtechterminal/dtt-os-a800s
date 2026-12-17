package dtt.a800s.car

import androidx.car.app.model.Action
import androidx.car.app.model.CarColor
import androidx.car.app.model.CarIcon
import androidx.car.app.model.GridItem
import androidx.car.app.model.GridTemplate
import androidx.car.app.model.Header
import androidx.car.app.model.ItemList
import androidx.car.app.model.MessageTemplate
import androidx.car.app.model.OnClickListener
import androidx.car.app.model.Pane
import androidx.car.app.model.PaneTemplate
import androidx.car.app.model.ParkedOnlyOnClickListener
import androidx.car.app.model.Row
import dtt.a800s.camera.CameraSide
import java.time.ZoneId

/**
 * Builds the Car App Library templates from [CarModel] data. Icons come from [icon], so tests
 * can pass standard icons without a Context. Everything here needs Car API 7 (`Header` on grid,
 * pane and message templates; the grid's floating action button), which the manifest declares
 * as `androidx.car.app.minCarApiLevel`.
 *
 * Template budget (template-restrictions): Home is a `GridTemplate` refreshed in place, the
 * camera view a `PaneTemplate` refreshed in place, and Not an event a `MessageTemplate` that
 * pops back. The deepest task is Home → camera view or Home → confirm: two of the five steps.
 */
class CarTemplates(private val icon: (CarIconId) -> CarIcon) {

    /** AutoHome / AutoSplitStatus boards. [gridLimit]: `ConstraintManager.CONTENT_LIMIT_TYPE_GRID`. */
    fun home(home: CarHome, gridLimit: Int, onCommand: (CarCommand) -> Unit): GridTemplate {
        val items = ItemList.Builder()
        for (t in home.visibleTiles(gridLimit)) {
            val b = GridItem.Builder().setTitle(t.title).setText(t.text).setImage(icon(t.icon), GridItem.IMAGE_TYPE_ICON)
            if (t.command != CarCommand.NONE) b.setOnClickListener(listener(t.parkedOnly) { onCommand(t.command) })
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
     * AutoLive / AutoSplitLive boards, as far as templates go: a still picture (no video surface
     * for this category), Front/Rear and Lock clip. [image] is drawn only when [gate] is OPEN.
     * The header and row titles never change, so each new still is a refresh, not a new step.
     */
    fun cameraView(
        gate: GateState,
        side: CameraSide,
        image: CarIcon?,
        /** Why there is no picture although the gate is open (no signal, too hot, not connected). */
        detail: String?,
        onSwitch: () -> Unit,
        onMark: () -> Unit,
    ): PaneTemplate {
        val where = if (side == CameraSide.FRONT) "Front" else "Rear"
        val row = Row.Builder().setTitle(PARKED_ONLY).addText(ParkedGate.message(gate))
        if (gate == GateState.OPEN) {
            row.addText(
                when {
                    detail != null -> "$where camera · $detail"
                    image == null -> "$where camera · loading…"
                    else -> "$where camera · still picture"
                },
            )
        }
        val pane = Pane.Builder().addRow(row.build())
        if (gate == GateState.OPEN && image != null) pane.setImage(image)
        pane.addAction(Action.Builder().setTitle("Lock clip").setIcon(icon(CarIconId.LOCK)).setFlags(Action.FLAG_PRIMARY).setOnClickListener(onMark).build())
        pane.addAction(Action.Builder().setTitle(if (side == CameraSide.FRONT) "Rear" else "Front").setOnClickListener(onSwitch).build())
        return PaneTemplate.Builder(pane.build())
            .setHeader(Header.Builder().setTitle(TileKey.CAMERA_VIEW.title).setStartHeaderAction(Action.BACK).build())
            .build()
    }

    private fun listener(parkedOnly: Boolean, block: () -> Unit): OnClickListener {
        val l = OnClickListener { block() }
        return if (parkedOnly) ParkedOnlyOnClickListener.create(l) else l
    }

    companion object {
        const val PARKED_ONLY = "Parked only"
    }
}
