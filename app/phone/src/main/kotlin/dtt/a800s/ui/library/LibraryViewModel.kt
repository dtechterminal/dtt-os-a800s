package dtt.a800s.ui.library

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.logic.Trips
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.SavedFiles
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId

enum class LibraryFilter(val label: String, val categories: Set<ClipCategory>?) {
    ALL("All", null),
    EVENTS("Events", setOf(ClipCategory.EVENT, ClipCategory.PARKING)),
    NORMAL("Normal", setOf(ClipCategory.NORMAL)),
    PARKING("Parking", setOf(ClipCategory.PARKING)),
    PHOTOS("Photos", setOf(ClipCategory.PHOTO)),
    ;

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

    fun group(clips: List<Clip>, trips: List<Trips.Trip>, zone: ZoneId, today: LocalDate): List<Group> {
        class G(val title: String, val meta: (Int) -> String) { val clips = mutableListOf<Clip>() }
        val out = linkedMapOf<String, G>()
        for (c in clips) {
            val at = c.localTime.atZone(zone).toInstant()
            val trip = trips.firstOrNull { !at.isBefore(it.start.minusSeconds(60)) && !at.isAfter(it.end) }
            val day = Format.day(c.localTime.toLocalDate(), today)
            val (key, g) = when {
                trip != null -> {
                    val start = trip.start.atZone(zone).toLocalDate()
                    val meta = "${Format.km(trip.distanceM)} · ${Format.minutes(trip.durationS)}"
                    "t:${trip.start}" to { G("${Format.day(start, today)} · ${trip.from} → ${trip.to}") { meta } }
                }
                c.category == ClipCategory.PARKING -> "p:$day" to { G("$day · Parked") { n -> if (n == 1) "1 event" else "$n events" } }
                else -> "d:$day" to { G(day) { n -> if (n == 1) "1 item" else "$n items" } }
            }
            out.getOrPut(key, g).clips += c
        }
        return out.map { (k, g) -> Group(k, g.title, g.meta(g.clips.size), g.clips) }
    }
}

data class LibraryUi(
    val filter: LibraryFilter = LibraryFilter.ALL,
    val groups: List<LibraryGrouping.Group> = emptyList(),
    val loading: Boolean = false,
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
)

