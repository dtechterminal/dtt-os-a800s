package dtt.a800s.ui.library

import android.graphics.BitmapFactory
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipFile
import dtt.a800s.connection.ConnectionState
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.io.File
import java.io.IOException
import java.security.MessageDigest

/** The file whose thumbnail stands for the clip: the front's, else the rear's; null when the camera has none. */
val Clip.thumbFile: ClipFile? get() = files.firstOrNull { it.thumb }

/**
 * The camera's clip thumbnails on the phone, for Home, Library and the Viewer: decoded in memory
 * (at most [maxMemoryBytes]), as JPEG on storage (at most [maxDiskBytes], the ones used longest
 * ago go first), and only then from the camera. Kept per camera and file path.
 *
 * Whoever asks for a picture that is on its way waits for the same fetch, which goes on when one
 * of them leaves. At most [TILES_AT_ONCE] fetches run; pictures wanted ahead of time ([prefetch])
 * go one at a time and only while no tile waits. A fetch nobody waits for any more is not started.
 */
class ThumbnailCache(
    private val repo: CameraRepository,
    /** The paired camera; null: nothing is given out or kept. */
    private val cameraId: () -> String?,
    /** The camera is asked only while this is connected; a waiting tile ([await]) asks once it is. */
    private val connection: StateFlow<ConnectionState>,
    dir: File,
    private val scope: CoroutineScope,
    private val maxMemoryBytes: Long = 48L shl 20,
    maxDiskBytes: Long = 64L shl 20,
    private val io: CoroutineDispatcher = Dispatchers.IO,
    private val cpu: CoroutineDispatcher = Dispatchers.Default,
    nowMs: () -> Long = System::currentTimeMillis,
    private val decode: (ByteArray) -> ImageBitmap? = ::tilePicture,
) {
    private data class Key(val camera: String, val path: String)

    private class Fetch(val key: Key, val growing: Boolean, val era: Long) {
        /** A result, never a failure of the deferred itself: several wait for it. */
        val done = CompletableDeferred<Result<ByteArray?>>()
        var waiting = 0
        var urgent = false
        var started = false
    }

    private val disk = JpegDisk(dir, maxDiskBytes, nowMs)
    private val lock = Any()

    /** Least recently used first. */
    private val memory = LinkedHashMap<Key, ImageBitmap>(64, 0.75f, true)
    private var memoryBytes = 0L

    /** Closed files the camera has no thumbnail of. */
    private val none = HashSet<Key>()
    private val fetches = LinkedHashMap<Key, Fetch>()
    private var running = 0

    /** Counts up when the camera is forgotten: what was asked for before that is not kept. */
    private var era = 0L

    /** The picture if it is in memory: a tile draws it in its first frame. */
    fun peek(f: ClipFile): ImageBitmap? {
        val key = key(f) ?: return null
        return synchronized(lock) { memory[key] }
    }

    /** The picture at tile size, or null: none, not decodable, or not to be had now. */
    suspend fun picture(f: ClipFile, urgent: Boolean = true): ImageBitmap? {
        val key = key(f) ?: return null
        peek(f)?.let { return it }
        val asOf = synchronized(lock) { era }
        val jpeg = try {
            bytes(key, f.growing, urgent)
        } catch (e: CameraApiException) {
            AppLog.w("DttLibrary", "thumbnail: ${e.message}")
            null
        } ?: return null
        return show(key, jpeg, asOf)
    }

    /**
     * The picture for a tile on screen, however long it takes: without a link it waits for one, and
     * after a failure it asks again ([RETRY_MS], later less often). Null: the camera has none.
     */
    suspend fun await(f: ClipFile): ImageBitmap? {
        var pause = RETRY_MS
        while (true) {
            val key = key(f) ?: return null
            peek(f)?.let { return it }
            val asOf = synchronized(lock) { era }
            try {
                val jpeg = stored(key) ?: if (online()) ask(key, f.growing, urgent = true) ?: return null else null
                if (jpeg != null) return show(key, jpeg, asOf)
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "thumbnail: ${e.message}")
                val dropped = withTimeoutOrNull(pause) { connection.first { it !is ConnectionState.Connected } } != null
                pause = if (dropped) RETRY_MS else minOf(pause * 2, RETRY_MAX_MS)
            }
            connection.first { it is ConnectionState.Connected }
        }
    }

    /** Reads the picture from storage into memory; never asks the camera. */
    suspend fun warm(f: ClipFile) {
        val key = key(f) ?: return
        if (peek(f) != null) return
        val asOf = synchronized(lock) { era }
        stored(key)?.let { show(key, it, asOf) }
    }

    private suspend fun show(key: Key, jpeg: ByteArray, asOf: Long): ImageBitmap? {
        val picture = withContext(cpu) { decode(jpeg) }
        if (picture == null) {
            withContext(io) { disk.remove(key.camera, key.path) }
            return null
        }
        synchronized(lock) { if (current(key, asOf)) remember(key, picture) }
        return picture
    }

    /** The JPEG as the camera made it, or null when there is none or no camera to ask. Throws the camera's [CameraApiException]. */
    suspend fun jpeg(f: ClipFile): ByteArray? = key(f)?.let { bytes(it, f.growing, urgent = true) }

    /** Fetches the JPEG ahead of time unless it is kept already; false when that failed. */
    suspend fun prefetch(f: ClipFile): Boolean {
        val key = key(f) ?: return false
        if (peek(f) != null || withContext(io) { disk.has(key.camera, key.path) }) return true
        return try {
            bytes(key, f.growing, urgent = false)
            true
        } catch (e: CameraApiException) {
            AppLog.w("DttLibrary", "thumbnail ahead: ${e.message}")
            false
        }
    }

    /** The clips' pictures are not needed any more (deleted on the camera). */
    fun drop(clips: List<Clip>) {
        val keys = clips.flatMap { it.files }.mapNotNull(::key)
        synchronized(lock) { keys.forEach { k -> memory.remove(k)?.let { memoryBytes -= size(it) } } }
        scope.launch(io) { keys.forEach { disk.remove(it.camera, it.path) } }
    }

    /** Memory is tight: the pictures come back from storage. */
    fun trimMemory() = synchronized(lock) {
        memory.clear()
        memoryBytes = 0
    }

    /** The camera was forgotten: all its pictures go, and those on their way are not kept. */
    fun forget() {
        synchronized(lock) {
            era++
            trimMemory()
            none.clear()
            fetches.values.filter { !it.started }.forEach { it.done.complete(Result.success(null)) }
            fetches.clear()
        }
        // Renamed at once, so that they are gone even if the process ends; deleting takes longer.
        val old = disk.moveAway()
        scope.launch(io) { old?.deleteRecursively() }
    }

    /** [cameraId] is the paired camera now: other cameras' pictures go. Reads the storage. */
    fun keepOnly(cameraId: String) {
        synchronized(lock) {
            none.removeAll { it.camera != cameraId }
            memory.keys.filter { it.camera != cameraId }.forEach { k -> memory.remove(k)?.let { memoryBytes -= size(it) } }
        }
        disk.keepOnly(cameraId)
    }

    private fun key(f: ClipFile): Key? = cameraId()?.let { Key(it, f.path) }

    /** What was asked for in [asOf] may still be kept. */
    private fun current(key: Key, asOf: Long) = era == asOf && cameraId() == key.camera

    private fun online() = connection.value is ConnectionState.Connected

    private suspend fun stored(key: Key): ByteArray? = withContext(io) { disk.read(key.camera, key.path) }

    private suspend fun bytes(key: Key, growing: Boolean, urgent: Boolean): ByteArray? =
        stored(key) ?: if (online()) ask(key, growing, urgent) else null

    /** From the camera, sharing a fetch under way; null: it has none. */
    private suspend fun ask(key: Key, growing: Boolean, urgent: Boolean): ByteArray? {
        val f = synchronized(lock) {
            if (key in none) return null
            fetches.getOrPut(key) { Fetch(key, growing, era) }.also {
                it.waiting++
                if (urgent) it.urgent = true
                startNext()
            }
        }
        try {
            return f.done.await().getOrThrow()
        } finally {
            synchronized(lock) {
                f.waiting--
                if (f.waiting == 0 && !f.started && fetches[key] === f) {
                    fetches.remove(key)
                    startNext()
                }
            }
        }
    }

    /** Call with [lock] held. */
    private fun startNext() {
        while (running < TILES_AT_ONCE) {
            val f = fetches.values.firstOrNull { !it.started && it.urgent }
                ?: (if (running == 0) fetches.values.firstOrNull { !it.started } else null) ?: return
            f.started = true
            running++
            scope.launch { fetch(f) }
        }
    }

    private suspend fun fetch(f: Fetch) {
        val k = f.key
        var result: Result<ByteArray?> = Result.success(null)
        try {
            // On storage by now if an earlier fetch ended while this one was asked for.
            result = Result.success(stored(k) ?: fromCamera(f))
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            result = Result.failure(e as? CameraApiException ?: CameraApiException("io_error", e.message ?: e.javaClass.simpleName))
        } finally {
            synchronized(lock) {
                if (fetches[k] === f) fetches.remove(k)
                running--
                startNext()
            }
            f.done.complete(result)
        }
    }

    private suspend fun fromCamera(f: Fetch): ByteArray? {
        val k = f.key
        val jpeg = repo.thumbnail(k.path)
        if (jpeg == null) {
            // A file still being recorded may get its thumbnail yet.
            synchronized(lock) { if (!f.growing && current(k, f.era)) none += k }
            return null
        }
        withContext(io) { disk.write(k.camera, k.path, jpeg) { synchronized(lock) { current(k, f.era) } } }
        return jpeg.takeIf { synchronized(lock) { current(k, f.era) } }
    }

    /** Call with [lock] held. */
    private fun remember(key: Key, picture: ImageBitmap) {
        memory.put(key, picture)?.let { memoryBytes -= size(it) }
        memoryBytes += size(picture)
        val oldest = memory.entries.iterator()
        while (memoryBytes > maxMemoryBytes && oldest.hasNext()) {
            memoryBytes -= size(oldest.next().value)
            oldest.remove()
        }
    }

    private fun size(p: ImageBitmap): Long = p.width.toLong() * p.height * 4

    companion object {
        const val TILES_AT_ONCE = 3

        /** A tile whose picture failed asks again after this, then after twice as long each time. */
        const val RETRY_MS = 5_000L
        const val RETRY_MAX_MS = 60_000L

        /** Enough for a Library tile (a third of the screen's width) and Home's event pictures, px on the shorter side. */
        private const val TILE_PX = 320

        /** [jpeg] at about tile size: a camera's 640×360 as it is, larger ones halved until they are near it. */
        fun tilePicture(jpeg: ByteArray): ImageBitmap? {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size, bounds)
            var sample = 1
            while (minOf(bounds.outWidth, bounds.outHeight) / (sample * 2) >= TILE_PX) sample *= 2
            val options = BitmapFactory.Options().apply { inSampleSize = sample }
            return BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size, options)?.asImageBitmap()?.also { it.prepareToDraw() }
        }
    }
}

