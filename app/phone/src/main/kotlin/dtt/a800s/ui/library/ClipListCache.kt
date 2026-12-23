package dtt.a800s.ui.library

import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipFile
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.FileQuery
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import java.io.File
import java.time.Instant
import java.time.LocalDateTime
import java.time.ZoneOffset

/**
 * The camera's clip list, kept on the phone: Library shows it at once, with or without the camera
 * (A35), while [refresh] fetches the list again behind it. One camera at a time: another camera's
 * list is never given out. With [dir] and [scope] it is also kept in app-private storage, so it is
 * there after the process has gone.
 */
class ClipListCache(
    private val dir: File? = null,
    private val scope: CoroutineScope? = null,
    private val io: CoroutineDispatcher = Dispatchers.IO,
) {
    /** [clips] newest first, as listed at [at]. */
    data class Entry(val cameraId: String, val clips: List<Clip>, val at: Instant)

    /** One listing of the camera under way. */
    private class Listing(val cameraId: String, val no: Long, val era: Long)

    private val lock = Any()
    private val _entry = MutableStateFlow<Entry?>(null)

    /** The list as known now; [get] and [load] also check whose it is. */
    val entry: StateFlow<Entry?> = _entry.asStateFlow()

    /** Counts listings and deletions, so that the newest wins. */
    private var counter = 0L

    /** The newest listing's number: an older one that still answers changes nothing. */
    private var newest = 0L
    private val _whole = MutableStateFlow(0)

    /** Whole listings (not the warm-up's first page) under way. */
    val whole: StateFlow<Int> = _whole.asStateFlow()

    /** Clips deleted by this phone and when ([counter]): a listing asked for before that may still name them. */
    private val deleted = HashMap<String, Long>()

    /** Counts up when the camera is forgotten: what was asked for before that is not kept. */
    private var era = 0L
    private var camera: String? = null
    private var unsaved = false
    private var saving = false

    /** The list of [cameraId] if it is in memory. */
    fun get(cameraId: String?): Entry? = _entry.value?.takeIf { cameraId != null && it.cameraId == cameraId }

    /** The list of [cameraId] from memory, else from storage; a damaged or older file counts as none. */
    suspend fun load(cameraId: String?): Entry? {
        get(cameraId)?.let { return it }
        val file = file() ?: return null
        if (cameraId == null) return null
        val before = synchronized(lock) { era }
        val read = withContext(io) { ClipListFile.read(file) }
        synchronized(lock) {
            if (read != null && _entry.value == null && era == before) {
                // Left by an earlier pairing: of no use any more.
                if (read.cameraId == cameraId) _entry.value = read else file.delete()
            }
        }
        return get(cameraId)
    }

    /** Keeps [clips] as the whole list. */
    fun put(cameraId: String?, clips: List<Clip>, at: Instant) {
        synchronized(lock) { _entry.value = cameraId?.let { Entry(it, clips, at) } }
        saveSoon()
    }

    /**
     * Lists the camera's clips, newest first: a small page that is there quickly, then larger ones,
     * at most [MAX_CLIPS]. Every page is in [entry] as it comes, followed by the kept clips older
     * than it; after the last page the list is what the camera has, so clips gone from the camera
     * go here too. Another call replaces this one.
     *
     * [firstPageOnly]: only the newest clips (the warm-up); does nothing while a whole listing runs.
     * Throws what [repo] throws; what is kept stays then.
     */
    suspend fun refresh(repo: CameraRepository, cameraId: () -> String?, clock: () -> Instant, firstPageOnly: Boolean = false) {
        val id = cameraId() ?: return
        load(id)
        val listing = synchronized(lock) {
            if (firstPageOnly && _whole.value > 0) return
            if (!firstPageOnly) _whole.value++
            newest = ++counter
            Listing(id, newest, era)
        }
        try {
            val fetched = LinkedHashMap<String, Clip>()
            var cursor: String? = null
            do {
                val limit = if (cursor == null) FIRST_PAGE else minOf(PAGE, MAX_CLIPS - fetched.size)
                val page = repo.files(FileQuery(limit = limit, cursor = cursor))
                page.items.forEach { fetched.putIfAbsent(it.id, it) }
                cursor = page.nextCursor
                val last = cursor == null || fetched.size >= MAX_CLIPS
                if (cameraId() != id || !publish(listing, fetched.values, last, clock())) return
            } while (!last && !firstPageOnly)
        } finally {
            if (!firstPageOnly) synchronized(lock) { _whole.value-- }
        }
    }

    /** False when [l] is not the newest listing any more, or its camera was forgotten. */
    private fun publish(l: Listing, fetched: Collection<Clip>, complete: Boolean, at: Instant): Boolean {
        synchronized(lock) {
            if (l.no != newest || l.era != era) return false
            val kept = get(l.cameraId)?.clips.orEmpty()
            _entry.value = Entry(l.cameraId, ClipLists.merge(fetched, kept, complete, MAX_CLIPS) { (deleted[it] ?: 0) > l.no }, at)
        }
        saveSoon()
        return true
    }

    /** [c] with the length known here when the camera left it out. */
    fun withKnownLength(cameraId: String?, c: Clip): Clip = ClipLists.withLength(c, get(cameraId)?.clips?.firstOrNull { it.id == c.id })

    /** The camera deleted [ids] at this phone's request. */
    fun removed(cameraId: String?, ids: Collection<String>) {
        if (ids.isEmpty()) return
        synchronized(lock) {
            counter++
            ids.forEach { deleted[it] = counter }
            val e = get(cameraId) ?: return
            val gone = ids.toSet()
            _entry.value = e.copy(clips = e.clips.filter { it.id !in gone })
        }
        saveSoon()
    }

    /** The camera was forgotten: its list goes from memory and storage, and one still on its way is not kept. */
    fun forget() = synchronized(lock) {
        era++
        _entry.value = null
        deleted.clear()
        unsaved = false
        file()?.delete()
        Unit
    }

    /** [cameraId] is the paired camera now: another one's list goes. */
    fun keepOnly(cameraId: String) = synchronized(lock) {
        val other = camera?.let { it != cameraId } == true || _entry.value?.let { it.cameraId != cameraId } == true
        camera = cameraId
        if (other) forget()
    }

    private fun file(): File? = dir?.let { File(it, FILE) }

    /** Writes the list [SAVE_AFTER_MS] from now, once for all the changes until then. */
    private fun saveSoon() {
        val file = file() ?: return
        val s = scope ?: return
        synchronized(lock) {
            unsaved = true
            if (saving) return
            saving = true
        }
        s.launch(io) {
            while (true) {
                delay(SAVE_AFTER_MS)
                val (e, asOf) = synchronized(lock) {
                    if (!unsaved) {
                        saving = false
                        return@launch
                    }
                    unsaved = false
                    _entry.value to era
                }
                if (e != null) save(file, e, asOf)
            }
        }
    }

    private fun save(file: File, e: Entry, asOf: Long) {
        val tmp = File(file.parentFile, "$FILE.tmp")
        try {
            file.parentFile?.mkdirs()
            ClipListFile.write(tmp, e)
            synchronized(lock) { if (era == asOf) tmp.renameTo(file) }
        } catch (x: java.io.IOException) {
            AppLog.w("DttLibrary", "clip list not kept: ${x.message}")
        } finally {
            tmp.delete()
        }
    }

    companion object {
        /** Small, so that the newest clips are there quickly. */
        const val FIRST_PAGE = 60

        /** The camera's largest page (API §8.2). */
        const val PAGE = 200

        /** Most clips listed: about 33 hours of driving. Older ones stay on the camera, unlisted. */
        const val MAX_CLIPS = 2_000
        const val SAVE_AFTER_MS = 1_000L
        private const val FILE = "clips.json"
    }
}

