package dtt.a800s.ui.trips

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.logic.Trips
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.i18n.I18n
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trKey
import dtt.a800s.i18n.trOf
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Chevron
import dtt.a800s.ui.common.ConnectingNote
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.Segmented
import dtt.a800s.ui.common.fromStart
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.map.MapContent
import dtt.a800s.ui.map.MapMarker
import dtt.a800s.ui.map.MapSheetScreen
import dtt.a800s.ui.map.TrackMap
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.time.Instant
import java.time.ZoneId
import kotlin.math.roundToInt

enum class TripPeriod(private val key: String, val days: Long) {
    WEEK(trKey("Week"), 7), MONTH(trKey("Month"), 30), YEAR(trKey("Year"), 365);

    val label: String get() = trOf(key)
}

data class TripsUi(
    val period: TripPeriod = TripPeriod.WEEK,
    val trips: List<Trips.Trip> = emptyList(),
    val summary: Trips.Summary = Trips.Summary(0, 0.0, 0),
    val loading: Boolean = true,
    val error: String? = null,
    /** Not connected (A35); null while connected or first connecting. */
    val offline: OfflineNote? = null,
    /** [trips] were worked out at an earlier connection. */
    val earlier: Boolean = false,
    /** The first connection attempt, no trips yet: "Connecting to the camera…". */
    val connecting: Boolean = false,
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
            // Latest: losing the link cancels a GPS log download that can no longer finish.
            session.connection.collectLatest { c ->
                if (c is ConnectionState.Connected) {
                    _ui.update { it.copy(offline = null, connecting = false, loading = true) }
                    load()
                } else {
                    // A35: nothing to wait for without a link; show trips already worked out.
                    repo.cached()?.takeIf { all.isEmpty() }?.let { all = it; apply() }
                    _ui.update {
                        val first = Offline.connecting(c) && all.isEmpty()
                        it.copy(offline = Offline.note(c), connecting = first, loading = first, earlier = all.isNotEmpty(), error = null)
                    }
                }
            }
        }
    }

    private suspend fun load() {
        try {
            all = repo.trips()
            apply()
            _ui.update { it.copy(loading = false, error = null, earlier = false) }
        } catch (e: CameraApiException) {
            _ui.update { it.copy(loading = false, error = tr("Couldn't read GPS logs ({0})", e.code)) }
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

/**
 * Trips board: this period's routes on the map, Week / Month / Year, distance and hard braking as
 * big figures, and the drives as rows with coloured route icons. The board's date-picker button is
 * left out (there is no date picker); hard braking is counted from the GPS logs' speed and is left
 * out when the logs can't tell.
 */
@Composable
fun TripsScreen(vm: TripsViewModel, onBack: () -> Unit, onTrip: (Trips.Trip) -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val map = remember(ui.trips) { TripMaps.overview(ui.trips) }
    val s = MaterialTheme.colorScheme
    MapSheetScreen(
        title = tr("Trips"),
        onBack = onBack,
        map = { modifier, fit, attribution ->
            TrackMap(
                map, trn(
                    ui.summary.trips, "Map of {0} trip, {1}, with where it started, ended and braked hard", "Map of {0} trips, {1}, with where each started, ended and braked hard",
                    Format.km(ui.summary.distanceM),
                ),
                modifier, fitPadding = fit, attributionPadding = attribution,
            )
        },
    ) {
        Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(18.dp)) {
            Segmented(TripPeriod.entries, ui.period, { it.label }, vm::setPeriod)
            Figures(ui.summary)
            ui.offline?.let { OfflineCard(it, extra = if (ui.earlier) tr("These trips are from the last time the phone read the camera's GPS logs.") else null) }
            if (ui.connecting) ConnectingNote()
            else if (ui.loading) Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) { CircularWavyProgressIndicator() }
            ui.error?.let { Txt(it, style = BoardText.rowSub, color = s.error) }
            if (!ui.loading && ui.error == null && ui.offline == null && ui.trips.isEmpty()) {
                Txt(tr("No drives in this period."), style = BoardText.body, color = s.onSurfaceVariant)
            }
            val zone = ZoneId.systemDefault()
            BoardGroup {
                ui.trips.forEachIndexed { i, t ->
                    val (shape, bg, fg) = when (i % 3) {
                        0 -> Triple(BlobShapes.Cookie, s.primary, s.onPrimary)
                        1 -> Triple(BlobShapes.Clover, s.tertiary, s.onTertiary)
                        else -> Triple(BlobShapes.Pent, s.onSurfaceVariant, s.surface)
                    }
                    BoardRow(
                        Format.way(t.from, t.to), groupShape(i, ui.trips.size),
                        subtitle = "${Format.dayTime(t.start.atZone(zone).toLocalDateTime())} · ${Format.km(t.distanceM)} · ${Format.minutes(t.durationS)}",
                        leading = { BlobIcon(if (i % 3 == 2) BoardIcons.Navigate else BoardIcons.Route, shape, bg, fg) },
                        onClick = { onTrip(t) }, onClickLabel = tr("Open trip"),
                        trailing = {
                            val n = t.hardBrakes ?: 0
                            if (n > 0) Badge(trn(n, "{0} hard brake", "{0} hard brakes"), s.secondaryContainer, s.onSecondaryContainer) else Chevron()
                        },
                    )
                }
            }
        }
    }
}

/** Distance and hard braking, 56 sp, with a hairline between (CSS flex: the padding sits outside the shares). */
@Composable
private fun Figures(sum: Trips.Summary) {
    val s = MaterialTheme.colorScheme
    val km = sum.distanceM / 1000
    val distance = if (km >= 100) "${km.roundToInt()}" else String.format(I18n.locale, "%.1f", km)
    Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp)) {
        Figure(tr("Distance"), distance, "km", trn(sum.trips, "{0} trip", "{0} trips"), Modifier.weight(1f))
        sum.hardBrakes?.let { n ->
            Spacer(Modifier.width(18.dp))
            Figure(
                tr("Hard braking"), "$n", null, tr("from the GPS logs"),
                Modifier.weight(1f).drawBehind { val x = fromStart(-18.dp.toPx() + 0.5f); drawLine(s.outlineVariant, Offset(x, 0f), Offset(x, size.height), 1.dp.toPx()) },
            )
        }
    }
}

@Composable
private fun Figure(label: String, value: String, unit: String?, sub: String, modifier: Modifier) {
    val s = MaterialTheme.colorScheme
    Column(modifier, verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Txt(label, style = Dt.style(13f), color = s.onSurfaceVariant)
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            Txt(value, style = Dt.style(56f, 750, width = 122, lineHeight = 1f, tracking = -0.01f, tabular = true), maxLines = 1, modifier = Modifier.alignByBaseline())
            unit?.let { Txt(it, style = Dt.style(18f, 600), modifier = Modifier.alignByBaseline()) }
        }
        Txt(sub, style = BoardText.rowSub, color = s.onSurfaceVariant)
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