/**
 * JPEGs in [dir], a folder per camera, at most [maxBytes]. The names are hashes: the camera's file
 * names come from answers nobody signed. The system may clear the folder at any time.
 */
private class JpegDisk(private val dir: File, private val maxBytes: Long, private val nowMs: () -> Long) {
    /** What is there, `<camera>/<file>` to its size, used longest ago first; null: not looked yet. */
    private var index: LinkedHashMap<String, Long>? = null
    private var total = 0L

    @Synchronized
    fun has(camera: String, path: String): Boolean = name(camera, path) in open()

    @Synchronized
    fun read(camera: String, path: String): ByteArray? {
        val n = name(camera, path)
        if (open()[n] == null) return null // the look also makes it the last used
        val file = File(dir, n)
        val jpeg = try { file.readBytes() } catch (_: IOException) { ByteArray(0) }
        if (jpeg.isEmpty()) {
            remove(n)
            return null
        }
        file.setLastModified(nowMs())
        return jpeg
    }

    /** [still] is asked last: false when the camera was forgotten meanwhile. */
    @Synchronized
    fun write(camera: String, path: String, jpeg: ByteArray, still: () -> Boolean) {
        if (jpeg.isEmpty() || jpeg.size > MAX_PICTURE) return
        val ix = open()
        if (!still()) return
        val n = name(camera, path)
        val file = File(dir, n)
        val tmp = File(dir, "$n.tmp")
        try {
            file.parentFile?.mkdirs()
            tmp.writeBytes(jpeg)
            if (!tmp.renameTo(file)) throw IOException("rename")
        } catch (e: IOException) {
            tmp.delete()
            AppLog.w("DttLibrary", "thumbnail not kept: ${e.message}")
            return
        }
        file.setLastModified(nowMs())
        ix.put(n, jpeg.size.toLong())?.let { total -= it }
        total += jpeg.size
        while (total > maxBytes) {
            val oldest = ix.keys.first()
            if (oldest == n) break
            remove(oldest)
        }
    }

