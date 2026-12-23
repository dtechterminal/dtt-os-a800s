package dtt.a800s.ui.perf

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.ui.semantics.Role
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.camera.perf.PerfResult
import dtt.a800s.camera.perf.SpeedUnit
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.LazySubScreen
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.Segmented
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

enum class HistoryFilter {
    ALL, SPEED, DISTANCE, BRAKING, LAPS;

    val label: String
        get() = when (this) {
            ALL -> tr("All")
            SPEED -> tr("Speed")
            DISTANCE -> tr("Distance")
            BRAKING -> tr("Braking")
            LAPS -> tr("Laps")
        }
}

/** One test label's runs, oldest first, for the trend chart and the bests. */
data class Trend(val label: String, val runs: List<PerfResult>) {
    val best: PerfResult? get() = runs.filter { it.timeS != null }.minByOrNull { it.timeS!! }
}

data class HistoryUi(
    val items: List<PerfResult> = emptyList(),
    val filter: HistoryFilter = HistoryFilter.ALL,
    val trendLabel: String? = null,
    val unit: SpeedUnit = SpeedUnit.KMH,
    val slopeLimitPct: Double = 1.0,
    val loading: Boolean = true,
    val more: Boolean = false,
    val error: String? = null,
    /** Not connected (A35); null while connected or first connecting. */
    val offline: OfflineNote? = null,
) {
    val shown: List<PerfResult> get() = items.filter { matches(it, filter) }

    /** Labels with runs in the filter, most runs first. */
    val trends: List<Trend> get() = PerfHistory.trends(shown)

    val trend: Trend? get() = trends.firstOrNull { it.label == trendLabel } ?: trends.firstOrNull()
}

object PerfHistory {
    fun trends(results: List<PerfResult>): List<Trend> = results
        .groupBy(PerfFormat::title)
        .map { (label, runs) -> Trend(label, runs.sortedBy { it.startedAt }) }
        .sortedWith(compareByDescending<Trend> { it.runs.size }.thenBy { it.label })
}

internal fun matches(r: PerfResult, f: HistoryFilter): Boolean = when (f) {
    HistoryFilter.ALL -> true
    HistoryFilter.SPEED -> r.kind == Perf.ACCEL && r.test?.isDistance != true
    HistoryFilter.DISTANCE -> r.kind == Perf.ACCEL && r.test?.isDistance == true
    HistoryFilter.BRAKING -> r.kind == Perf.DECEL
    HistoryFilter.LAPS -> r.kind == Perf.LAP
}

/** The camera's saved results (§17.6), newest first, paged; new ones appear as they are saved. */
class PerfHistoryViewModel(
    private val repo: CameraRepository,
    session: CameraSession,
    store: PerfStore,
) : ViewModel() {
    private val state = MutableStateFlow(HistoryUi())
    private var cursor: String? = null

    val ui: StateFlow<HistoryUi> = combine(state, store.settings) { s, set -> s.copy(unit = set.speedUnit, slopeLimitPct = set.slopeLimitPct) }
        .stateIn(viewModelScope, SharingStarted.Eagerly, HistoryUi())

    init {
        viewModelScope.launch {
            // Latest: losing the link cancels a load that can no longer finish (A35).
            session.connection.collectLatest { c ->
                val note = Offline.note(c)
                state.update { it.copy(offline = note, loading = if (c is ConnectionState.Connected) it.loading else Offline.connecting(c) && it.items.isEmpty()) }
                if (c is ConnectionState.Connected) reload()
            }
        }
        viewModelScope.launch { session.events.filterIsInstance<CameraEvent.PerformanceResult>().collect { reload() } }
    }

    suspend fun reload() {
        cursor = null
        load(replace = true)
    }

    fun loadMore() {
        viewModelScope.launch { load(replace = false) }
    }

    private suspend fun load(replace: Boolean) {
        state.update { it.copy(loading = true) }
        try {
            val page = repo.performanceResults(PAGE, if (replace) null else cursor)
            cursor = page.nextCursor
            state.update { s ->
                val items = if (replace) page.items else (s.items + page.items).distinctBy { it.id }
                s.copy(items = items, loading = false, more = page.nextCursor != null, error = null)
            }
        } catch (e: CameraApiException) {
            state.update { it.copy(loading = false, error = PerfMath.errorText(e.code)) }
        }
    }

    fun setFilter(f: HistoryFilter) = state.update { it.copy(filter = f, trendLabel = null) }

    fun setTrend(label: String) = state.update { it.copy(trendLabel = label) }

    companion object {
        const val PAGE = 50
    }
}

