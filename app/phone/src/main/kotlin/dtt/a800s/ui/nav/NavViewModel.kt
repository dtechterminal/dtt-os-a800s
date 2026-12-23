package dtt.a800s.ui.nav

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Feature
import dtt.a800s.camera.logic.GeoLink
import dtt.a800s.camera.logic.NavPlace
import dtt.a800s.camera.logic.NavPlaces
import dtt.a800s.camera.nav.MapPacks
import dtt.a800s.camera.nav.MapPlace
import dtt.a800s.camera.nav.MapPlan
import dtt.a800s.camera.nav.MapRoute
import dtt.a800s.camera.nav.NavPosition
import dtt.a800s.camera.nav.NavStatus
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.i18n.tr
import dtt.a800s.nav.MapLibrary
import dtt.a800s.nav.NavText
import dtt.a800s.nav.PhoneMap
import dtt.a800s.nav.PlacesStore
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.FlowPreview
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.debounce
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.Locale
import kotlin.math.cos
import kotlin.math.hypot

/** A route worked out here, and where it started from. */
class PlannedRoute(val route: MapRoute, val from: NavPosition, val to: NavPlace)

data class NavUi(
    val offline: OfflineNote? = null,
    /** The connected camera's software has no navigation. */
    val unsupported: Boolean = false,
    /** What the camera says; null until it answered. */
    val status: NavStatus? = null,
    val maps: List<PhoneMap> = emptyList(),
    /** The phone's maps folder was read. */
    val mapsRead: Boolean = false,
    val query: String = "",
    /** Null: nothing is looked for. */
    val results: List<MapPlace>? = null,
    val dest: NavPlace? = null,
    val planning: Boolean = false,
    val planned: PlannedRoute? = null,
    /** Why there is no route to [dest]. */
    val planError: String? = null,
    val avoidTolls: Boolean = false,
    /** The route the camera drives now, if this screen sent it. */
    val driving: PlannedRoute? = null,
    val places: NavPlaces = NavPlaces(),
    val busy: Boolean = false,
    val message: String? = null,
) {
    /** The camera has the map the planned route is on. */
    val cameraHasMap: Boolean get() = planned != null && status?.packs?.any { it.id == planned.route.pack } == true
}

/**
 * Navigation: a place from the map's names, from a long press, from the saved ones or from another
 * app's `geo:` link; the route from where the camera is, worked out on this phone; and the camera
 * told to guide along it. The place stays in this phone's memory and its own places file: it is
 * not logged, and the camera gets the roads of the route only.
 */
