package dtt.a800s.ui.perf

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.perf.PerfCatalog
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.camera.perf.SpeedUnit
import dtt.a800s.camera.perf.TestSetup
import dtt.a800s.connection.CameraSession
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trOf
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardSwitch
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.GoodBadge
import dtt.a800s.ui.common.GroupButton
import dtt.a800s.ui.common.Segmented
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** The custom test being built: whole numbers in the owner's unit (distance in m or ft). */
data class CustomForm(
    val kind: PerfCatalog.CustomKind = PerfCatalog.CustomKind.ACCELERATION,
    val from: Int = 0,
    val to: Int = 100,
    val rollout: Boolean = false,
    val accelTrigger: Boolean = false,
    val triggerG: Double = 0.3,
)

data class TestsUi(
    val unit: SpeedUnit = SpeedUnit.KMH,
    val current: TestSetup? = null,
    val form: CustomForm = CustomForm(),
    val busy: Boolean = false,
) {
    val groups: List<Pair<PerfCatalog.Group, List<PerfCatalog.Entry>>> get() = PerfCatalog.grouped(unit)
    val currentId: String? get() = PerfCatalog.match(current)?.id
    val custom: TestSetup get() = PerfCatalog.custom(form.kind, form.from.toDouble(), form.to.toDouble(), unit, form.rollout, form.accelTrigger, form.triggerG)
    val problem: String? get() = PerfMath.validate(custom)
    val customLabel: String get() = PerfMath.label(custom)
}

/** The test picker: the catalogue and a custom builder; choosing sets the camera's test (§17.3). */
class PerfTestsViewModel(
    session: CameraSession,
    private val repo: CameraRepository,
    private val store: PerfStore,
) : ViewModel() {
    private val form = MutableStateFlow(CustomForm(to = if (store.settings.value.speedUnit == SpeedUnit.MPH) 60 else 100))
    private val busy = MutableStateFlow(false)
    private val _done = MutableSharedFlow<Unit>(extraBufferCapacity = 1)
    val done: SharedFlow<Unit> = _done.asSharedFlow()
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages.asSharedFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** The camera took or refused the test, to be felt. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    val ui: StateFlow<TestsUi> = combine(session.state, store.settings, form, busy) { s, set, f, b ->
        TestsUi(set.speedUnit, s?.performance?.test, f, b)
    }.stateIn(viewModelScope, SharingStarted.Eagerly, TestsUi(store.settings.value.speedUnit, form = form.value))

    fun choose(e: PerfCatalog.Entry) = set(e.test)

    fun chooseCustom() {
        // From the form itself, not [ui] (which follows it a dispatch later).
        val u = TestsUi(store.settings.value.speedUnit, form = form.value)
        u.problem?.let { _messages.tryEmit(it); return }
        set(u.custom)
    }

    fun edit(f: (CustomForm) -> CustomForm) = form.update { old ->
        val n = f(old)
        // A new kind starts from sensible numbers in the owner's unit.
        if (n.kind != old.kind) defaults(n.kind, store.settings.value.speedUnit).copy(rollout = n.rollout && n.kind != PerfCatalog.CustomKind.BRAKING) else n
    }

    private fun set(t: TestSetup) {
        viewModelScope.launch {
            busy.value = true
            try {
                repo.setPerformanceTest(t)
                _outcomes.tryEmit(HapticEvent.Success)
                _done.tryEmit(Unit)
            } catch (e: CameraApiException) {
                _outcomes.tryEmit(HapticEvent.Error)
                _messages.tryEmit(e.message?.substringAfter(": ")?.let(::trOf)?.takeIf { e.code == "invalid_value" } ?: PerfMath.errorText(e.code))
            } finally {
                busy.value = false
            }
        }
    }

    companion object {
        fun defaults(k: PerfCatalog.CustomKind, u: SpeedUnit): CustomForm = when (k) {
            PerfCatalog.CustomKind.ACCELERATION -> CustomForm(k, 0, if (u == SpeedUnit.MPH) 60 else 100)
            PerfCatalog.CustomKind.BRAKING -> CustomForm(k, if (u == SpeedUnit.MPH) 60 else 100, 0)
            PerfCatalog.CustomKind.DISTANCE -> CustomForm(k, 0, if (u == SpeedUnit.MPH) 1320 else 400, rollout = u == SpeedUnit.MPH)
        }

        /** Step for the plus and minus buttons. */
        fun step(k: PerfCatalog.CustomKind, u: SpeedUnit): Int = when (k) {
            PerfCatalog.CustomKind.DISTANCE -> if (u == SpeedUnit.MPH) 66 else 50
            else -> if (u == SpeedUnit.MPH) 5 else 10
        }
    }
}