/** What a listing and the kept list make together (pure). */
internal object ClipLists {
    /** The camera's own order (API §8.2: local time, then index, then the name). */
    private val ORDER: Comparator<Clip> = compareBy<Clip> { it.localTime }.thenBy { it.index }.thenBy { it.id.substringAfterLast('/') }

    /**
     * The camera's newest clips [fetched] so far, then those of [kept] older than the last of
     * them; only [fetched] once it is [complete]. At most [max]. [deleted]: not to be listed.
     */
    fun merge(fetched: Collection<Clip>, kept: List<Clip>, complete: Boolean, max: Int, deleted: (String) -> Boolean): List<Clip> {
        val known = kept.associateBy { it.id }
        val out = fetched.mapNotNullTo(ArrayList(max)) { c -> c.takeIf { !deleted(it.id) }?.let { withLength(it, known[it.id]) } }
        if (!complete) {
            val last = fetched.lastOrNull()
            val ids = fetched.mapTo(HashSet()) { it.id }
            kept.filterTo(out) { it.id !in ids && (last == null || ORDER.compare(it, last) < 0) }
        }
        return if (out.size > max) out.subList(0, max).toList() else out
    }

    /**
     * The camera leaves a length out until it has read it from the card: the length known for the
     * very same files (path, size, time) stands.
     */
    fun withLength(c: Clip, known: Clip?): Clip {
        if (c.durationS != null || known?.durationS == null) return c
        val same = c.files.all { f -> known.files.any { it.path == f.path && it.sizeBytes == f.sizeBytes && it.modifiedAt == f.modifiedAt } }
        return if (same) c.copy(durationS = known.durationS) else c
    }
}

