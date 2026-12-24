package dtt.a800s.ui.library

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.logic.NearPlace
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.map.MapArea
import dtt.a800s.ui.map.MapContent
import dtt.a800s.ui.map.MapMarker
import dtt.a800s.ui.map.MapSheetScreen
import dtt.a800s.ui.map.TrackMap
import dtt.a800s.ui.theme.Txt
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.time.ZoneId

/** A place picked on the map, and how far around it counts as near. */
@Immutable
data class PickedPlace(val lat: Double, val lon: Double, val radiusM: Int)

/** [clip] was recorded near the place. Clip names are local time in [zone]. */
fun NearPlace.has(clip: Clip, zone: ZoneId): Boolean {
    val at = clip.localTime.atZone(zone).toEpochSecond()
    val parked = clip.category == ClipCategory.PARKING || clip.reason == "parking"
    // A photo is a moment; the log has a fix a second, seldom exactly then.
    if (clip.category == ClipCategory.PHOTO) return has(at - 2, at + 2, parked)
    return has(at, at + (clip.durationS ?: 60.0).toLong(), parked)
}

data class PlacePickUi(
    /** What the GPS logs say; null while they are not read. */
    val known: TripsRepository.Known? = null,
    val place: PickedPlace? = null,
    /** Clips recorded near [place]; null while it is being counted or no place is picked. */
    val clips: Int? = null,
    /** On how many days those were. */
    val days: Int = 0,
    val radiusM: Int = PlacePickViewModel.RADII[1],
    /** The camera's GPS logs are being read (a minute or more the first time). */
    val loading: Boolean = true,
    val offline: OfflineNote? = null,
    val error: String? = null,
) {
    val hasFixes: Boolean get() = known?.runs?.isNotEmpty() == true
}

/**
 * Picks a place on a map of where the car has been and counts the clips recorded near it. [show] hands it to
 * Library through [picked]. All of it is worked out on the phone, and nothing of it is kept.
 */
class PlacePickViewModel(
    private val repo: TripsRepository,
    session: CameraSession,
    clips: ClipListCache,
    private val picked: MutableStateFlow<PickedPlace?>,
    private val zone: () -> ZoneId = { ZoneId.systemDefault() },
    private val work: CoroutineDispatcher = Dispatchers.Default,
) : ViewModel() {
    private val _ui = MutableStateFlow(
        PlacePickUi(place = picked.value, radiusM = picked.value?.radiusM ?: RADII[1], known = repo.known(), loading = repo.known() == null),
    )
    val ui: StateFlow<PlacePickUi> = _ui.asStateFlow()

    init {
        viewModelScope.launch {
            // Latest: losing the link ends a download that can no longer finish.
            session.connection.collectLatest { c ->
                if (c !is ConnectionState.Connected) {
                    val first = Offline.connecting(c) && repo.known() == null
                    _ui.update { it.copy(offline = Offline.note(c), loading = first, error = null) }
                    return@collectLatest
                }
                _ui.update { it.copy(offline = null, error = null, loading = repo.known() == null) }
                try {
                    repo.trips()
                    _ui.update { it.copy(known = repo.known(), loading = false) }
                } catch (e: CameraApiException) {
                    _ui.update { it.copy(loading = false, error = tr("Couldn't read the camera's GPS logs ({0})", e.code)) }
                }
            }
        }
        viewModelScope.launch {
            val asked = _ui.map { it.place to it.known }.distinctUntilChanged()
            combine(asked, clips.entry) { (place, known), entry -> Triple(place, known, entry?.takeIf { it.cameraId == session.paired.value?.cameraId }) }
                .collectLatest { (place, known, entry) ->
                    if (place == null || known == null) return@collectLatest
                    val (n, days) = withContext(work) {
                        val near = NearPlace(known.runs, place.lat, place.lon, place.radiusM.toDouble(), known.lastFixS)
                        val z = zone()
                        entry?.clips.orEmpty().filter { near.has(it, z) }.let { found -> found.size to found.distinctBy { it.localTime.toLocalDate() }.size }
                    }
                    _ui.update { it.copy(clips = n, days = days) }
                }
        }
    }

    /** A tap on the map; one beside a road goes to the road the car drove on. */
    fun tap(lat: Double, lon: Double, metresPerDp: Double) {
        val runs = _ui.value.takeIf { it.hasFixes }?.known?.runs ?: return
        val (la, lo) = NearPlace.snap(runs, lat, lon, metresPerDp * FINGER_DP) ?: (lat to lon)
        _ui.update { it.at(PickedPlace(la, lo, it.radiusM)) }
    }

    fun setRadius(m: Int) = _ui.update { it.copy(radiusM = m).at(it.place?.copy(radiusM = m)) }

    /** The same place again is not counted again. */
    private fun PlacePickUi.at(p: PickedPlace?) = if (p == place) this else copy(place = p, clips = null)

    /** Library shows the clips near the place. */
    fun show() { picked.value = _ui.value.place }

    companion object {
        val RADII = listOf(100, 250, 500, 1000)

        /** How far a finger is off, at most. */
        private const val FINGER_DP = 24
    }
}

