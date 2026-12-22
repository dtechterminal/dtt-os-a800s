package dtt.a800s.ui.library

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.FileSink
import dtt.a800s.camera.logic.ClipPlayback
import dtt.a800s.camera.logic.Fmp4Index
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.withContext
import java.io.File

/**
 * The Viewer's files to play: one clip file fetched over the camera link into the phone's cache
 * ([ClipPlayback.Source]), then made seekable ([Fmp4Index]: recorderd's fragmented clips carry
 * no index a player can seek with). The phone plays its own copy, so seeking and pausing never
 * wait for the camera, and a clip played again opens at once.
 *
 * A file the camera is still recording is fetched again each time (its copy would be stale); a
 * fetch that stopped (link lost, screen left) resumes from its partial file. The cache keeps at
 * most [maxBytes], oldest first.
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
    }

    /** Not a clip the phone can play (not an MP4, or no whole fragment yet). */
    class NotPlayable(message: String) : Exception(message)

    /**
     * Fetches [src] (unless a whole copy is cached and [growing] is false) and emits [Step]s.
     * Throws the camera's [CameraApiException], or [NotPlayable].
     */
    fun prepare(src: ClipPlayback.Source, growing: Boolean): Flow<Step> = flow {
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
            if (cached != null) {
                emit(Step.Ready(ready, cached.durationS.takeIf { cached.fragments.isNotEmpty() }))
                return@flow
            }
            withContext(io) { ready.delete() }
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
            } catch (e: java.io.IOException) {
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

    /** Deletes the oldest copies until the cache fits [maxBytes], never [keep]. */
    private fun trim(d: File, keep: File) {
        val files = d.listFiles { f -> f.isFile && !f.name.endsWith(".part") && !f.name.startsWith(".") && f != keep }.orEmpty().sortedBy { it.lastModified() }
        var total = files.sumOf { it.length() } + keep.length()
        for (f in files) {
            if (total <= maxBytes) break
            total -= f.length()
            f.delete()
        }
    }

    companion object {
        /** What the Viewer says when a clip cannot be played. */
        fun message(e: Throwable): String = when (e) {
            is NotPlayable -> "This clip can't be played on the phone (${e.message})"
            is CameraApiException -> when (e.code) {
                "file_in_use" -> "The camera is still recording this clip. Try again in a minute."
                "not_found" -> "This clip is no longer on the camera"
                "not_connected" -> "The connection to the camera dropped. Try again in a moment."
                else -> "Couldn't fetch the clip (${e.code})"
            }
            else -> "Couldn't play the clip"
        }
    }
}