/** [ClipListCache.Entry] as JSON in app-private storage. */
internal object ClipListFile {
    /** Raise when the format changes: an older file is ignored, and the next listing replaces it. */
    private const val VERSION = 1

    @Serializable
    private data class Stored(val version: Int, val camera: String, val at: Long, val clips: List<StoredClip>)

    @Serializable
    private data class StoredClip(
        val id: String, val category: String, val type: String,
        /** The camera's local time, as seconds. */
        val time: Long,
        val index: Int, val durationS: Double? = null, val protected: Boolean = false, val reason: String? = null,
        val hashed: Boolean = false, val gPeak: Double? = null, val files: List<StoredFile>,
    )

    @Serializable
    private data class StoredFile(
        val camera: String, val name: String, val path: String, val size: Long, val modified: Long, val modifiedNs: Int = 0,
        val photo: Boolean = false, val growing: Boolean = false, val thumb: Boolean = false, val lowRes: String? = null,
    )

    private val json = Json { ignoreUnknownKeys = true; encodeDefaults = false }

    fun write(file: File, e: ClipListCache.Entry) = file.writeText(json.encodeToString(Stored.serializer(), stored(e)))

    /** Null when there is none, or it is damaged or of another version. */
    fun read(file: File): ClipListCache.Entry? = try {
        if (file.isFile) json.decodeFromString(Stored.serializer(), file.readText()).takeIf { it.version == VERSION }?.let(::entry) else null
    } catch (e: Exception) {
        AppLog.w("DttLibrary", "kept clip list ignored: ${e.javaClass.simpleName}")
        null
    }

    private fun stored(e: ClipListCache.Entry) = Stored(
        VERSION, e.cameraId, e.at.toEpochMilli(),
        e.clips.map { c ->
            StoredClip(
                c.id, c.category.wire, c.type, c.localTime.toEpochSecond(ZoneOffset.UTC), c.index, c.durationS, c.protected, c.reason, c.hashed, c.gPeak,
                c.files.map { f ->
                    StoredFile(
                        f.camera.wire, f.name, f.path, f.sizeBytes, f.modifiedAt.epochSecond, f.modifiedAt.nano,
                        f.kind == FileKind.PHOTO, f.growing, f.thumb, f.lowResPath,
                    )
                },
            )
        },
    )

    private fun entry(s: Stored) = ClipListCache.Entry(
        s.camera,
        s.clips.map { c ->
            Clip(
                c.id, checkNotNull(ClipCategory.fromWire(c.category)), c.type, LocalDateTime.ofEpochSecond(c.time, 0, ZoneOffset.UTC), c.index,
                c.durationS, c.protected, c.reason, c.hashed,
                c.files.map { f ->
                    ClipFile(
                        checkNotNull(CameraSide.fromWire(f.camera)), f.name, f.path, f.size, Instant.ofEpochSecond(f.modified, f.modifiedNs.toLong()),
                        if (f.photo) FileKind.PHOTO else FileKind.VIDEO, f.growing, f.thumb, f.lowRes,
                    )
                },
                c.gPeak,
            )
        },
        Instant.ofEpochMilli(s.at),
    )
}
