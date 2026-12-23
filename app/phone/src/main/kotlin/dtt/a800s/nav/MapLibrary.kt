package dtt.a800s.nav

import dtt.a800s.camera.nav.MapPackInfo
import dtt.a800s.camera.nav.MapPacks
import dtt.a800s.diag.AppLog
import dtt.a800s.speedcam.HttpAnswer
import dtt.a800s.speedcam.NetbusHttp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.security.MessageDigest

/** One map of the index: where its pack file is, and what it must be. */
@Serializable
data class MapIndexEntry(
    /** The pack's id, 32 hex digits: the file must say the same. */
    val id: String,
    val name: String,
    /** https only. */
    val url: String,
    val bytes: Long,
    val sha256: String,
    /** The date of the map data, seconds since 1970. */
    val data: Long? = null,
)

/** `index.json` of the maps offered for download (docs/CONTRACTS.md "The map index"). */
@Serializable
data class MapIndex(val format: String, val v: Int, val maps: List<MapIndexEntry> = emptyList())

/** A pack file on the phone. */
data class PhoneMap(val file: File, val info: MapPackInfo)

enum class MapIndexError {
    /** Nobody publishes maps there (yet): the index does not exist. */
    NONE_YET, OFFLINE, SERVER, BAD_FILE,
}

/** A download from the index in progress. */
data class MapDownload(val id: String, val bytes: Long, val total: Long)

data class MapLibraryState(
    val maps: List<PhoneMap> = emptyList(),
    /** Null: not asked yet, or [indexError] says why not. */
    val index: MapIndex? = null,
    val indexError: MapIndexError? = null,
    val checking: Boolean = false,
    val download: MapDownload? = null,
)

/** How taking a file into the library ended. */
sealed interface MapTaken {
    data class Ok(val map: PhoneMap) : MapTaken
    /** The file is no map pack, or a damaged one. */
    data object NotAMap : MapTaken
    /** Not the file the index promised. */
    data object WrongFile : MapTaken
    data object TooLarge : MapTaken
    data object NoSpace : MapTaken
    data class Failed(val why: String) : MapTaken
}

/**
 * The map packs on this phone (`files/maps/<id>.dttmap`): files the owner imports, and packs from an
 * index like the speed-camera country lists'. The project hosts no maps, so the index usually does
 * not exist, and the screen says so. A pack is taken only when dtt-core reads it as one; what is
 * downloaded must also have the index's size, SHA-256 and id. Nothing about the phone's or the car's
 * position is sent: the server learns which map was asked for.
 */
