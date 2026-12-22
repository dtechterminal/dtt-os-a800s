package dtt.a800s.ui.library

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.diag.AppLog
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import java.time.Instant

/**
 * What the phone keeps of the camera's clips, so that Library shows them at once: the list and the
 * thumbnails, one of each for the app. While the app is on screen both are read into memory, and
 * once per connection the newest clips and a screenful of their pictures are fetched ahead. A start
 * without a screen (Android Auto, the connection service) fetches nothing.
 */
class LibraryStore(
    val clips: ClipListCache,
    val thumbs: ThumbnailCache,
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val trips: TripsRepository?,
    private val scope: CoroutineScope,
    private val clock: () -> Instant = Instant::now,
) {
    private val foreground = MutableStateFlow(false)

    /** The connection whose warm-up is over. */
    private val warmed = MutableStateFlow<ConnectionState?>(null)
    private val cameraId: () -> String? = { session.paired.value?.cameraId }

    fun start() {
        // One camera at a time: pairing another one ends what is kept of the last.
        scope.launch {
            var last: String? = null
            session.paired.collect { p ->
                if (p == null) return@collect
                if (last != null && last != p.cameraId) trips?.forget()
                last = p.cameraId
                clips.keepOnly(p.cameraId)
                thumbs.keepOnly(p.cameraId)
            }
        }
        // Removed on the camera (reset there, Forget all there, another phone): its clips are not this phone's any more.
        scope.launch {
            session.connection.collect { if (it is ConnectionState.Disconnected && it.needsPairing) forget() }
        }
        scope.launch {
            foreground.collectLatest { on ->
                if (!on) return@collectLatest
                clips.load(cameraId())
                newest().forEach { thumbs.warm(it) }
            }
        }
        scope.launch {
            session.connection.collectLatest { c ->
                if (c !is ConnectionState.Connected) return@collectLatest
                foreground.first { it }
                try {
                    clips.refresh(repo, cameraId, clock, firstPageOnly = true)
                } catch (e: CameraApiException) {
                    AppLog.w("DttLibrary", "newest clips: ${e.message}")
                }
                newest().forEach { thumbs.picture(it, urgent = false) }
                warmed.value = c
            }
        }
    }

    /** The app is on screen (its activity is started). */
    fun setForeground(on: Boolean) { foreground.value = on }

    /**
     * Waits until this connection's warm-up is over and no whole listing runs, for what would take
     * the Wi-Fi from them (the GPS logs). False: the link went first.
     */
    suspend fun quiet(): Boolean {
        val c = session.connection.value as? ConnectionState.Connected ?: return false
        return combine(session.connection, warmed, clips.whole) { now, w, whole ->
            if (now != c) false else if (w == c && whole == 0) true else null
        }.filterNotNull().first()
    }

    /** The camera was forgotten on this phone. */
    fun forget() {
        clips.forget()
        thumbs.forget()
        trips?.forget()
    }

    /** The pictures of Library's first screen. */
    private fun newest() = clips.get(cameraId())?.clips.orEmpty().take(FIRST_SCREEN).mapNotNull { it.thumbFile }

    companion object {
        /** Tiles on Library's first screen. */
        const val FIRST_SCREEN = 21
    }
}
