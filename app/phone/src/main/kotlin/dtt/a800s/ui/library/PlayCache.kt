package dtt.a800s.ui.library

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ClipIndex
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.FileSink
import dtt.a800s.camera.logic.ByteRanges
import dtt.a800s.camera.logic.ClipLayout
import dtt.a800s.camera.logic.ClipNames
import dtt.a800s.camera.logic.ClipPlayback
import dtt.a800s.camera.logic.Fmp4Index
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.FlowCollector
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile

/**
 * The Viewer's files to play: one clip file fetched over the camera link into the phone's cache
 * ([ClipPlayback.Source]). recorderd's fragmented clips carry no index a player can seek with, so
 * they get one on the phone. A clip played again opens at once from its copy.
 *
 * - The camera's own files play while they download ([ClipStream]), when the camera tells where
 *   their fragments lie ([CameraRepository.clipIndex]). The copy is the camera's file as it is;
 *   the index is added as the player reads it ([ClipLayout]), so 270 MB are not written twice.
 * - The low-res copy (1-2 MB), a file the camera is still recording and files without such an
 *   index are fetched whole, then written once more with a `sidx` ([Fmp4Index.seekable]).
 *
 * A file the camera is still recording is fetched again each time (its copy would be stale); a
 * fetch that stopped (link lost, screen left) goes on from its partial file while the camera's
 * file is the same (ETag). The cache keeps at most [maxBytes], oldest first.
 */
