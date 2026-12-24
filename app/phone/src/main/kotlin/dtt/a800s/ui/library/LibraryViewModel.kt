package dtt.a800s.ui.library

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.logic.NearPlace
import dtt.a800s.camera.logic.Trips
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.data.Prefs
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trKey
import dtt.a800s.i18n.trOf
import dtt.a800s.i18n.trn
import dtt.a800s.transfer.ClipTransfers
import dtt.a800s.transfer.Destination
import dtt.a800s.transfer.TransferItem
import dtt.a800s.transfer.TransferPath
import dtt.a800s.transfer.TransferStatus
import dtt.a800s.transfer.TransferWords
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.SavedFiles
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.takeWhile
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId

enum class LibraryFilter(private val key: String, val categories: Set<ClipCategory>?) {
    ALL(trKey("All"), null),
    EVENTS(trKey("Events"), setOf(ClipCategory.EVENT, ClipCategory.PARKING)),
    NORMAL(trKey("Normal##clips"), setOf(ClipCategory.NORMAL)),
    PARKING(trKey("Parking"), setOf(ClipCategory.PARKING)),
    PHOTOS(trKey("Photos"), setOf(ClipCategory.PHOTO)),
    ;

    val label: String get() = trOf(key)

    companion object {
        fun of(c: ClipCategory?): LibraryFilter = when (c) {
            ClipCategory.EVENT, ClipCategory.PARKING -> EVENTS
            ClipCategory.NORMAL -> NORMAL
            ClipCategory.PHOTO -> PHOTOS
            else -> ALL
        }
    }
}

/**
 * Clips grouped by drive (Library board: "Today · Office → Home", "18.4 km · 41 min"), parked
 * clips by day ("Last night · Parked", "3 events"), anything else by day.
 */
object LibraryGrouping {
    data class Group(val key: String, val title: String, val meta: String, val clips: List<Clip>)

    /** The trip a clip was recorded on; thousands of clips are compared with every trip. */
    class TripFinder(trips: List<Trips.Trip>, private val zone: ZoneId) {
        private class Span(val trip: Trips.Trip) {
            val from: Instant = trip.start.minusSeconds(60)
            val to: Instant = trip.end
        }

        private val spans = trips.map(::Span)

        fun of(local: LocalDateTime): Trips.Trip? {
            val at = local.atZone(zone).toInstant()
            return spans.firstOrNull { !at.isBefore(it.from) && !at.isAfter(it.to) }?.trip
        }
    }

    fun group(clips: List<Clip>, trips: List<Trips.Trip>, zone: ZoneId, today: LocalDate): List<Group> {
        class G(val title: String, val meta: (Int) -> String) { val clips = mutableListOf<Clip>() }
        val out = linkedMapOf<String, G>()
        val finder = TripFinder(trips, zone)
        val days = HashMap<LocalDate, String>()
        for (c in clips) {
            val trip = finder.of(c.localTime)
            val day = days.getOrPut(c.localTime.toLocalDate()) { Format.day(c.localTime.toLocalDate(), today) }
            val (key, g) = when {
                trip != null -> {
                    val start = trip.start.atZone(zone).toLocalDate()
                    val meta = "${Format.km(trip.distanceM)} · ${Format.minutes(trip.durationS)}"
                    "t:${trip.start}" to { G("${Format.day(start, today)} · ${Format.way(trip.from, trip.to)}") { meta } }
                }
                c.category == ClipCategory.PARKING -> "p:$day" to { G("$day · ${tr("Parked")}") { n -> trn(n, "{0} event", "{0} events") } }
                else -> "d:$day" to { G(day) { n -> trn(n, "{0} item", "{0} items") } }
            }
            out.getOrPut(key, g).clips += c
        }
        return out.map { (k, g) -> Group(k, g.title, g.meta(g.clips.size), g.clips) }
    }
}

data class LibraryUi(
    val filter: LibraryFilter = LibraryFilter.ALL,
    val groups: List<LibraryGrouping.Group> = emptyList(),
    /** The timeline shows instead of the grid. */
    val asTimeline: Boolean = false,
    /** [groups]' clips on the time axis; empty while the grid shows. */
    val timeline: List<Timeline.Row> = emptyList(),
    /** The list is being fetched from the camera; [groups] may show the kept one meanwhile. */
    val loading: Boolean = false,
    /** The kept list is being read from the phone's storage: too short for a spinner. */
    val reading: Boolean = false,
    val selected: Set<String> = emptySet(),
    val busy: String? = null,
    val progress: Float? = null,
    val error: String? = null,
    /** Select mode (the board's Select / Done); a long press also starts it. */
    val selecting: Boolean = false,
    /** Not connected (A35): why, and the button that helps. Null while connected or first connecting. */
    val offline: OfflineNote? = null,
    /** The first connection attempt, nothing to show yet: "Connecting to the camera…". */
    val connecting: Boolean = false,
    /** [groups] come from the listing made then, while the camera is out of reach (A35). */
    val listedAt: Instant? = null,
    /** Clips and photos already saved to the phone, shown while offline: they play without the camera. */
    val saved: List<SavedFiles.Saved> = emptyList(),
    /** Only clips recorded near this place show ([PlacePickScreen]). */
    val near: PickedPlace? = null,
)