@OptIn(FlowPreview::class)
class NavViewModel(
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val library: MapLibrary,
    private val packs: MapPacks,
    private val store: PlacesStore,
    private val work: CoroutineDispatcher = Dispatchers.Default,
    private val pollMs: Long = POLL_MS,
) : ViewModel() {
    private val _ui = MutableStateFlow(NavUi(places = store.places.value))
    val ui: StateFlow<NavUi> = _ui.asStateFlow()
    private val queries = MutableStateFlow("")
    private var planRun = 0

    init {
        viewModelScope.launch {
            library.scan()
            _ui.update { it.copy(mapsRead = true) }
        }
        viewModelScope.launch { library.state.collect { s -> _ui.update { it.copy(maps = s.maps) }; planIfDue() } }
        viewModelScope.launch { store.places.collect { p -> _ui.update { it.copy(places = p) } } }
        viewModelScope.launch { session.connection.collect { c -> _ui.update { it.copy(offline = Offline.note(c), status = if (c is ConnectionState.Connected) it.status else null) } } }
        viewModelScope.launch { session.features.collect { f -> _ui.update { it.copy(unsupported = f.isNotEmpty() && Feature.NAV !in f) } } }
        viewModelScope.launch {
            queries.debounce(250).collectLatest { q ->
                val text = q.trim()
                if (text.length < 2) {
                    _ui.update { it.copy(results = null) }
                    return@collectLatest
                }
                val now = _ui.value
                val near = now.status?.position?.let { it.lat to it.lon }
                val found = withContext(work) { find(text, now.maps, near) }
                _ui.update { if (it.query.trim() == text) it.copy(results = found) else it }
            }
        }
    }

    private fun find(text: String, maps: List<PhoneMap>, near: Pair<Double, Double>?): List<MapPlace> {
        // "64.1466, -21.9426" is a place too.
        val typed = GeoLink.parse("geo:$text")?.takeIf { it.lat != null && it.lon != null }?.let { MapPlace("position", it.lat!!, it.lon!!, coords(it.lat!!, it.lon!!), "") }
        // The map the car is on answers first.
        val order = maps.sortedBy { m -> if (near != null && m.info.contains(near.first, near.second)) 0 else 1 }
        val found = order.flatMap { m -> runCatching { packs.search(m.file, text, near, MAX_RESULTS) }.getOrDefault(emptyList()) }
        return (listOfNotNull(typed) + found).distinctBy { Triple(it.name, it.lat, it.lon) }.take(MAX_RESULTS)
    }

    /** Asks the camera while the screen shows. */
    suspend fun watch() {
        session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged().collectLatest { up ->
            if (!up) return@collectLatest
            while (true) {
                try {
                    val s = repo.navStatus()
                    _ui.update { it.copy(status = s, driving = it.driving.takeIf { s.route != null }) }
                    planIfDue()
                } catch (_: CameraApiException) {
                    // The next round asks again; the offline card speaks when the link is gone.
                }
                delay(pollMs)
            }
        }
    }

    fun setQuery(q: String) {
        val text = q.take(MAX_QUERY)
        _ui.update { it.copy(query = text) }
        queries.value = text
    }

    fun pick(p: MapPlace) = goTo(NavPlace(listOf(p.name, p.place).filter { it.isNotBlank() }.joinToString(", ").ifEmpty { coords(p.lat, p.lon) }, p.lat, p.lon))

    fun pick(p: NavPlace) = goTo(p)

    /** A long press on the map. */
    fun pin(lat: Double, lon: Double) {
        if (_ui.value.status?.route != null) return
        goTo(NavPlace(coords(lat, lon), lat, lon))
    }

    /** A place another app handed over. */
    fun open(link: GeoLink) {
        val lat = link.lat
        val lon = link.lon
        if (lat != null && lon != null) goTo(NavPlace(link.label ?: coords(lat, lon), lat, lon)) else link.query?.let(::setQuery)
    }

    private fun goTo(p: NavPlace) {
        planRun++
        _ui.update { it.copy(dest = p, planned = null, planError = null, planning = false, query = "", results = null, message = null) }
        queries.value = ""
        planIfDue()
    }

    fun clear() {
        planRun++
        _ui.update { it.copy(dest = null, planned = null, planError = null, planning = false) }
    }

    fun setAvoidTolls(on: Boolean) {
        planRun++
        _ui.update { it.copy(avoidTolls = on, planned = null, planError = null, planning = false) }
        planIfDue()
    }

    private fun planIfDue() {
        val u = _ui.value
        if (u.dest == null || u.planned != null || u.planning || u.planError != null || u.status?.position == null || !u.mapsRead || u.status.route != null) return
        viewModelScope.launch { plan() }
    }

    /** Works out the route from where the camera is now. Returns it, or null with [NavUi.planError] set. */
    private suspend fun plan(): PlannedRoute? {
        val u = _ui.value
        val dest = u.dest ?: return null
        val from = u.status?.position ?: return null
        val run = ++planRun
        val map = u.maps.firstOrNull { it.info.contains(from.lat, from.lon) && it.info.contains(dest.lat, dest.lon) }
        if (map == null) {
            val why = when {
                u.maps.isEmpty() -> tr("There is no map on this phone yet.")
                u.maps.none { it.info.contains(dest.lat, dest.lon) } -> tr("No map on this phone covers that place.")
                u.maps.none { it.info.contains(from.lat, from.lon) } -> tr("No map on this phone covers where the car is.")
                else -> tr("The car and that place are on different maps. A route stays on one map.")
            }
            _ui.update { it.copy(planError = why, planned = null, planning = false) }
            return null
        }
        _ui.update { it.copy(planning = true, planError = null) }
        // A standing car's course is noise.
        val course = from.courseDeg?.takeIf { from.speedMps >= 2.0 }
        val out = withContext(work) { runCatching { packs.plan(map.file, from.lat to from.lon, course, dest.lat to dest.lon, u.avoidTolls) } }
        if (run != planRun) return null
        val plan = out.getOrNull()
        val error = when (plan) {
            null -> tr("The map {0} could not be read.", map.info.name)
            is MapPlan.Found -> null
            MapPlan.NoRoadAtStart -> tr("There is no road on the map near the car.")
            MapPlan.NoRoadAtEnd -> tr("There is no road on the map near that place.")
            MapPlan.NoWay -> tr("The map has no way for a car from here to there.")
            MapPlan.TooFar -> tr("That is too far to work out on the phone.")
        }
        val planned = (plan as? MapPlan.Found)?.let { PlannedRoute(it.route, from, dest) }
        _ui.update { it.copy(planning = false, planned = planned, planError = error) }
        return planned
    }

    /** The camera gets the route and guides. Planned again first when the car has moved since. */
    fun start() {
        if (_ui.value.busy) return
        _ui.update { it.copy(busy = true, message = null) }
        viewModelScope.launch {
            try {
                var p = _ui.value.planned ?: return@launch
                val now = _ui.value.status?.position
                if (now != null && metres(now.lat, now.lon, p.from.lat, p.from.lon) > REPLAN_M) {
                    _ui.update { it.copy(planned = null) }
                    p = plan() ?: return@launch
                }
                val s = repo.navSetRoute(p.route.bytes)
                store.used(p.to)
                _ui.update { it.copy(status = s, driving = p) }
            } catch (e: CameraApiException) {
                _ui.update { it.copy(message = NavText.error(e)) }
            } finally {
                _ui.update { it.copy(busy = false) }
            }
        }
    }

    fun stop() {
        if (_ui.value.busy) return
        _ui.update { it.copy(busy = true, message = null) }
        viewModelScope.launch {
            try {
                val s = repo.navClearRoute()
                planRun++
                _ui.update { it.copy(status = s, driving = null, planned = null, planError = null, planning = false) }
                planIfDue()
            } catch (e: CameraApiException) {
                _ui.update { it.copy(message = NavText.error(e)) }
            } finally {
                _ui.update { it.copy(busy = false) }
            }
        }
    }

    fun save(name: String) {
        _ui.value.dest?.let { store.save(it, name) }
    }

    fun forget(p: NavPlace) = store.remove(p)

    fun clearRecent() = store.clearRecent()

    fun messageShown() = _ui.update { it.copy(message = null) }

    companion object {
        const val POLL_MS = 3000L
        private const val MAX_RESULTS = 30
        private const val MAX_QUERY = 80
        private const val REPLAN_M = 100.0

        fun coords(lat: Double, lon: Double): String = String.format(Locale.ROOT, "%.5f, %.5f", lat, lon)

        /** Good to a percent over the few hundred metres it is asked about. */
        fun metres(lat1: Double, lon1: Double, lat2: Double, lon2: Double): Double =
            hypot((lat2 - lat1) * 111_320.0, (lon2 - lon1) * 111_320.0 * cos(Math.toRadians((lat1 + lat2) / 2)))
    }
}