/** The map of all drives to pick a place on, how far around it to look, and how many clips that finds. */
@Composable
fun PlacePickScreen(vm: PlacePickViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val haptics = rememberHaptics()
    // The place it opens with stays in view; later ones are where the finger is.
    val first = remember { vm.ui.value.place }
    val map = remember(ui.known) {
        val trips = ui.known?.trips.orEmpty()
        MapContent(
            tracks = trips.map { it.points },
            markers = NearPlace.stops(ui.known?.runs.orEmpty(), trips).map { MapMarker(it.lat, it.lon, MapMarker.Kind.START) },
            focus = first?.let { TrackGeo.Bounds(it.lat, it.lon, it.lat, it.lon).withMinSpan(it.radiusM * 5.0) },
        )
    }
    MapSheetScreen(
        title = tr("Clips near a place"),
        onBack = onBack,
        mapFraction = 0.7f,
        map = { modifier, fit, attribution ->
            TrackMap(
                map, trn(ui.known?.trips?.size ?: 0, "Map of {0} drive. Tap a place to find the clips recorded near it", "Map of {0} drives. Tap a place to find the clips recorded near it"), modifier, fitPadding = fit, attributionPadding = attribution,
                area = ui.place?.let { MapArea(it.lat, it.lon, it.radiusM.toDouble()) },
                onTap = { lat, lon, mPerDp -> if (ui.hasFixes) haptics.perform(HapticEvent.Tick); vm.tap(lat, lon, mPerDp) },
            )
        },
    ) {
        val s = MaterialTheme.colorScheme
        Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 20.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
            when {
                !ui.hasFixes && ui.offline != null -> OfflineCard(ui.offline!!, extra = tr("Your drives are read from the camera's GPS logs."))
                !ui.hasFixes && ui.loading -> {
                    Txt(tr("Reading your drives from the camera…"), style = BoardText.body, color = s.onSurfaceVariant)
                    LinearWavyProgressIndicator(Modifier.fillMaxWidth())
                }
                !ui.hasFixes -> Txt(ui.error ?: tr("The camera has no GPS positions yet."), style = BoardText.body, color = if (ui.error != null) s.error else s.onSurfaceVariant)
                else -> {
                    Txt(placeText(ui), style = BoardText.body, color = s.onSurfaceVariant)
                    Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        PlacePickViewModel.RADII.forEach { r -> FilterPill(Format.radius(r), ui.radiusM == r) { vm.setRadius(r) } }
                    }
                    val n = ui.clips ?: 0
                    BigButton(if (n > 0) trn(n, "Show {0} clip", "Show {0} clips") else tr("Show clips"), { vm.show(); onBack() }, enabled = n > 0)
                }
            }
        }
    }
}

internal fun placeText(ui: PlacePickUi): String {
    if (ui.place == null) return tr("Tap the map to pick a place. Lines are your drives, small rings are where the car stood.")
    val n = ui.clips ?: return tr("Looking…")
    val radius = Format.radius(ui.radiusM)
    if (n == 0) return tr("No clips within {0}. Try a place on a line or a ring.", radius)
    // Two counts in one sentence: each has its own plural, so one of them comes as a text.
    return trn(n, "{0} clip within {1}, on {2}.", "{0} clips within {1}, on {2}.", radius, trn(ui.days, "{0} day", "{0} days"))
}
