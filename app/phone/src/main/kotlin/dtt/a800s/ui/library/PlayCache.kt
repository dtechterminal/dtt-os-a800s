package dtt.a800s.ui.library

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ClipIndex
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.FileSink
import dtt.a800s.camera.logic.ByteRanges
import dtt.a800s.camera.logic.ClipLayout
import dtt.a800s.camera.logic.ClipPlayback
import dtt.a800s.camera.logic.Fmp4Index
import dtt.a800s.diag.AppLog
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
     * Fetches [src] (unless a whole copy is cached and [growing] is false) and emits [Step]s;
     * [startMs] is where the player will start. Throws the camera's [CameraApiException], or
     * [NotPlayable].
     */
    fun prepare(src: ClipPlayback.Source, growing: Boolean, startMs: Long = 0): Flow<Step> = flow {
        val d = dir()?.apply { mkdirs() } ?: throw NotPlayable("no room on the phone")
        // A copy of a file still being recorded is only a prefix: kept under its own name, so the
        // whole file is fetched once the camera has closed it.
        val ready = File(d, if (growing) "live-${src.cacheName}" else src.cacheName)
        if (ready.isFile && ready.length() > 0 && !growing) {
            // Only box headers are read: about one read per fragment.
            val cached = withContext(io) {
                ready.setLastModified(System.currentTimeMillis())
                runCatching { Fmp4Index.index(ready) }.getOrNull()
            }
            val layout = cached?.let(ClipLayout::of)
            if (layout != null) {
                emit(Step.Streaming(ClipStream.whole(layout, ready), layout.durationS))
                return@flow
            }
            if (cached != null) {
                emit(Step.Ready(ready, cached.durationS.takeIf { cached.fragments.isNotEmpty() }))
                return@flow
            }
            withContext(io) { ready.delete() }
        }
        if (!growing && !src.lowRes) {
            val index = indexOf(src.path)
            val layout = index?.let(ClipLayout::of)
            val etag = index?.etag
            if (layout != null && etag != null) {
                streaming.withLock { stream(d, ready, src, layout, etag, startMs) }
                return@flow
            }
        }
        val part = File(d, src.cacheName + ".part")
        if (growing) withContext(io) { part.delete() }
        emit(Step.Fetching(null))
        repo.download(src.path, FileSink(part), if (part.isFile) part.length() else 0).collect { p ->
            emit(Step.Fetching(p.totalBytes?.takeIf { it > 0 }?.let { (p.bytes.toFloat() / it).coerceIn(0f, 1f) }))
        }
        val ix = withContext(io) {
            try {
                Fmp4Index.seekable(part, ready)
            } catch (e: Fmp4Index.Fmp4IndexException) {
                part.delete()
                throw NotPlayable(e.message ?: "not an MP4")
            } catch (e: IndexOutOfBoundsException) {
                // A clip damaged on the card. The copy must go too, or every Play of it ends here again.
                part.delete()
                throw NotPlayable("the file is damaged")
            } catch (e: IOException) {
                throw NotPlayable(e.message ?: "cannot read the file")
            }
        }
        withContext(io) {
            part.delete()
            File(d, ".${part.name}.etag").delete()
            trim(d, ready)
        }
        if (ix.fragmented && ix.fragments.isEmpty()) {
            withContext(io) { ready.delete() }
            throw NotPlayable("no picture recorded yet")
        }
        emit(Step.Ready(ready, ix.durationS.takeIf { ix.fragments.isNotEmpty() }))
    }

    /** Plays [src] while it downloads. The partial copy has holes, so it is not a `.part` file, which has none. */
    private suspend fun FlowCollector<Step>.stream(d: File, ready: File, src: ClipPlayback.Source, layout: ClipLayout, etag: String, startMs: Long) {
        val part = File(d, src.cacheName + STREAM)
        val stream = withContext(io) {
            // Left by a whole fetch of the same file (a camera without the index).
            File(d, src.cacheName + ".part").let { it.delete(); File(d, ".${it.name}.etag").delete() }
            val here = StreamNotes.read(part, etag, layout.end)
            if (here == null) part.delete()
            try {
                part.createNewFile()
            } catch (e: IOException) {
                throw NotPlayable(e.message ?: "no room on the phone")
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
                        StreamNotes.write(part, etag, stream)
                    }
                }
                stream.run(repo, src.path, etag)
                notes.cancel()
            }
        } finally {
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
            is NotPlayable -> "This clip can't be played on the phone (${e.message})"
            is CameraApiException -> when (e.code) {
                "file_in_use" -> "The camera is still recording this clip. Try again in a minute."
                "not_found" -> "This clip is no longer on the camera"
                else -> "Couldn't fetch the clip (${e.code})"
            }
            else -> "Couldn't play the clip"
        }

        /** Under a clip that plays while it downloads: why nothing comes at the moment; null: it comes. */
        fun note(s: ClipStream.State): String? {
            val waiting = s.waiting
            return when {
                s.failure != null -> message(s.failure)
                waiting == null -> null
                waiting.code == ErrorCodes.NOT_CONNECTED -> "No link to the camera. What is on the phone plays; the rest comes when the camera is back."
                else -> "The camera is busy. The rest of the clip comes in a moment."
            }
        }
    }
}
