package dtt.a800s.ui.trips

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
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
import dtt.a800s.ui.map.MapContent
import dtt.a800s.ui.map.MapMarker
import dtt.a800s.ui.map.MapSheetScreen
import dtt.a800s.ui.map.TrackMap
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
            _ui.update { it.copy(loading = false, error = null) }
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
        // A period change while the logs are still downloading keeps the spinner.
        _ui.update { it.copy(trips = shown, summary = Trips.summary(shown)) }
    }
}

@Composable
fun TripsScreen(vm: TripsViewModel, onBack: () -> Unit, onTrip: (Trips.Trip) -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val map = remember(ui.trips) { TripMaps.overview(ui.trips) }
    MapSheetScreen(
        title = "Trips",
        onBack = onBack,
        map = { modifier, fit, attribution ->
            TrackMap(
                map, "Map of ${ui.summary.trips} trips, ${Format.km(ui.summary.distanceM)}, with where each started, ended and braked hard",
                modifier, fitPadding = fit, attributionPadding = attribution,
            )
        },
    ) {
        LazyRow(contentPadding = PaddingValues(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            items(TripPeriod.entries) { p ->
                FilterChip(selected = ui.period == p, onClick = { vm.setPeriod(p) }, label = { Text(p.label) }, modifier = Modifier.heightIn(min = 48.dp))
            }
        }
        Row(Modifier.fillMaxWidth().padding(20.dp), horizontalArrangement = Arrangement.SpaceBetween) {
            BigNumber(Format.km(ui.summary.distanceM), "Driven")
            BigNumber("${ui.summary.trips}", "Trips")
            BigNumber(ui.summary.hardBrakes?.toString() ?: "–", "Hard brakes")
        }
        if (ui.loading) Box(Modifier.fillMaxWidth().padding(32.dp), contentAlignment = Alignment.Center) { CircularWavyProgressIndicator() }
        ui.error?.let { Text(it, Modifier.padding(20.dp), color = MaterialTheme.colorScheme.error) }
        SectionTitle("Drives")
        CardGroup {
            val zone = ZoneId.systemDefault()
            ui.trips.forEach { t ->
                InfoRow(
                    DttIcons.Route, "${t.from} → ${t.to}",
                    "${Format.dayTime(t.start.atZone(zone).toLocalDateTime())} · ${Format.km(t.distanceM)} · ${Format.minutes(t.durationS)}" +
                        (t.hardBrakes?.takeIf { it > 0 }?.let { " · $it hard brake${if (it == 1) "" else "s"}" } ?: ""),
                    modifier = Modifier.clickable(onClickLabel = "Open trip") { onTrip(t) },
                ) { Icon(DttIcons.ChevronRight, contentDescription = null) }
            }
        }
        Text(
            "Worked out on this phone from the camera's GPS logs." +
                if (ui.summary.hardBrakes == null && ui.trips.isNotEmpty()) " Hard brakes need the logs' speed, which this camera doesn't give in a known unit yet." else "",
            Modifier.padding(20.dp), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** What the trip maps draw (pure; the start, end and hard-brake markers of each trip). */
object TripMaps {
    fun markers(t: Trips.Trip): List<MapMarker> = buildList {
        t.points.firstOrNull()?.let { add(MapMarker(it.lat, it.lon, MapMarker.Kind.START)) }
        t.points.lastOrNull()?.let { add(MapMarker(it.lat, it.lon, MapMarker.Kind.END)) }
        t.brakePoints.forEach { add(MapMarker(it.lat, it.lon, MapMarker.Kind.BRAKE)) }
    }

    fun overview(trips: List<Trips.Trip>): MapContent = MapContent(tracks = trips.map { it.points }, markers = trips.flatMap(::markers))

    fun trip(t: Trips.Trip): MapContent = MapContent(tracks = listOf(t.points), markers = markers(t))
}