@Composable
fun PerfHistoryScreen(vm: PerfHistoryViewModel, onBack: () -> Unit, onResult: (String) -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val s = MaterialTheme.colorScheme
    LazySubScreen(tr("History"), onBack) {
        item(key = "filter") {
            Column(Modifier.padding(horizontal = 16.dp, vertical = 4.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Segmented(HistoryFilter.entries, ui.filter, { it.label }, vm::setFilter, style = Dt.style(12.5f, 600))
                ui.trend?.let { TrendCard(ui, it, vm) }
            }
        }
        ui.offline?.let { note ->
            item(key = "offline") {
                OfflineCard(
                    note, Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                    extra = if (ui.items.isNotEmpty()) tr("Below are the results as last read from the camera.") else tr("Results are kept on the camera; they show once it is connected."),
                )
            }
        }
        if (ui.loading && ui.items.isEmpty()) {
            item(key = "loading") { Box(Modifier.fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) { CircularWavyProgressIndicator() } }
        }
        ui.error?.let { e -> item(key = "error") { Txt(e, BoardText.rowSub, Modifier.padding(16.dp), color = s.error) } }
        if (!ui.loading && ui.error == null && ui.offline == null && ui.shown.isEmpty()) {
            item(key = "empty") { Txt(tr("No results yet. Arm a test on the dashboard and drive."), BoardText.body, Modifier.padding(16.dp), color = s.onSurfaceVariant) }
        }
        item(key = "rows") {
            Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) {
                BoardGroup {
                    val list = ui.shown
                    list.forEachIndexed { i, r -> ResultRow(r, ui, groupShape(i, list.size)) { onResult(r.id) } }
                }
            }
        }
        if (ui.more) {
            item(key = "more") { BigButton(tr("Load more"), vm::loadMore, Modifier.padding(16.dp), tonal = true, enabled = !ui.loading) }
        }
    }
}

@Composable
private fun TrendCard(ui: HistoryUi, t: Trend, vm: PerfHistoryViewModel) {
    val s = MaterialTheme.colorScheme
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(22.dp)).background(s.surfaceContainerLow).padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (ui.trends.size > 1) {
            val haptics = rememberHaptics()
            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                ui.trends.forEach { trend ->
                    val on = trend.label == t.label
                    Txt(
                        "${trend.label} · ${trend.runs.size}", Dt.style(12.5f, 600), color = if (on) s.onPrimary else s.onSecondaryContainer, maxLines = 1,
                        modifier = Modifier.clip(RoundedCornerShape(18.dp)).background(if (on) s.primary else s.secondaryContainer)
                            .selectable(on, role = Role.RadioButton) { if (!on) haptics.perform(HapticEvent.Tick); vm.setTrend(trend.label) }.padding(horizontal = 14.dp, vertical = 8.dp),
                    )
                }
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Txt(t.label, BoardText.rowTitle, color = s.onSurface)
                Txt(trn(t.runs.size, "{0} run · best {1}", "{0} runs · best {1}", t.best?.let(PerfFormat::headline) ?: "–"), BoardText.rowSub, color = s.onSurfaceVariant)
            }
        }
        val pts = t.runs.mapIndexedNotNull { i, r -> r.timeS?.let { (i + 1).toDouble() to it } }
        if (pts.size > 1) LineChart(
            listOf(Series(pts, s.primary)),
            xLabel = { tr("run {0}", it.toInt()) }, yLabel = { PerfFormat.seconds(it) },
            fromZero = false,
            description = trn(
                pts.size, "{1}: {0} run, from {2} to {3}", "{1}: {0} runs, from {2} to {3}",
                t.label, PerfFormat.seconds(pts.firstOrNull()?.second), PerfFormat.seconds(pts.lastOrNull()?.second),
            ),
            height = 120.dp,
        )
    }
}

@Composable
private fun ResultRow(r: PerfResult, ui: HistoryUi, shape: androidx.compose.ui.graphics.Shape, onClick: () -> Unit) {
    val s = MaterialTheme.colorScheme
    val (qb, qf) = qualityColors(r.quality)
    val flags = listOfNotNull(
        PerfFormat.whenStarted(r),
        r.laps?.let { trn(it, "{0} lap", "{0} laps") },
        tr("Downhill").takeIf { PerfMath.downhillAssisted(r, ui.slopeLimitPct) },
    ).joinToString(" · ")
    BoardRow(
        PerfFormat.title(r), shape, subtitle = flags, onClick = onClick, onClickLabel = tr("Open the result"),
        trailing = {
            Column(horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Txt(PerfFormat.headline(r), Dt.style(18f, 700, tabular = true), color = s.onSurface)
                if (r.quality != Perf.GOOD) Badge(PerfFormat.quality(r.quality), qb, qf)
                else if (r.trapSpeedMps != null) Txt("@ ${PerfFormat.speed(r.trapSpeedMps, ui.unit)}", BoardText.rowSub, color = s.onSurfaceVariant)
            }
        },
    )
}
