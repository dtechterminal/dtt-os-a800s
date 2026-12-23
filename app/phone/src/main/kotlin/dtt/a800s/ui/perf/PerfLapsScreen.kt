package dtt.a800s.ui.perf

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.perf.LapLive
import dtt.a800s.camera.perf.PerfLapState
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.GroupButton
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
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

data class LapsUi(
    val connected: Boolean = false,
    val lap: PerfLapState = PerfLapState(),
    val live: LapLive? = null,
    val saved: List<SavedLine> = emptyList(),
    val busy: Boolean = false,
) {
    val session: Boolean get() = lap.state != "off"
    val hasLine: Boolean get() = lap.line != null
}

/** Lap timing (§17.5): the start/finish line, the session, the lap clock and the running delta. */
class PerfLapsViewModel(
    private val session: CameraSession,
    private val repo: CameraRepository,
    private val store: PerfStore,
) : ViewModel() {
    private val extras = MutableStateFlow(LapsUi())
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages.asSharedFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** The camera took the line, saved the session or refused something, to be felt. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    val ui: StateFlow<LapsUi> = combine(session.connection, session.state, store.settings, extras) { c, s, set, x ->
        x.copy(connected = c is ConnectionState.Connected, lap = s?.performance?.lap ?: x.lap, saved = set.lines)
    }.stateIn(viewModelScope, SharingStarted.Eagerly, LapsUi())

    init {
        session.holdPerformance(true)
        viewModelScope.launch { session.performance.collect { smp -> extras.update { it.copy(live = smp.lap) } } }
    }

    override fun onCleared() {
        session.holdPerformance(false)
    }

    /** The line through where the car is now, across its heading (the camera needs a heading). */
    fun setLineHere() = act { repo.lapLineSet(null, null); _outcomes.tryEmit(HapticEvent.Success) }

    fun clearLine() = act { repo.lapLineClear() }

    fun start() = act { repo.lapStart() }

    fun stop() = act {
        val id = repo.lapStop()
        if (id != null) {
            _messages.tryEmit(tr("Session saved to history"))
            _outcomes.tryEmit(HapticEvent.Success)
        }
    }

    fun clearReference() = act { repo.lapReferenceClear() }

    /** Keeps the current line on the phone, to use again at this track. */
    fun saveLine(name: String) {
        val l = ui.value.lap.line ?: return
        store.update { s -> s.copy(lines = s.lines.filterNot { it.name == name } + SavedLine.of(name, l)) }
        _messages.tryEmit(tr("Line saved as {0}", name))
    }

    fun useLine(l: SavedLine) = act { repo.lapLineSet(l.line(), l.widthM); _outcomes.tryEmit(HapticEvent.Success) }

    fun forgetLine(l: SavedLine) = store.update { s -> s.copy(lines = s.lines - l) }

    private fun act(block: suspend () -> Unit) {
        viewModelScope.launch {
            extras.update { it.copy(busy = true) }
            try {
                block()
            } catch (e: CameraApiException) {
                _messages.tryEmit(PerfMath.errorText(e.code))
                _outcomes.tryEmit(HapticEvent.Error)
            } finally {
                extras.update { it.copy(busy = false) }
            }
        }
    }
}