/** [onChosen]: the camera has the test, so the screen closes by itself. */
@Composable
fun PerfTestsScreen(vm: PerfTestsViewModel, onBack: () -> Unit, onChosen: () -> Unit = onBack, onMessage: (String) -> Unit = {}) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    HapticOutcomes(vm.outcomes)
    LaunchedEffect(vm) { vm.done.collect { onChosen() } }
    LaunchedEffect(vm) { vm.messages.collect(onMessage) }
    SubScreen(tr("Tests"), onBack) {
        Column(Modifier.padding(horizontal = 16.dp).padding(bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            for ((group, entries) in ui.groups) {
                BoardSection(group.title)
                BoardGroup {
                    entries.forEachIndexed { i, e ->
                        val on = e.id == ui.currentId
                        BoardRow(
                            e.label, groupShape(i, entries.size), subtitle = subtitle(e),
                            container = if (on) MaterialTheme.colorScheme.secondaryContainer else MaterialTheme.colorScheme.surfaceContainerLow,
                            onClick = { vm.choose(e) }, enabled = !ui.busy, onClickLabel = tr("Use this test"),
                            trailing = if (on) ({ GoodBadge(tr("Chosen")) }) else null,
                        )
                    }
                }
            }
            BoardSection(tr("Custom"))
            CustomBuilder(ui, vm)
        }
    }
}

private fun subtitle(e: PerfCatalog.Entry): String = when (e.group) {
    PerfCatalog.Group.ACCELERATION -> if (e.test.isStanding) tr("From a standstill") else tr("Rolling start")
    PerfCatalog.Group.DISTANCE -> if (e.test.rollout) tr("From a standstill · 1 ft rollout") else tr("From a standstill")
    PerfCatalog.Group.BRAKING -> tr("Timed from the start speed to a stop")
}

@Composable
private fun CustomBuilder(ui: TestsUi, vm: PerfTestsViewModel) {
    val s = MaterialTheme.colorScheme
    val f = ui.form
    val distance = f.kind == PerfCatalog.CustomKind.DISTANCE
    val unitWord = if (distance) (if (ui.unit == SpeedUnit.MPH) "ft" else "m") else ui.unit.label
    val step = PerfTestsViewModel.step(f.kind, ui.unit)
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(22.dp)).background(s.surfaceContainerLow).padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Segmented(PerfCatalog.CustomKind.entries, f.kind, { kindLabel(it) }, { k -> vm.edit { it.copy(kind = k) } })
        if (!distance) Stepper(tr("From"), f.from, unitWord, step) { v -> vm.edit { it.copy(from = v) } }
        Stepper(if (distance) tr("Distance") else tr("To"), f.to, unitWord, step) { v -> vm.edit { it.copy(to = v) } }
        if (f.kind != PerfCatalog.CustomKind.BRAKING && (distance || f.from == 0)) {
            BoardRow(
                tr("1 ft rollout"), RoundedCornerShape(16.dp), subtitle = tr("Start timing after the first foot, as drag strips do"),
                container = s.surfaceContainer, toggled = f.rollout, onToggle = { on -> vm.edit { it.copy(rollout = on) } },
                trailing = { BoardSwitch(f.rollout, null) },
            )
        }
        if (f.kind == PerfCatalog.CustomKind.BRAKING) {
            BoardRow(
                tr("Start on the brake"), RoundedCornerShape(16.dp),
                subtitle = if (f.accelTrigger) tr("Timing starts at {0} g of braking", "%.1f".format(f.triggerG)) else tr("Timing starts as the speed falls through the start speed"),
                container = s.surfaceContainer, toggled = f.accelTrigger, onToggle = { on -> vm.edit { it.copy(accelTrigger = on) } },
                trailing = { BoardSwitch(f.accelTrigger, null) },
            )
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            Txt(ui.customLabel, Dt.style(20f, 650), color = s.onSurface, modifier = Modifier.weight(1f))
        }
        ui.problem?.let { Txt(it, BoardText.rowSub, color = s.error) }
        BigButton(tr("Use this test"), vm::chooseCustom, icon = BoardIcons.Check, enabled = ui.problem == null && !ui.busy)
    }
}

private fun kindLabel(k: PerfCatalog.CustomKind) = when (k) {
    PerfCatalog.CustomKind.ACCELERATION -> tr("Speed")
    PerfCatalog.CustomKind.DISTANCE -> tr("Distance")
    PerfCatalog.CustomKind.BRAKING -> tr("Braking")
}

@Composable
private fun Stepper(label: String, value: Int, unit: String, step: Int, onChange: (Int) -> Unit) {
    val s = MaterialTheme.colorScheme
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Column(Modifier.weight(1f)) {
            Txt(label, BoardText.rowSub, color = s.onSurfaceVariant)
            Txt("$value $unit", Dt.style(22f, 650, tabular = true), color = s.onSurface)
        }
        Row(Modifier.weight(1f), horizontalArrangement = Arrangement.spacedBy(2.dp)) {
            GroupButton("−", null, { onChange((value - step).coerceAtLeast(0)) }, 0, 2, height = 48.dp, contentDescription = tr("{0} down {1}", label, step), haptic = HapticEvent.Tick)
            GroupButton("+", null, { onChange(value + step) }, 1, 2, height = 48.dp, contentDescription = tr("{0} up {1}", label, step), haptic = HapticEvent.Tick)
        }
    }
}