class MapLibrary(
    private val dir: File,
    private val packs: MapPacks,
    private val http: NetbusHttp,
    /** The folder of the index, with a slash at its end. */
    private val base: String,
    private val io: CoroutineDispatcher = Dispatchers.IO,
    /** Free bytes where [dir] is. */
    private val free: () -> Long = { dir.also { it.mkdirs() }.usableSpace },
) {
    private val json = Json { ignoreUnknownKeys = true }
    private val mutex = Mutex()
    private val _state = MutableStateFlow(MapLibraryState())
    val state: StateFlow<MapLibraryState> = _state.asStateFlow()

    /** Reads the folder again. Half-written files of an attempt that died go. */
    suspend fun scan() = withContext(io) {
        mutex.withLock {
            dir.listFiles().orEmpty().filter { it.name.endsWith(TMP) }.forEach { it.delete() }
            rescan()
        }
    }

    private fun rescan() {
        val maps = dir.listFiles().orEmpty().filter { it.isFile && it.name.endsWith(EXT) }.sortedBy { it.name }.mapNotNull { f ->
            // A file that is no longer a pack (a damaged disk, a newer format) is not offered.
            packs.info(f)?.takeIf { f.name == it.id + EXT }?.let { PhoneMap(f, it) }
        }
        _state.update { it.copy(maps = maps.sortedBy { m -> m.info.name.lowercase() }) }
    }

    /** Takes a file the owner picked. [open] gives its bytes; [size] is what Android says, if it says. */
    suspend fun import(size: Long?, open: () -> InputStream?): MapTaken = withContext(io) {
        mutex.withLock {
            if (size != null && size > MAX_PACK_BYTES) return@withLock MapTaken.TooLarge
            if (size != null && size + MARGIN > free()) return@withLock MapTaken.NoSpace
            dir.mkdirs()
            val tmp = File(dir, "import$TMP")
            try {
                val input = open() ?: return@withLock MapTaken.Failed("no file")
                input.use { copy(it, tmp, MAX_PACK_BYTES, null) {} }
                take(tmp, null)
            } catch (e: CancellationException) {
                throw e
            } catch (_: TooLarge) {
                MapTaken.TooLarge
            } catch (e: IOException) {
                if (free() < MARGIN) MapTaken.NoSpace else MapTaken.Failed(e.javaClass.simpleName)
            } catch (e: SecurityException) {
                MapTaken.Failed(e.javaClass.simpleName)
            } finally {
                tmp.delete()
            }
        }
    }

    /** [tmp] becomes a map of the library if it is a pack (and, from the index, the promised one). */
    private fun take(tmp: File, promised: MapIndexEntry?): MapTaken {
        val info = packs.info(tmp) ?: return MapTaken.NotAMap
        if (!ID.matches(info.id)) return MapTaken.NotAMap
        if (promised != null && info.id != promised.id) return MapTaken.WrongFile
        val to = File(dir, info.id + EXT)
        if (!tmp.renameTo(to)) {
            tmp.copyTo(to, overwrite = true)
        }
        rescan()
        return _state.value.maps.firstOrNull { it.info.id == info.id }?.let { MapTaken.Ok(it) } ?: MapTaken.NotAMap
    }

    /** Asks for the index. A 404 is the usual answer: nothing is published. */
    suspend fun loadIndex() {
        if (_state.value.checking) return
        _state.update { it.copy(checking = true) }
        val (index, error) = try {
            when (val a = withContext(io) { http.get(base + INDEX, emptyMap()) { readAll(it, MAX_INDEX_BYTES) } }) {
                is HttpAnswer.Ok -> parseIndex(a.value.decodeToString()) to null
                is HttpAnswer.Failed -> null to (if (a.status == 404) MapIndexError.NONE_YET else MapIndexError.SERVER)
                HttpAnswer.NotModified -> null to MapIndexError.SERVER
            }
        } catch (e: CancellationException) {
            _state.update { it.copy(checking = false) }
            throw e
        } catch (_: IOException) {
            null to MapIndexError.OFFLINE
        } catch (_: SerializationException) {
            null to MapIndexError.BAD_FILE
        } catch (_: IllegalArgumentException) {
            null to MapIndexError.BAD_FILE
        } catch (_: IllegalStateException) {
            null to MapIndexError.BAD_FILE
        }
        if (error != null && error != MapIndexError.NONE_YET) AppLog.w(TAG, "map index: $error")
        _state.update { it.copy(checking = false, index = index ?: it.index.takeIf { error != MapIndexError.NONE_YET }, indexError = error) }
    }

    internal fun parseIndex(text: String): MapIndex {
        val index = json.decodeFromString(MapIndex.serializer(), text)
        check(index.format == FORMAT && index.v == 1) { "index.json is not one" }
        // An entry that could not be taken anyway is left out, the rest stays usable.
        val ok = index.maps.asSequence().filter {
            ID.matches(it.id) && SHA.matches(it.sha256) && it.url.startsWith("https://") && it.url.length <= 500 && it.bytes in 1..MAX_PACK_BYTES
        }.map { it.copy(name = it.name.filter { c -> !c.isISOControl() }.trim().take(80).ifEmpty { it.id.take(8) }) }.distinctBy { it.id }.take(MAX_ENTRIES).toList()
        return index.copy(maps = ok)
    }

    /** Downloads [entry] with the phone's internet. */
    suspend fun download(entry: MapIndexEntry): MapTaken = mutex.withLock {
        if (entry.bytes + MARGIN > free()) return MapTaken.NoSpace
        dir.mkdirs()
        val tmp = File(dir, "download$TMP")
        _state.update { it.copy(download = MapDownload(entry.id, 0, entry.bytes)) }
        try {
            val sha = MessageDigest.getInstance("SHA-256")
            val answer = http.get(entry.url, emptyMap()) { input ->
                copy(input, tmp, entry.bytes, sha) { n -> _state.update { it.copy(download = MapDownload(entry.id, n, entry.bytes)) } }
            }
            when (answer) {
                is HttpAnswer.Ok -> when {
                    answer.value != entry.bytes || sha.digest().joinToString("") { "%02x".format(it) } != entry.sha256 -> MapTaken.WrongFile
                    else -> withContext(io) { take(tmp, entry) }
                }
                is HttpAnswer.Failed -> MapTaken.Failed("HTTP ${answer.status}")
                HttpAnswer.NotModified -> MapTaken.Failed("HTTP 304")
            }
        } catch (e: CancellationException) {
            throw e
        } catch (_: TooLarge) {
            MapTaken.WrongFile
        } catch (e: IOException) {
            if (free() < MARGIN) MapTaken.NoSpace else MapTaken.Failed(e.javaClass.simpleName)
        } finally {
            tmp.delete()
            _state.update { it.copy(download = null) }
        }
    }

    suspend fun remove(id: String) = withContext(io) {
        mutex.withLock {
            if (ID.matches(id)) File(dir, id + EXT).delete()
            rescan()
        }
    }

    private class TooLarge : IOException("too large")

    companion object {
        private const val TAG = "MapLibrary"
        const val INDEX = "index.json"
        const val FORMAT = "dtt-map-index"
        /** The branch such an index would be on; plain files, no API. */
        const val BRANCH = "map-data"
        const val EXT = ".dttmap"
        private const val TMP = ".tmp"
        private val ID = Regex("[0-9a-f]{32}")
        private val SHA = Regex("[0-9a-f]{64}")
        private const val MAX_INDEX_BYTES = 1L shl 20
        private const val MAX_ENTRIES = 1000
        /** What the camera takes at most with its own recorder (API §20). */
        const val MAX_PACK_BYTES = 2L shl 30
        /** Left free on the phone. */
        private const val MARGIN = 64L shl 20

        fun base(repo: String) = "https://raw.githubusercontent.com/$repo/$BRANCH/"

        private fun readAll(input: InputStream, max: Long): ByteArray {
            val out = java.io.ByteArrayOutputStream()
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n < 0) return out.toByteArray()
                if (out.size() + n > max) throw TooLarge()
                out.write(buf, 0, n)
            }
        }

        /** Copies at most [max] bytes into [to]; more is [TooLarge]. Returns how many it was. */
        private fun copy(input: InputStream, to: File, max: Long, sha: MessageDigest?, progress: (Long) -> Unit): Long {
            var total = 0L
            var told = 0L
            to.outputStream().use { out ->
                val buf = ByteArray(256 * 1024)
                while (true) {
                    val n = input.read(buf)
                    if (n < 0) break
                    total += n
                    if (total > max) throw TooLarge()
                    out.write(buf, 0, n)
                    sha?.update(buf, 0, n)
                    if (total - told >= (1L shl 20)) {
                        told = total
                        progress(total)
                    }
                }
            }
            return total
        }
    }
}