@Composable
fun PerfLapsScreen(vm: PerfLapsViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
    HapticOutcomes(vm.outcomes)
    val s = MaterialTheme.colorScheme
    val can = ui.connected && !ui.busy
    Box(Modifier.fillMaxSize()) {
        SubScreen(tr("Laps"), onBack) {
            Column(Modifier.padding(horizontal = 16.dp).padding(bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
                LapClock(ui)
                Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
                    if (ui.session) {
                        GroupButton(tr("Stop"), BoardIcons.Stop, vm::stop, 0, 2, weight = 1.4f, primary = true, enabled = can)
                    } else {
                        GroupButton(tr("Start"), BoardIcons.Timer, vm::start, 0, 2, weight = 1.4f, primary = true, enabled = can && ui.hasLine)
                    }
                    GroupButton(tr("Set line here"), BoardIcons.Target, vm::setLineHere, 1, 2, enabled = can && !ui.session)
                }
                if (!ui.hasLine) Txt(tr("Drive to the start/finish line, then Set line here. The camera needs to be moving to know which way the line faces."), BoardText.rowSub, color = s.onSurfaceVariant)
                BoardSection(tr("Line"))
                BoardGroup {
                    val l = ui.lap.line
                    BoardRow(
                        if (l != null) tr("Line set") else tr("No line"), groupShape(0, if (l != null) 3 else 1),
                        subtitle = l?.let { tr("{0} · facing {1}° · {2} m wide", String.format(java.util.Locale.ROOT, "%.5f, %.5f", it.lat, it.lon), String.format(java.util.Locale.ROOT, "%.0f", it.headingDeg), String.format(java.util.Locale.ROOT, "%.0f", it.widthM)) },
                        leading = { BlobIcon(BoardIcons.Route, BlobShapes.Clover, BlobTone.Tertiary) },
                    )
                    if (l != null) {
                        BoardRow(tr("Save this line"), groupShape(1, 3), subtitle = tr("Keep it on the phone for this track"), onClick = { vm.saveLine(tr("Track {0}", ui.saved.size + 1)) }, enabled = !ui.busy)
                        BoardRow(tr("Clear the line"), groupShape(2, 3), onClick = vm::clearLine, enabled = can && !ui.session)
                    }
                }
                if (ui.saved.isNotEmpty()) {
                    BoardSection(tr("Saved lines"))
                    BoardGroup {
                        ui.saved.forEachIndexed { i, l ->
                            BoardRow(
                                l.name, groupShape(i, ui.saved.size), subtitle = String.format(java.util.Locale.ROOT, "%.5f, %.5f", l.lat, l.lon),
                                onClick = { vm.useLine(l) }, onClickLabel = tr("Use this line"), enabled = can && !ui.session,
                                trailing = { GroupButton(tr("Forget"), null, { vm.forgetLine(l) }, 0, 1, height = 36.dp, weight = 0.01f, style = Dt.style(12.5f, 600)) },
                            )
                        }
                    }
                }
                if (ui.lap.reference == "result") {
                    BoardRow(tr("Racing a saved lap"), groupShape(0, 1), subtitle = tr("Reference {0} · tap to go back to this session's best", PerfFormat.lap(ui.lap.referenceLapS)), onClick = vm::clearReference, enabled = can)
                }
            }
        }
        SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).navigationBarsPadding().padding(bottom = 8.dp))
    }
}

@Composable
private fun LapClock(ui: LapsUi) {
    val s = MaterialTheme.colorScheme
    val live = ui.live
    val delta = live?.deltaS
    val deltaColor = when {
        delta == null -> s.onSurfaceVariant
        delta <= 0 -> LocalFixedColors.current.onGoodContainer
        else -> s.error
    }
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(28.dp)).background(s.surfaceContainerHigh).padding(18.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        val word = when (ui.lap.state) { "waiting" -> tr("Cross the line to start"); "timing" -> tr("Lap {0}", live?.lap ?: ui.lap.laps + 1); else -> tr("Not timing") }
        Txt(word, BoardText.rowTitle, color = s.onSurfaceVariant, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        Txt(
            if (ui.lap.state == "timing") PerfFormat.lap(live?.elapsedS) else "–",
            Dt.style(72f, 700, width = 118, lineHeight = 1f, tabular = true), color = s.onSurface,
        )
        Txt(if (delta != null) "${PerfFormat.delta(delta)} s" else tr("No reference yet"), Dt.style(22f, 650, tabular = true), color = deltaColor)
        Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
            Figure(PerfFormat.lap(ui.lap.lastLapS), tr("Last"))
            Figure(PerfFormat.lap(ui.lap.bestLapS), tr("Best"))
            Figure("${ui.lap.laps}", tr("Laps"))
        }
    }
}