    @Synchronized
    fun remove(camera: String, path: String) {
        open()
        remove(name(camera, path))
    }

    private fun remove(n: String) {
        File(dir, n).delete()
        forget(n)
    }

    private fun forget(n: String) {
        index?.remove(n)?.let { total -= it }
    }

    /** Empties the store at once; the folder to delete, if there was one. */
    @Synchronized
    fun moveAway(): File? {
        index = null
        total = 0
        val old = File(dir.parentFile, "$OLD${dir.name}-${System.nanoTime()}")
        if (dir.renameTo(old)) return old
        dir.deleteRecursively()
        return null
    }

    @Synchronized
    fun keepOnly(camera: String) {
        val keep = hash(camera)
        val others = dir.listFiles { f -> f.name != keep }.orEmpty()
        if (others.isNotEmpty()) {
            others.forEach { it.deleteRecursively() }
            index = null
        }
        leftovers().forEach { it.deleteRecursively() }
    }

    private fun leftovers() = dir.parentFile?.listFiles { f -> f.name.startsWith(OLD + dir.name) }.orEmpty()

    private fun open(): LinkedHashMap<String, Long> = index ?: LinkedHashMap<String, Long>(256, 0.75f, true).also { ix ->
        total = 0
        dir.listFiles().orEmpty().flatMap { it.listFiles().orEmpty().asList() }.map { it to it.lastModified() }.sortedBy { it.second }.forEach { (f, _) ->
            if (f.name.endsWith(".tmp")) f.delete()
            else f.length().let { ix["${f.parentFile?.name}/${f.name}"] = it; total += it }
        }
        index = ix
    }

    private fun name(camera: String, path: String) = "${hash(camera)}/${hash(path)}"

    private fun hash(s: String): String =
        MessageDigest.getInstance("SHA-256").digest(s.toByteArray()).take(16).joinToString("") { "%02x".format(java.util.Locale.ROOT, it) }

    private companion object {
        /** A thumbnail is about 14 KB; anything of this size is not one. */
        const val MAX_PICTURE = 1 shl 20
        const val OLD = "old-"
    }
}

/** The clip's picture for a tile: from memory in the first frame, else as soon as it can be had while the app is on screen. */
@Composable
fun rememberThumb(thumbs: ThumbnailCache?, clip: Clip?): ImageBitmap? {
    val file = clip?.thumbFile
    var picture by remember(thumbs, file?.path) { mutableStateOf(file?.let { thumbs?.peek(it) }) }
    if (thumbs != null && file != null && picture == null) {
        val lifecycle = LocalLifecycleOwner.current.lifecycle
        // A clip that was still being recorded may have its picture once it is closed.
        LaunchedEffect(thumbs, file.path, file.growing, lifecycle) {
            lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) { if (picture == null) picture = thumbs.await(file) }
        }
    }
    return picture
}
