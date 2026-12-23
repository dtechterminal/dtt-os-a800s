package dtt.a800s.ui.trips

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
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
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.BigNumber
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.ConnectingNote
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.map.MapSheetScreen
import dtt.a800s.ui.map.TrackMap
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.time.ZoneId
import kotlin.math.roundToInt

data class TripUi(
    val trip: Trips.Trip? = null,
    val loading: Boolean = true,
    val message: String? = null,
    /** Not connected (A35); null while connected or first connecting. */
    val offline: OfflineNote? = null,
    val connecting: Boolean = false,
)

/** One trip, found by its start (Unix seconds) among the trips computed from the GPS logs. */
class TripViewModel(private val startS: Long, private val repo: TripsRepository, session: CameraSession) : ViewModel() {
    private val _ui = MutableStateFlow(TripUi())
    val ui: StateFlow<TripUi> = _ui.asStateFlow()

    init {
        viewModelScope.launch {
            session.connection.collectLatest { c ->
                if (c is ConnectionState.Connected) {
                    _ui.update { it.copy(offline = null, connecting = false, loading = true) }
                    load()
                } else {
                    // A35: the trip as last worked out, if this process has it, and why nothing loads.
                    val kept = _ui.value.trip ?: repo.cached()?.firstOrNull { it.start.epochSecond == startS }
                    _ui.update {
                        TripUi(kept, loading = false, offline = Offline.note(c), connecting = Offline.connecting(c) && kept == null)
                    }
                }
            }
        }
    }

    private suspend fun load() {
        val next = try {
            val t = repo.trips().firstOrNull { it.start.epochSecond == startS }
            TripUi(t, loading = false, message = if (t == null) tr("This trip is no longer in the camera's GPS logs") else null)
        } catch (e: CameraApiException) {
            TripUi(null, loading = false, message = tr("Couldn't read GPS logs ({0})", e.code))
        }
        _ui.value = next
    }
}

/** Trip detail (no board in the canvas): the Trips layout with this trip's map at the top. */
@Composable
fun TripScreen(vm: TripViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val t = ui.trip
    val zone = ZoneId.systemDefault()
    val map = remember(t) { t?.let(TripMaps::trip) }
    MapSheetScreen(
        title = t?.let { Format.way(it.from, it.to) } ?: tr("Trip"),
        onBack = onBack,
        mapFraction = 0.5f,
        map = { modifier, fit, attribution ->
            if (map != null && t != null) {
                TrackMap(
                    map, t.hardBrakes?.let { trn(it, "Route from {1} to {2}, {3}, {0} hard brake marked", "Route from {1} to {2}, {3}, {0} hard brakes marked", t.from, t.to, Format.km(t.distanceM)) }
                        ?: tr("Route from {0} to {1}, {2}", t.from, t.to, Format.km(t.distanceM)),
                    modifier, fitPadding = fit, attributionPadding = attribution,
                )
            }
        },
    ) {
        ui.offline?.let { OfflineCard(it, Modifier.padding(horizontal = 16.dp, vertical = 8.dp), extra = if (t != null) tr("This trip is from the last time the phone read the camera's GPS logs.") else null) }
        if (ui.connecting) ConnectingNote()
        else if (ui.loading && t == null && ui.offline == null) ConnectingNote(text = tr("Reading the camera's GPS logs…"))
        ui.message?.let { Text(it, Modifier.padding(20.dp), color = MaterialTheme.colorScheme.onSurfaceVariant) }
        if (t != null) {
            Text(
                Format.dayTime(t.start.atZone(zone).toLocalDateTime()) + " – " + Format.time(t.end, zone),
                Modifier.padding(horizontal = 20.dp), style = MaterialTheme.typography.bodyLarge,
            )
            FlowRow(
                Modifier.fillMaxWidth().padding(20.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                BigNumber(Format.km(t.distanceM), tr("Driven"))
                BigNumber(Format.minutes(t.durationS), tr("Time"))
                BigNumber(if (t.durationS > 0) "${(t.distanceM / t.durationS * 3.6).roundToInt()} km/h" else "–", tr("Average"))
                BigNumber(t.hardBrakes?.toString() ?: "–", tr("Hard brakes"))
            }
            if (t.brakePoints.isNotEmpty()) {
                SectionTitle(tr("Hard braking"))
                CardGroup {
                    t.brakePoints.forEach { p ->
                        InfoRow(
                            DttIcons.Bolt, Format.time(java.time.Instant.ofEpochSecond(p.t), zone),
                            listOfNotNull(p.speed?.let { tr("From {0} km/h", it.roundToInt()) }, Trips.formatLatLon(p.lat, p.lon)).joinToString(" · "),
                        )
                    }
                }
            }
            Text(
                listOfNotNull(
                    tr("Worked out on this phone from the camera's GPS logs. The ring marks the start, the filled dot the end."),
                    if (t.hardBrakes == null) tr("Hard brakes need the logs' speed, which this camera doesn't give in a known unit yet.") else null,
                ).joinToString(" "),
                Modifier.padding(20.dp), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}
