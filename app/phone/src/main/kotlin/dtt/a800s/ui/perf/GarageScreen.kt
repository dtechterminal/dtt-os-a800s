package dtt.a800s.ui.perf

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.perf.PowerUnit
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.GoodBadge
import dtt.a800s.ui.common.Segmented
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import java.util.UUID

/** The car being edited, as typed (numbers stay text until saved). */
data class VehicleForm(
    val id: String? = null,
    val name: String = "",
    val mass: String = "1500",
    val year: String = "",
    val drivetrain: String = "rwd",
    val intake: String = "na",
    val cdA: String = "0.70",
    val loss: String = "15",
) {
    /** Null with a reason when it can't be saved. */
    fun problem(): String? = when {
        name.isBlank() -> tr("Give the car a name")
        mass.toDoubleOrNull()?.takeIf { it in 300.0..5000.0 } == null -> tr("Weight with driver: 300 to 5,000 kg")
        year.isNotBlank() && year.toIntOrNull()?.takeIf { it in 1900..2100 } == null -> tr("Year: four digits")
        cdA.toDoubleOrNull()?.takeIf { it in 0.1..3.0 } == null -> tr("Drag area: 0.1 to 3.0 m²")
        loss.toDoubleOrNull()?.takeIf { it in 0.0..40.0 } == null -> tr("Drivetrain loss: 0 to 40 %")
        else -> null
    }

    fun vehicle(newId: () -> String): Vehicle = Vehicle(
        id = id ?: newId(), name = name.trim(), massKg = mass.toDouble(), drivetrain = drivetrain, intake = intake,
        year = year.toIntOrNull(), cdA = cdA.toDouble(), lossPct = loss.toDouble(),
    )

    companion object {
        fun of(v: Vehicle) = VehicleForm(
            v.id, v.name, v.massKg.toInt().toString(), v.year?.toString().orEmpty(), v.drivetrain, v.intake,
            String.format(java.util.Locale.ROOT, "%.2f", v.cdA), v.lossPct.toInt().toString(),
        )
    }
}

data class GarageUi(
    val vehicles: List<Vehicle> = emptyList(),
    val selected: String? = null,
    val power: PowerUnit = PowerUnit.HP,
    val form: VehicleForm? = null,
)

/** The garage: cars kept on the phone; the chosen one feeds the power estimate. */
class GarageViewModel(private val store: PerfStore, private val newId: () -> String = { UUID.randomUUID().toString() }) : ViewModel() {
    private val form = MutableStateFlow<VehicleForm?>(null)

    val ui: StateFlow<GarageUi> = combine(store.vehicles, store.settings, form) { v, s, f ->
        GarageUi(v, store.vehicle?.id, s.power, f)
    }.stateIn(viewModelScope, SharingStarted.Eagerly, GarageUi())

    fun add() { form.value = VehicleForm() }

    fun edit(v: Vehicle) { form.value = VehicleForm.of(v) }

    fun change(f: (VehicleForm) -> VehicleForm) = form.update { it?.let(f) }

    fun close() { form.value = null }

    /** Saves the form; false (and nothing saved) while it has a problem. */
    fun save(): Boolean {
        val f = form.value ?: return false
        if (f.problem() != null) return false
        store.save(f.vehicle(newId))
        form.value = null
        return true
    }

    fun delete() {
        form.value?.id?.let(store::delete)
        form.value = null
    }

    fun select(v: Vehicle) = store.update { it.copy(vehicleId = v.id) }

    fun setPower(u: PowerUnit) = store.update { it.copy(powerUnit = u.name) }
}

