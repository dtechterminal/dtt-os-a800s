package dtt.a800s.ui.trips

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.logic.Trips
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.common.BigNumber
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.common.SubScreen
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.time.Instant
import java.time.ZoneId

enum class TripPeriod(val label: String, val days: Long) { WEEK("7 days", 7), MONTH("30 days", 30), ALL("All", 36_500) }

data class TripsUi(
    val period: TripPeriod = TripPeriod.WEEK,
    val trips: List<Trips.Trip> = emptyList(),
    val summary: Trips.Summary = Trips.Summary(0, 0.0, 0),
    val loading: Boolean = true,
    val error: String? = null,
)

/** Trips (placeholder until dtt-core, D12): computed on the phone from the camera's GPS logs. */
class TripsViewModel(
    private val repo: TripsRepository,
    session: CameraSession,
    private val clock: () -> Instant = Instant::now,
) : ViewModel() {
    private val _ui = MutableStateFlow(TripsUi())
    val ui: StateFlow<TripsUi> = _ui.asStateFlow()
    private var all: List<Trips.Trip> = emptyList()

    init {
        viewModelScope.launch {
            session.connection.collect { if (it is ConnectionState.Connected) load() }
        }
    }

    private suspend fun load() {
        try {
            all = repo.trips()
            apply()
        } catch (e: CameraApiException) {
            _ui.update { it.copy(loading = false, error = "Couldn't read GPS logs (${e.code})") }
        }
    }

    fun setPeriod(p: TripPeriod) {
        _ui.update { it.copy(period = p) }
        apply()
    }

    private fun apply() {
        val from = clock().minusSeconds(_ui.value.period.days * 86_400)
        val shown = all.filter { it.start > from }
        _ui.update { it.copy(trips = shown, summary = Trips.summary(shown), loading = false, error = null) }
    }
}

@Composable
fun TripsScreen(vm: TripsViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    var open by remember { mutableStateOf<Trips.Trip?>(null) }
    SubScreen("Trips", onBack) {
        LazyRow(contentPadding = PaddingValues(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            items(TripPeriod.entries) { p ->
                FilterChip(selected = ui.period == p, onClick = { vm.setPeriod(p) }, label = { Text(p.label) }, modifier = Modifier.heightIn(min = 48.dp))
            }
        }
        Row(Modifier.fillMaxWidth().padding(20.dp), horizontalArrangement = Arrangement.SpaceBetween) {
            BigNumber(Format.km(ui.summary.distanceM), "Driven")
            BigNumber("${ui.summary.trips}", "Trips")
            BigNumber("${ui.summary.hardBrakes}", "Hard brakes")
        }
        if (ui.loading) Box(Modifier.fillMaxWidth().padding(32.dp), contentAlignment = Alignment.Center) { CircularWavyProgressIndicator() }
        ui.error?.let { Text(it, Modifier.padding(20.dp), color = MaterialTheme.colorScheme.error) }
        val shown = open ?: ui.trips.firstOrNull()
        if (shown != null) {
            RouteSketch(shown, Modifier.padding(horizontal = 16.dp))
        }
        SectionTitle("Drives")
        CardGroup {
            val zone = ZoneId.systemDefault()
            ui.trips.forEach { t ->
                InfoRow(
                    DttIcons.Route, "${t.from} → ${t.to}",
                    "${Format.dayTime(t.start.atZone(zone).toLocalDateTime())} · ${Format.km(t.distanceM)} · ${Format.minutes(t.durationS)}" +
                        if (t.hardBrakes > 0) " · ${t.hardBrakes} hard brake${if (t.hardBrakes == 1) "" else "s"}" else "",
                    modifier = Modifier.clickable(onClickLabel = "Show route") { open = t },
                )
            }
        }
        Text(
            "Worked out on this phone from the camera's GPS logs. Places are named only for the simulated camera.",
            Modifier.padding(20.dp), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** A route outline without map tiles (no network map library): the GPS track scaled to fit. */
@Composable
private fun RouteSketch(t: Trips.Trip, modifier: Modifier) {
    val line = MaterialTheme.colorScheme.primary
    val dot = MaterialTheme.colorScheme.tertiary
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer, shape = RoundedCornerShape(24.dp),
        modifier = modifier.fillMaxWidth().aspectRatio(16f / 9f)
            .semantics { contentDescription = "Route from ${t.from} to ${t.to}, ${Format.km(t.distanceM)}" },
    ) {
        Canvas(Modifier.fillMaxSize().padding(20.dp)) {
            val pts = t.points
            if (pts.size < 2) return@Canvas
            val minLat = pts.minOf { it.lat }; val maxLat = pts.maxOf { it.lat }
            val minLon = pts.minOf { it.lon }; val maxLon = pts.maxOf { it.lon }
            val span = maxOf(maxLat - minLat, maxLon - minLon, 1e-6)
            fun at(lat: Double, lon: Double) = Offset(
                (((lon - minLon) / span) * size.minDimension + (size.width - size.minDimension * (maxLon - minLon) / span) / 2).toFloat(),
                (size.height - (((lat - minLat) / span) * size.minDimension + (size.height - size.minDimension * (maxLat - minLat) / span) / 2)).toFloat(),
            )
            val path = Path()
            pts.forEachIndexed { i, p -> val o = at(p.lat, p.lon); if (i == 0) path.moveTo(o.x, o.y) else path.lineTo(o.x, o.y) }
            drawPath(path, line, style = Stroke(width = 6f, cap = StrokeCap.Round))
            drawCircle(dot, 10f, at(pts.first().lat, pts.first().lon))
            drawCircle(line, 12f, at(pts.last().lat, pts.last().lon))
        }
    }
}