class LibraryViewModel(
    initial: ClipCategory?,
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val trips: TripsRepository?,
    private val files: DeviceFiles?,
    private val cache: ClipListCache? = null,
    private val zone: () -> ZoneId = { ZoneId.systemDefault() },
    private val today: () -> LocalDate = { LocalDate.now() },
    private val clock: () -> Instant = Instant::now,
    private val savedDir: () -> File? = { files?.downloads },
    private val io: CoroutineDispatcher = Dispatchers.IO,
) : ViewModel() {
    private val _ui = MutableStateFlow(LibraryUi(filter = LibraryFilter.of(initial)))
    val ui: StateFlow<LibraryUi> = _ui.asStateFlow()
    private val _share = MutableSharedFlow<List<File>>(extraBufferCapacity = 1)
    val share: SharedFlow<List<File>> = _share.asSharedFlow()
    private var all: List<Clip> = emptyList()
    /** When [all] was listed. */
    private var allAt: Instant? = null

    init {
        viewModelScope.launch {
            session.connection.collect { c ->
                if (c is ConnectionState.Connected) {
                    _ui.update { it.copy(offline = null, connecting = false, saved = emptyList()) }
                    reload()
                } else {
                    offline(c)
                }
            }
        }
    }

    /**
     * A35: without a link nothing can load, so no spinner (except during the first attempt). Shows
     * the last listing if this process made one, and the files already saved to the phone.
     */
    private suspend fun offline(c: ConnectionState) {
        val kept = if (all.isEmpty()) cache?.get(session.paired.value?.cameraId) else null
        if (kept != null) {
            all = kept.clips
            allAt = kept.at
        }
        _ui.update {
            it.copy(
                offline = Offline.note(c),
                connecting = Offline.connecting(c),
                loading = false,
                listedAt = allAt.takeIf { all.isNotEmpty() },
            )
        }
        if (kept != null) regroup()
        val saved = withContext(io) { runCatching { SavedFiles.list(savedDir()) }.getOrDefault(emptyList()) }
        if (session.connection.value !is ConnectionState.Connected) _ui.update { it.copy(saved = saved) }
    }

    fun setFilter(f: LibraryFilter) {
        _ui.update { it.copy(filter = f, selected = emptySet()) }
        viewModelScope.launch { regroup() }
    }

    fun reload() {
        viewModelScope.launch {
            _ui.update { it.copy(loading = true, error = null) }
            try {
                val list = mutableListOf<Clip>()
                var cursor: String? = null
                do {
                    val page = repo.files(FileQuery(limit = 200, cursor = cursor))
                    list += page.items
                    cursor = page.nextCursor
                } while (cursor != null && list.size < 2_000)
                all = list
                val at = clock()
                allAt = at
                cache?.put(session.paired.value?.cameraId, list, at)
                _ui.update { it.copy(listedAt = null) }
                regroup()
            } catch (e: CameraApiException) {
                // Lost the link meanwhile: the offline note says so; an error code would only add noise.
                val connected = session.connection.value is ConnectionState.Connected
                _ui.update { it.copy(loading = false, error = if (connected) "Couldn't load clips (${e.code})" else null) }
            }
        }
    }

    private suspend fun regroup() {
        val f = _ui.value.filter
        val shown = all.filter { f.categories == null || it.category in f.categories }
        // Offline, only trips already worked out: asking the camera's GPS logs would wait for nothing.
        val t = if (session.connection.value is ConnectionState.Connected) runCatching { trips?.trips() }.getOrNull().orEmpty()
        else trips?.cached().orEmpty()
        _ui.update { it.copy(loading = false, groups = LibraryGrouping.group(shown, t, zone(), today())) }
    }

    fun toggle(id: String) = _ui.update { u -> u.copy(selecting = true, selected = if (id in u.selected) u.selected - id else u.selected + id) }
    fun setSelecting(on: Boolean) = _ui.update { it.copy(selecting = on, selected = emptySet()) }
    fun clearSelection() = setSelecting(false)

    suspend fun thumbnail(c: Clip): ByteArray? = c.files.firstOrNull { it.thumb }?.let { f -> runCatching { repo.thumbnail(f.path) }.getOrNull() }

    /** Downloads the selected clips' files to the phone, then offers them to share when [thenShare]. */
    fun download(thenShare: Boolean) {
        val dir = files ?: return
        val chosen = all.filter { it.id in _ui.value.selected }
        viewModelScope.launch {
            val done = mutableListOf<File>()
            val total = chosen.sumOf { it.files.size }.coerceAtLeast(1)
            var n = 0
            try {
                for (c in chosen) for (f in c.files) {
                    _ui.update { it.copy(busy = "Saving ${f.name}", progress = n.toFloat() / total) }
                    val out = File(dir.downloads, f.name)
                    val resume = if (out.exists()) out.length() else 0L
                    repo.download(f.path, dir.sink(out), resume).collect { p ->
                        val frac = p.totalBytes?.let { t -> if (t > 0) p.bytes.toFloat() / t else 0f } ?: 0f
                        _ui.update { it.copy(progress = (n + frac) / total, busy = if (p.throttled) "Paused while the camera records" else it.busy) }
                    }
                    done += out
                    n++
                }
                _ui.update { it.copy(busy = null, progress = null, selected = emptySet(), selecting = false) }
                if (thenShare) _share.tryEmit(done)
            } catch (e: CameraApiException) {
                _ui.update { it.copy(busy = null, progress = null, error = "Download failed (${e.code})") }
            }
        }
    }

    /** Deletes the selection. Locked (event and marked) clips are refused by the camera unless unlocked first. */
    fun delete() {
        val ids = _ui.value.selected.toList()
        viewModelScope.launch {
            try {
                val r = repo.delete(ids = ids)
                all = all.filter { it.id !in r.deleted }
                allAt?.let { cache?.put(session.paired.value?.cameraId, all, it) }
                _ui.update {
                    it.copy(
                        selected = emptySet(),
                        selecting = false,
                        error = if (r.failed.isEmpty()) null else "${r.failed.size} locked or in-use clips were kept",
                    )
                }
                regroup()
            } catch (e: CameraApiException) {
                _ui.update { it.copy(error = "Delete failed (${e.code})") }
            }
        }
    }
}