@Composable
fun GarageScreen(vm: GarageViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val f = ui.form
    SubScreen(if (f == null) tr("Garage") else if (f.id == null) tr("Add a car") else tr("Edit car"), if (f == null) onBack else vm::close) {
        Column(Modifier.padding(horizontal = 16.dp).padding(bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            if (f == null) List(ui, vm) else Editor(f, vm)
        }
    }
}

@Composable
private fun List(ui: GarageUi, vm: GarageViewModel) {
    val s = MaterialTheme.colorScheme
    val haptics = rememberHaptics()
    if (ui.vehicles.isEmpty()) {
        Txt(tr("No cars yet. Add one to see power estimates on your results."), BoardText.body, color = s.onSurfaceVariant)
    }
    BoardGroup {
        ui.vehicles.forEachIndexed { i, v ->
            BoardRow(
                v.name, groupShape(i, ui.vehicles.size), subtitle = v.summary,
                leading = { BlobIcon(BoardIcons.Car, BlobShapes.Sunny, if (v.id == ui.selected) BlobTone.Primary else BlobTone.Secondary) },
                onClick = { vm.select(v) }, onClickLabel = tr("Use this car"),
                trailing = {
                    if (v.id == ui.selected) GoodBadge(tr("In use"))
                    Txt(
                        tr("Edit"), BoardText.rowSub, color = s.primary,
                        modifier = Modifier.clip(RoundedCornerShape(8.dp)).clickable(role = Role.Button) { haptics.perform(HapticEvent.Press); vm.edit(v) }.padding(horizontal = 8.dp, vertical = 6.dp),
                    )
                },
            )
        }
    }
    BigButton(tr("Add a car"), vm::add, icon = BoardIcons.Car, tonal = ui.vehicles.isNotEmpty())
    BoardSection(tr("Power unit"))
    Segmented(PowerUnit.entries, ui.power, { it.label }, vm::setPower)
}

@Composable
private fun Editor(f: VehicleForm, vm: GarageViewModel) {
    val s = MaterialTheme.colorScheme
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(22.dp)).background(s.surfaceContainerLow).padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Field(tr("Name"), f.name) { v -> vm.change { it.copy(name = v) } }
        Field(tr("Weight with driver (kg)"), f.mass, KeyboardType.Number) { v -> vm.change { it.copy(mass = v) } }
        Field(tr("Year"), f.year, KeyboardType.Number) { v -> vm.change { it.copy(year = v) } }
        Txt(tr("Drive##drivetrain"), BoardText.rowSub, color = s.onSurfaceVariant)
        Segmented(Vehicle.DRIVETRAINS.keys.toList(), f.drivetrain, { Vehicle.DRIVETRAINS.getValue(it) }, { v -> vm.change { it.copy(drivetrain = v) } })
        Txt(tr("Engine"), BoardText.rowSub, color = s.onSurfaceVariant)
        val intakes = Vehicle.INTAKES.keys.toList()
        Segmented(intakes.take(3), f.intake.takeIf { it in intakes.take(3) }, { Vehicle.INTAKES.getValue(it) }, { v -> vm.change { it.copy(intake = v) } })
        Segmented(intakes.drop(3), f.intake.takeIf { it in intakes.drop(3) }, { Vehicle.INTAKES.getValue(it) }, { v -> vm.change { it.copy(intake = v) } })
        Field(tr("Drag area CdA (m²)"), f.cdA, KeyboardType.Decimal) { v -> vm.change { it.copy(cdA = v) } }
        Field(tr("Drivetrain loss (%)"), f.loss, KeyboardType.Number) { v -> vm.change { it.copy(loss = v) } }
        Txt(tr("A typical car is 0.6 to 0.8 m² of drag area; 10 to 20 % drivetrain loss."), BoardText.rowSub, color = s.onSurfaceVariant)
        f.problem()?.let { Txt(it, BoardText.rowSub, color = s.error) }
    }
    BigButton(tr("Save"), { vm.save() }, icon = BoardIcons.Check, enabled = f.problem() == null)
    if (f.id != null) BoardRow(tr("Delete this car"), groupShape(0, 1), titleStyle = BoardText.rowTitle.copy(color = s.error), onClick = vm::delete)
}

@Composable
private fun Field(label: String, value: String, keyboard: KeyboardType = KeyboardType.Text, onChange: (String) -> Unit) {
    OutlinedTextField(
        value, onChange, label = { Txt(label, BoardText.rowSub) }, singleLine = true, textStyle = BoardText.body.copy(color = MaterialTheme.colorScheme.onSurface),
        keyboardOptions = KeyboardOptions(keyboardType = keyboard), modifier = Modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp),
    )
}
