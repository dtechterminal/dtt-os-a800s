package dtt.a800s.car

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.live.LiveFrameSink
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.FlowPreview
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.timeout
import kotlinx.coroutines.flow.transformWhile
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.time.Duration.Companion.milliseconds

// UI-11: the Android Auto rear view. Live video on the car's map surface while driving, rear
// camera by default. Plain Kotlin (no Android types) so the rules run as JVM unit tests.

/** A rectangle in surface pixels: left, top, width, height. */
data class Box(val left: Int, val top: Int, val width: Int, val height: Int)

object Letterbox {
    /**
     * The largest [videoW]×[videoH] picture that fits inside [area], centred. Never stretches:
     * bars go on the long side. A zero-sized video counts as 16:9 until its Meta arrives.
     */
    fun fit(area: Box, videoW: Int, videoH: Int): Box {
        if (area.width <= 0 || area.height <= 0) return Box(area.left, area.top, 0, 0)
        val vw = if (videoW > 0 && videoH > 0) videoW else 16
        val vh = if (videoW > 0 && videoH > 0) videoH else 9
        val byWidth = area.width.toLong() * vh <= area.height.toLong() * vw
        val w = if (byWidth) area.width else (area.height.toLong() * vw / vh).toInt()
        val h = if (byWidth) (area.width.toLong() * vh / vw).toInt() else area.height
        return Box(area.left + (area.width - w) / 2, area.top + (area.height - h) / 2, w, h)
    }
}

/**
 * What the rear view does when its live stream stops while the view is still on the car screen
 * (API §7 server stop rules, UI-11). A rear-view display runs for the whole drive, so it
 * reconnects by itself: after `session_limit` (every 10 minutes), a recorder restart, a slow
 * client or a dropped link, with a short backoff. Heat waits until the camera allows live again;
 * a revoked key stops for good.
 */
object RearViewPolicy {
    sealed interface Next {
        /** Try live again after [afterMs]. [stills]: show still pictures meanwhile (API §6). */
        data class Retry(val afterMs: Long, val note: String, val stills: Boolean = false) : Next

        /** No live until the heat step drops (`PictureRules.liveBlockedByHeat` false); stills meanwhile. */
        data class WaitForCool(val note: String) : Next

        /** Nothing to retry: stays off until the view is reopened or the camera reconnects. */
        data class Stop(val note: String) : Next
    }

    const val RECONNECTING = "Reconnecting…"
    const val HOT = "Camera is hot · live view returns when it cools"
    const val PAIR_AGAIN = "Pair again on your phone"

    /** Backoff between tries that never showed a frame: 0.5, 1, 2, 4, then every 8 s. */
    private val BACKOFF_MS = longArrayOf(500, 1_000, 2_000, 4_000, 8_000)

    /** `Retry-After: 5` on `too_many_viewers` (API §7); used for other camera refusals too. */
    const val REFUSED_RETRY_MS = 5_000L

    /** A planned stop (`session_limit`, recorder restart): back almost at once. */
    const val PLANNED_RETRY_MS = 250L

    /** Pseudo code for a stream that stopped sending frames without ending (stalled link). */
    const val STALLED = "stalled"

    private val PAIRING = setOf(ErrorCodes.REVOKED, ErrorCodes.UNKNOWN_KEY, ErrorCodes.AUTH_REQUIRED, "session_expired")

    fun backoffMs(attempt: Int): Long = BACKOFF_MS[attempt.coerceIn(0, BACKOFF_MS.size - 1)]

    /**
     * [code]: the camera's stop code (a kind 4 frame, or the §2.3 error the request failed with);
     * null when the stream just closed or the link dropped. [attempt]: tries in a row that never
     * showed a frame (0 after a stream that played).
     */
    fun next(code: String?, attempt: Int): Next = when (code) {
        ErrorCodes.SESSION_LIMIT, "recorder_restart", "stream_restart" ->
            Next.Retry(if (attempt == 0) PLANNED_RETRY_MS else backoffMs(attempt), RECONNECTING)
        ErrorCodes.SLOW_CLIENT, ErrorCodes.NOT_CONNECTED, STALLED, null -> Next.Retry(backoffMs(attempt), RECONNECTING)
        ErrorCodes.HEAT -> Next.WaitForCool(HOT)
        in PAIRING -> Next.Stop(PAIR_AGAIN)
        ErrorCodes.NOT_SUPPORTED -> Next.Stop("Live view isn't available on this camera yet")
        ErrorCodes.TOO_MANY_VIEWERS -> Next.Retry(maxOf(REFUSED_RETRY_MS, backoffMs(attempt)), "Two phones are already watching live", stills = true)
        ErrorCodes.CAMERA_UNAVAILABLE -> Next.Retry(maxOf(REFUSED_RETRY_MS, backoffMs(attempt)), "No signal from this camera")
        else -> Next.Retry(maxOf(REFUSED_RETRY_MS, backoffMs(attempt)), "Live view stopped ($code) · retrying", stills = true)
    }
}

/** What the car screen shows about the rear view. */
data class RearViewStatus(
    val side: CameraSide = CameraSide.REAR,
    /** True while live frames are arriving: the video is current. Anything else covers the picture. */
    val live: Boolean = false,
    /** Why there is no live picture (or null while live). */
    val note: String? = null,
    /** A still picture (API §6) to show while live is off, or null. */
    val still: ByteArray? = null,
) {
    override fun equals(other: Any?): Boolean =
        other is RearViewStatus && side == other.side && live == other.live && note == other.note && still === other.still

    override fun hashCode(): Int = ((side.hashCode() * 31 + live.hashCode()) * 31 + (note?.hashCode() ?: 0)) * 31 + (still?.let(System::identityHashCode) ?: 0)
}