class LibraryViewModel(
    initial: ClipCategory?,
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val trips: TripsRepository?,
    private val files: DeviceFiles?,
    /** The kept list; null: only for this screen (tests). */
    cache: ClipListCache? = null,
    private val zone: () -> ZoneId = { ZoneId.systemDefault() },
    private val today: () -> LocalDate = { LocalDate.now() },
    private val clock: () -> Instant = Instant::now,
    private val savedDir: () -> File? = { files?.downloads },
    private val io: CoroutineDispatcher = Dispatchers.IO,
    /** Save, Save to gallery and Share; null: saving is not offered (tests). */
    private val transfers: ClipTransfers? = null,
    /** The clips' pictures; null: plain tiles (tests). */
    val thumbs: ThumbnailCache? = null,
    /** Remembers whether the timeline or the grid was used last. */
    private val prefs: Prefs? = null,
    /** The place picked on the map; it goes when Library closes. */
    private val picked: MutableStateFlow<PickedPlace?> = MutableStateFlow(null),
) : ViewModel() {
    private val cache = cache ?: ClipListCache()
    private val _ui = MutableStateFlow(LibraryUi(filter = LibraryFilter.of(initial), asTimeline = prefs?.libraryTimeline?.value == true))
    val ui: StateFlow<LibraryUi> = _ui.asStateFlow()
    private val _share = MutableSharedFlow<List<File>>(extraBufferCapacity = 1)
    val share: SharedFlow<List<File>> = _share.asSharedFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** A save, share or delete is done or failed, to be felt. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()
    /** The list shown, or null: none kept yet. */
    private var shown: ClipListCache.Entry? = null
    private val all: List<Clip> get() = shown?.clips.orEmpty()

    // Main thread only.
    private var refreshJob: Job? = null
    private var tripsJob: Job? = null
    private var aheadJob: Job? = null
    private var refreshing = false
    private var reading = false
    /** The whole list of this connection is in: pictures may be fetched ahead. */
    private var listed = false
    private var onScreen = false
    private var groupJob: Job? = null

    init {
        // The kept list is there in the first frame when it is in memory, whatever the connection.
        picked.value = null
        val id = cameraId()
        shown = this.cache.get(id)
        if (shown != null) {
            _ui.update { it.copy(groups = groups(it), timeline = timeline(it)) }
        } else if (id != null) {
            reading = true
            _ui.update { it.copy(reading = true) }
        }
        viewModelScope.launch {
            session.paired.map { it?.cameraId }.distinctUntilChanged().collect {
                this@LibraryViewModel.cache.load(it)
                reading = false
                show()
                regroup()
            }
        }
        viewModelScope.launch { this@LibraryViewModel.cache.entry.collect { if (show()) regroup() } }
        viewModelScope.launch {
            picked.drop(1).collect { p ->
                _ui.update { it.copy(near = p, selected = emptySet()) }
                regroup()
            }
        }
        viewModelScope.launch {
            session.connection.collect { c ->
                if (c is ConnectionState.Connected) {
                    _ui.update { it.copy(offline = null, connecting = false, saved = emptyList(), listedAt = null) }
                    tripsJob?.cancel()
                    reload()
                } else {
                    offline(c)
                }
            }
        }
    }

    private fun cameraId(): String? = session.paired.value?.cameraId

    /** Takes over the kept list as it is now; false when it is the one shown. */
    private fun show(): Boolean {
        val now = cache.get(cameraId())
        if (now === shown) return false
        shown = now
        return true
    }

    /**
     * A35: without a link nothing can load, so no spinner (except during the first attempt). The
     * kept list stays, with the files already saved to the phone.
     */
    private suspend fun offline(c: ConnectionState) {
        listOf(refreshJob, tripsJob, aheadJob).forEach { it?.cancel() }
        refreshing = false
        listed = false
        _ui.update {
            it.copy(
                offline = Offline.note(c),
                connecting = Offline.connecting(c),
                loading = false,
                listedAt = listedAt(),
            )
        }
        val saved = withContext(io) { runCatching { SavedFiles.list(savedDir()) }.getOrDefault(emptyList()) }
        if (session.connection.value !is ConnectionState.Connected) _ui.update { it.copy(saved = saved) }
    }

    private fun listedAt(): Instant? = shown?.takeIf { it.clips.isNotEmpty() && session.connection.value !is ConnectionState.Connected }?.at

    fun setFilter(f: LibraryFilter) {
        _ui.update { it.copy(filter = f, selected = emptySet()) }
        regroup()
    }

    /** The timeline or the grid; the timeline has no selection. */
    fun setTimeline(on: Boolean) {
        prefs?.setLibraryTimeline(on)
        _ui.update { u -> u.copy(asTimeline = on, selecting = false, selected = emptySet()).let { it.copy(timeline = timeline(it)) } }
    }

    /** Fetches the list again behind what is shown; another call starts over. */
    fun reload() {
        refreshJob?.cancel()
        aheadJob?.cancel()
        refreshing = true
        listed = false
        _ui.update { it.copy(loading = true, error = null) }
        refreshJob = viewModelScope.launch {
            val problem = try {
                withContext(io) { cache.refresh(repo, ::cameraId, clock) }
                null
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "clip list: ${e.message}")
                e
            }
            refreshing = false
            show()
            // Lost the link meanwhile: the offline note says so; an error code would only add noise.
            if (problem != null && session.connection.value is ConnectionState.Connected) _ui.update { it.copy(error = tr("Couldn't load clips ({0})", problem.code)) }
            regroup()
            if (problem == null) listIsIn()
        }
    }

    /**
     * After the list, so that they do not take the Wi-Fi from it: the trips (the camera's GPS logs
     * can take minutes to fetch), then the grouping by them, and the pictures not kept yet.
     */
    private fun listIsIn() {
        listed = true
        fetchAhead()
        if (trips == null || tripsJob?.isActive == true) return
        tripsJob = viewModelScope.launch {
            try {
                trips.trips()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                AppLog.w("DttLibrary", "trips: ${e.message}")
                return@launch
            }
            regroup()
        }
    }

    /** The screen is visible: pictures are fetched ahead only then. */
    fun setOnScreen(on: Boolean) {
        onScreen = on
        if (on) fetchAhead() else aheadJob?.cancel()
    }

    private fun fetchAhead() {
        val t = thumbs ?: return
        if (!onScreen || !listed || aheadJob?.isActive == true) return
        aheadJob = viewModelScope.launch {
            var failed = 0
            for (f in all.take(AHEAD).mapNotNull { it.thumbFile }) {
                failed = if (t.prefetch(f)) 0 else failed + 1
                // The camera has other trouble than one bad file.
                if (failed == 3) break
            }
        }
    }

    /** Groups what is shown by the trips known now; asking the camera for them is [listIsIn]'s. */
    private fun regroup() {
        groupJob?.cancel()
        groupJob = viewModelScope.launch {
            val list = shown
            val before = _ui.value
            val (groups, ids) = withContext(io) { groups(before, list) to list?.clips.orEmpty().mapTo(HashSet()) { it.id } }
            val timeline = withContext(io) { timeline(before, list) }
            _ui.update {
                it.copy(
                    groups = groups, loading = refreshing,
                    // Switched to the timeline meanwhile: [setTimeline] made it from the same list or an older one.
                    timeline = if (it.asTimeline == before.asTimeline) timeline else timeline(it, list),
                    reading = reading, listedAt = listedAt(),
                    // The selection stays for the clips that are still there.
                    selected = it.selected.filterTo(LinkedHashSet()) { s -> s in ids },
                )
            }
        }
    }

    private fun groups(ui: LibraryUi, list: ClipListCache.Entry? = shown): List<LibraryGrouping.Group> =
        LibraryGrouping.group(filtered(ui, list), trips?.cached().orEmpty(), zone(), today())

    private fun timeline(ui: LibraryUi, list: ClipListCache.Entry? = shown): List<Timeline.Row> =
        if (ui.asTimeline) Timeline.rows(filtered(ui, list), trips?.cached().orEmpty(), zone(), list?.at?.atZone(zone())?.toLocalDateTime()) else emptyList()

    private fun filtered(ui: LibraryUi, list: ClipListCache.Entry?): List<Clip> {
        val categories = ui.filter.categories
        val place = ui.near?.let { near(it) ?: return emptyList() }
        return list?.clips.orEmpty().filter { (categories == null || it.category in categories) && (place == null || place.has(it, zone())) }
    }

    /** Worked out once for a place and what the GPS logs say; null while that is not known (the map offers no place then). */
    private fun near(p: PickedPlace): NearPlace? {
        val known = trips?.known() ?: return null
        nearNow?.let { (at, of, near) -> if (at == p && of === known) return near }
        return NearPlace(known.runs, p.lat, p.lon, p.radiusM.toDouble(), known.lastFixS).also { nearNow = Triple(p, known, it) }
    }

    @Volatile private var nearNow: Triple<PickedPlace, TripsRepository.Known, NearPlace>? = null

    /** All clips again, wherever they were recorded. */
    fun clearPlace() { picked.value = null }

    override fun onCleared() { picked.value = null }

    fun toggle(id: String) = _ui.update { u -> u.copy(selecting = true, selected = if (id in u.selected) u.selected - id else u.selected + id) }
    fun setSelecting(on: Boolean) = _ui.update { it.copy(selecting = on, selected = emptySet()) }
    fun clearSelection() = setSelecting(false)

    /**
     * Downloads the selected clips' files to the phone (or the gallery, [destination]), then
     * offers them to share when [thenShare]. On Android 14+ a save runs in the background service
     * and carries on when the user leaves the app ([dtt.a800s.transfer.TransferPolicy]).
     */
    fun download(thenShare: Boolean, destination: Destination = Destination.PHONE) {
        val t = transfers ?: return
        val chosen = all.filter { it.id in _ui.value.selected }
        val request = t.newRequest(chosen.flatMap { TransferItem.of(it, zone()) }, if (thenShare) Destination.PHONE else destination)
        if (request.items.isEmpty()) return
        if (t.path(thenShare) == TransferPath.BACKGROUND_SERVICE && t.startInBackground(request)) {
            _ui.update { it.copy(busy = TransferWords.IN_BACKGROUND, progress = 0f, selected = emptySet(), selecting = false) }
            viewModelScope.launch {
                t.status.takeWhile { s -> s == null || s.requestId < request.id || (s.requestId == request.id && s is TransferStatus.Running) }
                    .collect { s -> if (s is TransferStatus.Running && s.requestId == request.id) show(s) }
                finish(t.status.value?.takeIf { it.requestId == request.id }, thenShare = false)
            }
            return
        }
        viewModelScope.launch {
            var last: TransferStatus? = null
            try {
                t.runner.run(request).collect { s ->
                    last = s
                    if (s is TransferStatus.Running) show(s)
                }
            } finally {
                if (last !is TransferStatus.Done && last !is TransferStatus.Failed) _ui.update { it.copy(busy = null, progress = null) }
            }
            finish(last, thenShare)
        }
    }

    private fun show(s: TransferStatus.Running) = _ui.update {
        it.copy(progress = s.fraction, busy = if (s.waitingForLink || s.throttled) TransferWords.busy(s) else tr("Saving {0}", s.name))
    }

    private fun finish(s: TransferStatus?, thenShare: Boolean) {
        when (s) {
            is TransferStatus.Done -> {
                _outcomes.tryEmit(HapticEvent.Success)
                _ui.update { it.copy(busy = null, progress = null, selected = emptySet(), selecting = false) }
                if (thenShare) _share.tryEmit(s.saved.mapNotNull { it.file })
            }
            is TransferStatus.Failed -> {
                _outcomes.tryEmit(HapticEvent.Error)
                _ui.update { it.copy(busy = null, progress = null, error = tr("Download failed ({0})", s.code)) }
            }
            else -> _ui.update { it.copy(busy = null, progress = null) }
        }
    }

    /** Deletes the selection. Locked (event and marked) clips are refused by the camera unless unlocked first. */
    fun delete() {
        val ids = _ui.value.selected.toList()
        val chosen = all.filter { it.id in _ui.value.selected }
        val camera = cameraId()
        viewModelScope.launch {
            try {
                // The camera finishes this also when the screen is left meanwhile: the kept list must learn of it.
                val r = withContext(NonCancellable) {
                    repo.delete(ids = ids).also { r ->
                        val gone = r.deleted.toSet()
                        thumbs?.drop(chosen.filter { it.id in gone })
                        cache.removed(camera, gone)
                    }
                }
                show()
                _outcomes.tryEmit(if (r.failed.isEmpty()) HapticEvent.Success else HapticEvent.Warning)
                _ui.update {
                    it.copy(
                        selected = emptySet(),
                        selecting = false,
                        error = if (r.failed.isEmpty()) null else trn(r.failed.size, "{0} locked or in-use clip was kept", "{0} locked or in-use clips were kept"),
                    )
                }
                regroup()
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "delete: ${e.message}")
                _ui.update { it.copy(error = tr("Delete failed ({0})", e.code)) }
                _outcomes.tryEmit(HapticEvent.Error)
            }
        }
    }

    private companion object {
        /** Clips whose pictures are fetched ahead while the screen is open: about 4 MB. */
        const val AHEAD = 300
    }
}