class PlayCache(
    private val repo: CameraRepository,
    private val dir: () -> File?,
    private val maxBytes: Long = 600L shl 20,
    private val io: CoroutineDispatcher = Dispatchers.IO,
) {
    sealed interface Step {
        /** Fetching; [fraction] null until the size is known. */
        data class Fetching(val fraction: Float?) : Step

        /** Ready to play: [durationS] from the file's fragments (null for a file that is not fragmented). */
        data class Ready(val file: File, val durationS: Double?) : Step

        /** Playable from [stream]. If it is not complete, the download runs as long as [prepare] is collected. */
        data class Streaming(val stream: ClipStream, val durationS: Double) : Step
    }

    /** Not a clip the phone can play (not an MP4, or no whole fragment yet). */
    class NotPlayable(message: String) : Exception(message)

    /** One clip downloads into the cache at a time; the next waits until the last has put its copy away. */
    private val streaming = Mutex()

    /**
     * Fetches [src] (unless a whole copy is cached) and emits [Step]s; [startMs] is where the
     * player will start, asked when the download begins. [growing] is the camera's listing, which may be minutes old: when the
     * camera has closed the file since, its index has an ETag. Throws the camera's
     * [CameraApiException], or [NotPlayable].
     */
    fun prepare(src: ClipPlayback.Source, growing: Boolean, startMs: () -> Long = { 0 }): Flow<Step> = flow {
        val d = dir()?.apply { mkdirs() } ?: throw NotPlayable(tr("no room on the phone"))
        val whole = File(d, src.cacheName)
        if (!growing) cached(whole)?.let { emit(it); return@flow }
        val index = if (src.lowRes) null else index(src.path)
        val open = if (index != null) index.etag == null else growing
        if (!open) {
            if (growing) cached(whole)?.let { emit(it); return@flow }
            val layout = index?.let(ClipLayout::of)
            val etag = index?.etag
            if (layout != null && etag != null) {
                streaming.withLock { stream(d, src, layout, etag, startMs()) }
                return@flow
            }
        }
        // A copy of a file still being recorded is only a prefix: kept under its own name, so the
        // whole file is fetched once the camera has closed it.
        val ready = if (open) File(d, "live-${src.cacheName}") else whole
        val part = File(d, src.cacheName + ".part")
        if (open) withContext(io) { part.delete() }
        emit(Step.Fetching(null))
        repo.download(src.path, FileSink(part), if (part.isFile) part.length() else 0).collect { p ->
            emit(Step.Fetching(p.totalBytes?.takeIf { it > 0 }?.let { (p.bytes.toFloat() / it).coerceIn(0f, 1f) }))
        }
        val ix = withContext(io) {
            try {
                Fmp4Index.seekable(part, ready)
            } catch (e: Fmp4Index.Fmp4IndexException) {
                part.delete()
                throw NotPlayable(e.message ?: tr("not an MP4"))
            } catch (e: IndexOutOfBoundsException) {
                // A clip damaged on the card. The copy must go too, or every Play of it ends here again.
                part.delete()
                throw NotPlayable(tr("the file is damaged"))
            } catch (e: IOException) {
                throw NotPlayable(e.message ?: tr("cannot read the file"))
            }
        }
        withContext(io) {
            part.delete()
            File(d, ".${part.name}.etag").delete()
            trim(d, ready)
        }
        if (ix.fragmented && ix.fragments.isEmpty()) {
            withContext(io) { ready.delete() }
            throw NotPlayable(tr("no picture recorded yet"))
        }
        emit(Step.Ready(ready, ix.durationS.takeIf { ix.fragments.isNotEmpty() }))
    }

    /** The whole copy [ready], if it is on the phone. */
    private suspend fun cached(ready: File): Step? = withContext(io) {
        if (!ready.isFile || ready.length() == 0L) return@withContext null
        ready.setLastModified(System.currentTimeMillis())
        // Only box headers are read: about one read per fragment.
        val index = runCatching { Fmp4Index.index(ready) }.getOrNull()
        if (index == null) {
            ready.delete()
            return@withContext null
        }
        ClipLayout.of(index)?.let { Step.Streaming(ClipStream.whole(it, ready), it.durationS) }
            ?: Step.Ready(ready, index.durationS.takeIf { index.fragments.isNotEmpty() })
    }

    /** Plays [src] while it downloads. The partial copy has holes, so it is not a `.part` file, which has none. */
    private suspend fun FlowCollector<Step>.stream(d: File, src: ClipPlayback.Source, layout: ClipLayout, etag: String, startMs: Long) {
        // Named as the clip's file on the camera is, also when that gets another name meanwhile.
        var ready = File(d, src.cacheName)
        var part = File(d, src.cacheName + STREAM)
        val naming = Mutex()
        val stream = withContext(io) {
            // Left by a whole fetch of the same file (a camera without the index).
            File(d, src.cacheName + ".part").let { it.delete(); File(d, ".${it.name}.etag").delete() }
            val here = StreamNotes.read(part, etag, layout.end)
            if (here == null) {
                part.delete()
                // Of a copy that is gone, or of another file: they must not be taken for the new copy's.
                StreamNotes.delete(part)
            }
            try {
                part.createNewFile()
            } catch (e: IOException) {
                throw NotPlayable(e.message ?: tr("no room on the phone"))
            }
            part.setLastModified(System.currentTimeMillis())
            trim(d, part, layout.end)
            ClipStream(layout, part, here ?: ByteRanges(), startMs)
        }
        emit(Step.Streaming(stream, layout.durationS))
        try {
            coroutineScope {
                // So that not all is lost when the system ends the app meanwhile.
                val notes = launch(io) {
                    while (true) {
                        delay(NOTES_EVERY_MS)
                        naming.withLock { StreamNotes.write(part, etag, stream) }
                    }
                }
                stream.run(repo, src.path, etag) { path ->
                    val now = moved(src, path)
                    if (now != null) withContext(io) {
                        naming.withLock {
                            val next = File(d, now.cacheName + STREAM)
                            try {
                                stream.rename(next)
                                StreamNotes.delete(part)
                                part = next
                                ready = File(d, now.cacheName)
                            } catch (e: IOException) {
                                // The old name does as well.
                                AppLog.w("DttLibrary", "play cache: ${e.message}")
                            }
                        }
                    }
                    now?.path
                }
                notes.cancel()
            }
        } finally {
            // Perhaps another file by now: the next Play asks for the index again.
            if (stream.state.value.failure != null) known = null
            withContext(NonCancellable + io) {
                StreamNotes.write(part, etag, stream)
                if (stream.complete) try {
                    stream.rename(ready)
                    StreamNotes.delete(part)
                    trim(d, ready)
                } catch (e: IOException) {
                    // It stays under the partial name with its notes: the next Play has nothing left to fetch.
                    AppLog.w("DttLibrary", "play cache: ${e.message}")
                }
            }
        }
    }

    /**
     * Where the camera has [src] now that it is no longer at [path]: a clip that is locked or
     * unlocked goes to another folder and gets another type code, but keeps its time and index.
     */
    private suspend fun moved(src: ClipPlayback.Source, path: String): ClipPlayback.Source? {
        val was = (ClipNames.parse(path.substringAfterLast('/')) as? ClipNames.Result.Valid)?.clip ?: return null
        var cursor: String? = null
        do {
            val page = repo.files(FileQuery(limit = 200, cursor = cursor))
            page.items.firstOrNull { it.localTime == was.localTime && it.index == was.index }
                ?.let { clip -> ClipPlayback.source(clip, src.side, fullQuality = true) }
                ?.takeIf { it.path != path }
                ?.let { return it }
            cursor = page.nextCursor
            // Newest first: the rest is older.
        } while (cursor != null && page.items.lastOrNull()?.localTime?.isBefore(was.localTime) != true)
        return null
    }

    /** The last clip asked for ([warm]), so that Play full quality need not wait the second or two the camera takes to read it. */
    private var known: Pair<String, ClipIndex>? = null
    private val indexing = Mutex()

    /** Asks for the index of [src], which the user may play next. Best effort. */
    suspend fun warm(src: ClipPlayback.Source) {
        val copy = dir()?.let { File(it, src.cacheName) }
        if (copy == null || withContext(io) { copy.isFile }) return
        try {
            index(src.path)
        } catch (e: CameraApiException) {
            AppLog.w("DttLibrary", "index of ${src.path}: ${e.message}")
        }
    }

    /** One at a time: a Play right after [warm] waits for its answer. */
    private suspend fun index(path: String): ClipIndex? = indexing.withLock {
        known?.takeIf { it.first == path }?.second
            // Without an ETag the camera still writes the file.
            ?: indexOf(path)?.also { if (it.etag != null) known = path to it }
    }

    /** The camera's index of the clip; its card can be busy for a moment (503). */
    private suspend fun indexOf(path: String): ClipIndex? {
        repeat(INDEX_TRIES - 1) {
            try {
                return repo.clipIndex(path)
            } catch (e: CameraApiException) {
                if (e.httpStatus != 503) throw e
                delay((e.retryAfterS ?: 1).coerceIn(1, 3) * 1_000L)
            }
        }
        return repo.clipIndex(path)
    }

    /** Deletes the oldest copies until the cache fits [maxBytes], never [keep], which will have [size]. */
    private fun trim(d: File, keep: File, size: Long = keep.length()) {
        val files = d.listFiles { f -> f.isFile && !f.name.endsWith(".part") && !f.name.startsWith(".") && f != keep }.orEmpty().sortedBy { it.lastModified() }
        var total = files.sumOf { it.length() } + size
        for (f in files) {
            if (total <= maxBytes) break
            total -= f.length()
            f.delete()
            if (f.name.endsWith(STREAM)) StreamNotes.delete(f)
        }
    }

    /**
     * What a partial copy with holes has, next to it: the camera file's ETag and the runs of bytes
     * that are here. They are written after the bytes are on the phone's storage, or a phone that
     * lost power would take zeros for video.
     */
    private object StreamNotes {
        private fun fileFor(part: File) = File(part.parentFile, ".${part.name}.ranges")

        /** The runs in [part]; null when there are none, or they are of another file. */
        fun read(part: File, etag: String, end: Long): ByteRanges? = runCatching {
            val lines = fileFor(part).takeIf { it.isFile && part.isFile }?.readLines() ?: return null
            if (lines.first() != etag) return null
            val runs = lines.drop(1).map { l -> l.split(' ').let { it[0].toLong() to it[1].toLong() } }
            ByteRanges(runs).takeIf { runs.all { (from, to) -> from in 0..to && to <= minOf(end, part.length()) } }
        }.getOrNull()

        /** Best effort: without notes the clip is fetched again from the start. */
        fun write(part: File, etag: String, stream: ClipStream) {
            val runs = stream.ranges
            if (runs.isEmpty()) return
            runCatching {
                RandomAccessFile(part, "rw").use { it.fd.sync() }
                val tmp = File(fileFor(part).path + ".tmp")
                tmp.writeText((listOf(etag) + runs.map { (from, to) -> "$from $to" }).joinToString("\n"))
                tmp.renameTo(fileFor(part))
            }
        }

        fun delete(part: File) {
            fileFor(part).delete()
        }
    }

    companion object {
        private const val STREAM = ".stream"
        private const val NOTES_EVERY_MS = 10_000L
        private const val INDEX_TRIES = 4

        /** What the Viewer says when a clip cannot be played. */
        fun message(e: Throwable): String = when (e) {
            is NotPlayable -> tr("This clip can't be played on the phone ({0})", e.message)
            is CameraApiException -> when (e.code) {
                "file_in_use" -> tr("The camera is still recording this clip. Try again in a minute.")
                "not_found" -> tr("This clip is no longer on the camera")
                ErrorCodes.PHONE_FULL -> tr("The phone's storage is full. Make some room, then play the clip again.")
                ErrorCodes.IO_ERROR -> tr("The phone can't keep a copy of the clip")
                "not_connected" -> tr("The connection to the camera dropped. Try again in a moment.")
                else -> tr("Couldn't fetch the clip ({0})", e.code)
            }
            else -> tr("Couldn't play the clip")
        }

        /** Under a clip that plays while it downloads: why nothing comes at the moment; null: it comes. */
        fun note(s: ClipStream.State): String? {
            val waiting = s.waiting
            return when {
                s.failure != null -> message(s.failure)
                waiting == null -> null
                waiting.code == ErrorCodes.PHONE_FULL || waiting.code == ErrorCodes.IO_ERROR -> message(waiting)
                waiting.code == ErrorCodes.NOT_CONNECTED -> tr("No link to the camera. What is on the phone plays; the rest comes when the camera is back.")
                else -> tr("The camera is busy. The rest of the clip comes in a moment.")
            }
        }
    }
}