/**
 * Streams one camera to [sink] while the car view is visible, and reconnects by
 * [RearViewPolicy] without user action. One live stream at a time (API §7); it ends the moment
 * the view is not visible, so the camera's viewer slot (2 in total) is freed at once.
 */
@OptIn(ExperimentalCoroutinesApi::class, FlowPreview::class)
class RearViewFeed(
    private val session: CameraSession,
    private val repo: CameraRepository,
    private val sink: LiveFrameSink,
    /** No live frame for this long counts as a dropped link (the picture would freeze). */
    private val stallMs: Long = 3_000,
) {
    val side = MutableStateFlow(CameraSide.REAR)
    private val _status = MutableStateFlow(RearViewStatus())
    val status: StateFlow<RearViewStatus> = _status.asStateFlow()

    /** Streams lived through (tests: a reconnect after `session_limit` happened). */
    var streamsStarted = 0
        private set

    fun switchSide() {
        side.value = if (side.value == CameraSide.FRONT) CameraSide.REAR else CameraSide.FRONT
    }

    /** Runs until cancelled. [visible]: the car surface exists and the screen is started. */
    suspend fun run(visible: Flow<Boolean>) {
        val link = session.connection.map(::linkNote).distinctUntilChanged()
        combine(visible, side, link) { v, s, l -> Triple(v, s, l) }
            .distinctUntilChanged()
            .collectLatest { (v, s, l) ->
                _status.value = RearViewStatus(s, live = false, note = if (v) l else null)
                if (!v || l != null) awaitCancellation()
                loop(s)
            }
    }

    private fun linkNote(c: ConnectionState): String? = when (CarModel.linkView(c)) {
        LinkView.CONNECTED -> null
        LinkView.CONNECTING -> "Connecting to the camera…"
        LinkView.NOT_REACHABLE -> CarModel.NOT_CONNECTED
        LinkView.NOT_PAIRED -> "No camera paired · pair on your phone"
        LinkView.PAIR_AGAIN -> RearViewPolicy.PAIR_AGAIN
    }

    private fun heatBlocked() = PictureRules.liveBlockedByHeat(session.state.value?.thermal)

    private suspend fun loop(s: CameraSide) {
        var attempt = 0
        while (true) {
            if (heatBlocked()) {
                coolDown(s, RearViewPolicy.HOT)
                continue
            }
            val (code, played) = playOnce(s)
            if (played) attempt = 0
            when (val next = RearViewPolicy.next(code, attempt)) {
                is RearViewPolicy.Next.Retry -> {
                    _status.update { it.copy(live = false, note = next.note) }
                    if (next.stills) stillsFor(s, next.afterMs) else delay(next.afterMs)
                    attempt++
                }
                is RearViewPolicy.Next.WaitForCool -> coolDown(s, next.note)
                is RearViewPolicy.Next.Stop -> {
                    _status.update { it.copy(live = false, note = next.note, still = null) }
                    awaitCancellation()
                }
            }
        }
    }

    /** One live stream. Returns the stop code (null: closed or link dropped) and whether a frame was shown. */
    private suspend fun playOnce(s: CameraSide): Pair<String?, Boolean> {
        var code: String? = null
        var played = false
        streamsStarted++
        try {
            repo.live(s)
                .timeout(stallMs.milliseconds)
                .transformWhile { f -> if (f is LiveFrame.End) { code = f.code; false } else { emit(f); true } }
                .collect { f ->
                    sink.onFrame(f)
                    if (f is LiveFrame.Media && !played) {
                        played = true
                        _status.update { it.copy(live = true, note = null, still = null) }
                    }
                }
        } catch (_: TimeoutCancellationException) {
            code = RearViewPolicy.STALLED
        } catch (e: CancellationException) {
            sink.stop()
            throw e
        } catch (e: CameraApiException) {
            code = e.code
        } catch (_: Exception) {
            code = null // I/O: the link dropped
        }
        sink.stop()
        _status.update { it.copy(live = false) }
        return code to played
    }

    /** Stills until live is allowed again, at least [PictureRules.MAX_REFRESH_S] apart from the stop. */
    private suspend fun coolDown(s: CameraSide, note: String) {
        _status.update { it.copy(live = false, note = note) }
        do {
            stillsFor(s, PictureRules.MAX_REFRESH_S * 1_000L)
        } while (heatBlocked())
    }

    /** Still pictures every `Dtt-Refresh-S` (2–5 s) for [ms]. A failed still clears the picture. */
    private suspend fun stillsFor(s: CameraSide, ms: Long) {
        withTimeoutOrNull(ms) {
            var etag: String? = null
            while (true) {
                val wait = try {
                    when (val st = repo.still(s, StillSize.SMALL, etag)) {
                        is Still.Frame -> {
                            etag = st.etag
                            _status.update { it.copy(still = st.jpeg) }
                            st.refreshS
                        }
                        is Still.NotModified -> st.refreshS
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Exception) {
                    _status.update { it.copy(still = null) }
                    PictureRules.MAX_REFRESH_S
                }
                delay(PictureRules.refreshIntervalS(wait) * 1_000L)
            }
        }
    }

    companion object {
        /** "Rear · live" and the like, for the pane row. */
        fun describe(s: RearViewStatus): String {
            val where = if (s.side == CameraSide.FRONT) "Front" else "Rear"
            return when {
                s.live -> "$where camera · live"
                s.note != null && s.still != null -> "$where · ${s.note} · still pictures"
                s.note != null -> "$where · ${s.note}"
                else -> "$where camera" // starting: the card lags the video by up to a refresh, so no "starting…"
            }
        }
    }
}
