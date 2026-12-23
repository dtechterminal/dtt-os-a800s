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
import dtt.a800s.i18n.tr
import dtt.a800s.live.LiveFrameSink
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.transformWhile
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import java.util.concurrent.atomic.AtomicLong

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
 * Where the rear view's video goes on the car's map surface (Car App Library 1.8.0, POI).
 *
 * The host always keeps a content card on the left of a `MapWithContentTemplate` (the template
 * cannot be built without one, and POI apps get no template without it), and reports the
 * **visible area** as the column to the right of that card: 376×720 of an 860×720 surface at
 * 1280×720, so a 16:9 picture is only 376×211 there.
 *
 * - Normal: the video is letterboxed into the visible area, as the host asks.
 * - Full screen: no card. A `MapWithContentTemplate` must have content, but a `MessageTemplate`
 *   with a blank message and no header draws nothing but the content card at its smallest, an
 *   empty 50 px circle in the top left corner (DHU, Android Auto 2026). The host still reports
 *   the visible area as if a card were there, so the video ignores its left and top: it spans
 *   our area from the top to the visible bottom (at 800×480 a bar of app icons covers the
 *   bottom) and up to the widest right edge the host has reported, letterboxed and centred. At
 *   1280×720 that is 772×434 at (0, 143); at 800×480, 696×392 at (14, 0). The floating buttons
 *   are the template's action strip, top right: while they show the host moves the visible
 *   top to 80, and it doesn't report when they hide, hence the top is ignored.
 */
object RearLayout {
    /**
     * Android Auto's own card geometry, measured in the DHU at 160 dpi (so px = dp): cards have a
     * 24 dp corner radius and a 2 px border, and the host leaves a 12 dp gap between the content
     * card and the visible area. The normal view's video frame uses the same gap on its other
     * sides and the same radius, so it reads as one more card.
     */
    const val GAP_DP = 12
    const val RADIUS_DP = 24

    /**
     * [inset]: the gap kept inside the visible area on the right, top and bottom in the normal
     * view (the host already leaves it on the left, beside its card). Full screen has none.
     */
    fun videoBox(fullScreen: Boolean, surfaceW: Int, surfaceH: Int, visible: Box?, widestRight: Int, videoW: Int, videoH: Int, inset: Int = 0): Box {
        val area = visible ?: Box(0, 0, surfaceW, surfaceH)
        if (!fullScreen) {
            val inner = Box(area.left, area.top + inset, (area.width - inset).coerceAtLeast(0), (area.height - 2 * inset).coerceAtLeast(0))
            return Letterbox.fit(inner, videoW, videoH)
        }
        // Our whole width, down to the visible bottom: at 800×480 Android Auto's bar of app icons
        // covers the bottom of the surface (visible area bottom 392 of 480). The top is ignored:
        // the floating buttons move it down to 80 while they show and the host doesn't report
        // when they hide, so honouring it would make the video jump.
        val right = widestRight.coerceIn(1, surfaceW)
        val bottom = (area.top + area.height).coerceIn(1, surfaceH)
        return Letterbox.fit(Box(0, 0, right, bottom), videoW, videoH)
    }
}

/**
 * The live view's Full screen switch (owner request, UI-11). One screen and one template type in
 * both modes, so toggling is a template refresh, not a new step of the host's five-step budget.
 *
 * A tap on the video (`SurfaceCallback.onClick`) leaves full screen while the floating buttons
 * show. The host hides them about 10 s after they appear (DHU) without telling the app (no
 * visible-area change), and a tap brings them back (with a `PanModeListener` set). So the toggle
 * keeps time: for [SHOWN_MS] after full screen starts, a tap reveals them or a button is pressed,
 * a tap leaves; later, a tap only reveals the buttons.
 */
class FullScreenToggle(initial: Boolean = false, private val clock: () -> Long) {
    private val _on = MutableStateFlow(initial)
    val on: StateFlow<Boolean> = _on.asStateFlow()
    private var shownAt = clock()

    fun set(on: Boolean) {
        if (on && !_on.value) shownAt = clock()
        _on.value = on
    }

    /** A floating button was pressed: the host keeps the buttons up a while longer. */
    fun onButton() {
        shownAt = clock()
    }

    /** A tap on the surface. True: refresh the template (left full screen, or show the buttons). */
    fun onSurfaceTap(): Boolean {
        if (!_on.value) return false
        val now = clock()
        if (now - shownAt >= SHOWN_MS) {
            shownAt = now
            return true
        }
        _on.value = false
        return true
    }

    companion object {
        /** A little under the host's ~10 s, so a tap on hidden buttons never leaves by surprise. */
        const val SHOWN_MS = 9_000L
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

    val RECONNECTING: String get() = tr("Reconnecting…")

    /** Over a held picture while the stream is quiet ([LiveGap]): the picture is not current. */
    val WAITING: String get() = tr("Waiting for the camera…")
    val HOT: String get() = tr("Camera is hot · live view returns when it cools")
    val PAIR_AGAIN: String get() = tr("Pair again on your phone")

    /** Backoff between tries that never showed a frame: 0.5, 1, 2, 4, then every 8 s. */
    private val BACKOFF_MS = longArrayOf(500, 1_000, 2_000, 4_000, 8_000)

    /** `Retry-After: 5` on `too_many_viewers` (API §7); used for other camera refusals too. */
    const val REFUSED_RETRY_MS = 5_000L

    /**
     * `too_many_viewers` on the first try of a view: the slot may still be the stream just closed
     * (the other camera's, after a switch), which the camera frees a moment after the socket.
     */
    const val SLOT_RETRY_MS = 500L

    /** A planned stop (`session_limit`, recorder restart): back almost at once. */
    const val PLANNED_RETRY_MS = 250L

    /** Pseudo code for a stream that stopped sending frames without ending (stalled link). */
    const val STALLED = "stalled"

    /**
     * No frame for this long ends the stream and reconnects. The camera's recorder can stall
     * for 1–2.7 s (drive of 20 Dec 2026, both cameras) and its Wi-Fi drops frames during
     * off-channel scans; a stream rides through those on the last picture ([LiveGap]) instead
     * of reconnecting. Above the camera's own 5 s "no frames" end (recorderd), so a camera that
     * really stopped ends the stream itself, with its code.
     */
    const val STALL_MS = 6_000L

    /** Quiet this long and the held picture gets the [WAITING] label. */
    const val HOLD_MS = 1_500L

    /** camweb's kind 4 code when its upstream (recorderd, RTSP) failed mid-stream. */
    const val UNAVAILABLE = "unavailable"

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
        // `unavailable`: camweb lost recorderd's stream (no frames for 5 s, a recorder restart);
        // back as soon as it is, like a stalled stream, not after the 5 s of a refusal.
        ErrorCodes.SLOW_CLIENT, ErrorCodes.NOT_CONNECTED, STALLED, UNAVAILABLE, null -> Next.Retry(backoffMs(attempt), RECONNECTING)
        ErrorCodes.HEAT -> Next.WaitForCool(HOT)
        in PAIRING -> Next.Stop(PAIR_AGAIN)
        ErrorCodes.NOT_SUPPORTED -> Next.Stop(tr("Live view isn't available on this camera yet"))
        ErrorCodes.TOO_MANY_VIEWERS -> Next.Retry(maxOf(REFUSED_RETRY_MS, backoffMs(attempt)), tr("Two viewers already watching live"), stills = true)
        ErrorCodes.CAMERA_UNAVAILABLE -> Next.Retry(maxOf(REFUSED_RETRY_MS, backoffMs(attempt)), tr("No signal from this camera"))
        else -> Next.Retry(maxOf(REFUSED_RETRY_MS, backoffMs(attempt)), tr("Live view stopped ({0}) · retrying", code), stills = true)
    }
}

/**
 * A live stream's quiet spells, counted in watchdog ticks (so tests run on virtual time). The
 * picture stays up through a gap: after [holdMs] without a frame it is marked as not current
 * ([Event.HOLD]), the next frame clears that ([Event.RESUMED]), and only [stallMs] without a
 * frame ends the stream ([Event.STALLED]). The decoder resyncs by itself on the next key frame
 * ([dtt.a800s.live.LiveCatchUp]).
 */
class LiveGap(private val holdMs: Long = RearViewPolicy.HOLD_MS, private val stallMs: Long = RearViewPolicy.STALL_MS) {
    enum class Event { NONE, HOLD, RESUMED, STALLED }

    private var quietMs = 0L
    private var holding = false

    /** One tick of [elapsedMs]; [frames]: whether any frame arrived during it. */
    fun tick(frames: Boolean, elapsedMs: Long): Event {
        if (frames) {
            quietMs = 0
            if (holding) {
                holding = false
                return Event.RESUMED
            }
            return Event.NONE
        }
        quietMs += elapsedMs
        if (quietMs >= stallMs) return Event.STALLED
        if (!holding && quietMs >= holdMs) {
            holding = true
            return Event.HOLD
        }
        return Event.NONE
    }

    companion object {
        const val TICK_MS = 250L
    }
}

/**
 * The tries of one view of one camera, from when it is asked for until it is not: the car's rear
 * view and the phone's Live count and decide alike.
 */
class LiveTries {
    private var attempt = 0
    private var first = true

    /**
     * What to do after a stream that ended with [end]. Null: a first try met a full camera, which
     * may only be the view's own old slot. Ask again after [RearViewPolicy.SLOT_RETRY_MS] and say
     * nothing yet.
     */
    fun next(end: LiveEnded): RearViewPolicy.Next? {
        val ownSlot = first && end.code == ErrorCodes.TOO_MANY_VIEWERS
        first = false
        if (ownSlot) return null
        if (end.played) attempt = 0
        return RearViewPolicy.next(end.code, attempt).also { if (it is RearViewPolicy.Next.Retry) attempt++ }
    }
}

/** How one live stream ended ([watched]). */
data class LiveEnded(
    /**
     * The camera's stop code (a kind 4 frame), the code its request failed with, or
     * [RearViewPolicy.STALLED]; null when the stream just closed or the link dropped.
     */
    val code: String?,
    /** At least one picture arrived. */
    val played: Boolean,
    /** The camera ended a running stream by [code], as against refusing it or the link failing. */
    val byCamera: Boolean = false,
)

/**
 * Collects a camera's live stream until it ends, by the [LiveGap] rules every screen shares:
 * [onHeld] true after [holdMs] without a frame (the picture is not current) and false when frames
 * come again; after [stallMs] the stream is ended. A link that dies without closing would
 * otherwise show its last picture as live until core's read timeout, 40 s later. Everything but
 * cancellation ends up in the result.
 */
suspend fun Flow<LiveFrame>.watched(
    holdMs: Long = RearViewPolicy.HOLD_MS,
    stallMs: Long = RearViewPolicy.STALL_MS,
    onHeld: (Boolean) -> Unit,
    onFrame: suspend (LiveFrame) -> Unit,
): LiveEnded = coroutineScope {
    var code: String? = null
    var byCamera = false
    var played = false
    var stalled = false
    val frames = AtomicLong(0)
    val stream = launch {
        try {
            transformWhile { f -> if (f is LiveFrame.End) { code = f.code; byCamera = true; false } else { emit(f); true } }
                .collect { f ->
                    frames.incrementAndGet()
                    if (f is LiveFrame.Media) played = true
                    onFrame(f)
                }
        } catch (e: CancellationException) {
            throw e
        } catch (e: CameraApiException) {
            code = e.code
        } catch (_: Exception) {
            code = null // I/O: the link dropped
        }
    }
    val watchdog = launch {
        val gap = LiveGap(holdMs, stallMs)
        var seen = 0L
        while (true) {
            delay(LiveGap.TICK_MS)
            val n = frames.get()
            when (gap.tick(n != seen, LiveGap.TICK_MS)) {
                LiveGap.Event.HOLD -> onHeld(true)
                LiveGap.Event.RESUMED -> onHeld(false)
                LiveGap.Event.STALLED -> {
                    stalled = true
                    stream.cancel()
                    return@launch
                }
                LiveGap.Event.NONE -> Unit
            }
            seen = n
        }
    }
    stream.join()
    watchdog.cancel()
    if (stalled) LiveEnded(RearViewPolicy.STALLED, played) else LiveEnded(code, played, byCamera)
}

/** What the car screen shows about the rear view. */
data class RearViewStatus(
    val side: CameraSide = CameraSide.REAR,
    /**
     * True while the stream plays: the video shows. Anything else covers the picture. During a
     * short gap ([LiveGap]) it stays true with [note] [RearViewPolicy.WAITING] over the held picture.
     */
    val live: Boolean = false,
    /** Why there is no live picture, or (while [live]) why the picture is held; null while current. */
    val note: String? = null,
    /** A still picture (API §6) to show while live is off, or null. */
    val still: ByteArray? = null,
) {
    /** As the screen that decodes it shows it: with a decoder [problem], frames that arrive are not a live picture. */
    fun shownBy(problem: String?): RearViewStatus = if (live && problem != null) copy(live = false, note = problem) else this

    override fun equals(other: Any?): Boolean =
        other is RearViewStatus && side == other.side && live == other.live && note == other.note && still === other.still

    override fun hashCode(): Int = ((side.hashCode() * 31 + live.hashCode()) * 31 + (note?.hashCode() ?: 0)) * 31 + (still?.let(System::identityHashCode) ?: 0)
}

/**
 * Keeps one car feed running at a time ([LiveBridgeProvider]). "A800S live" closes its pipe and
 * opens the other camera's at once, but the full app notices a closed pipe only at its next write.
 * Until then the old stream holds one of the camera's two viewer slots, and with the phone's own
 * live view in the other the new one was refused.
 */
class LatestFeed(private val joinMs: Long = JOIN_MS) {
    private var current: Job? = null

    /**
     * [feed] takes over: ends the feed before it and waits until that has let go, at most [joinMs].
     * A stream that was playing is closed by then. One that was still being opened is closed when
     * it arrives, and the repository opens no other until then.
     */
    suspend fun takeOver(feed: Job) {
        val before = synchronized(this) { current.also { current = feed } } ?: return
        before.cancel()
        withTimeoutOrNull(joinMs) { before.join() }
    }

    companion object {
        const val JOIN_MS = 1_000L
    }
}

/**
 * Streams one camera to [sink] while the car view is visible, and reconnects by
 * [RearViewPolicy] without user action. One live stream at a time (API §7); it ends the moment
 * the view is not visible, so the camera's viewer slot (2 in total) is freed at once.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class RearViewFeed(
    private val session: CameraSession,
    private val repo: CameraRepository,
    private val sink: LiveFrameSink,
    /** No live frame for this long ends the stream and reconnects ([LiveGap]). */
    private val stallMs: Long = RearViewPolicy.STALL_MS,
    /** No live frame for this long marks the held picture as not current. */
    private val holdMs: Long = RearViewPolicy.HOLD_MS,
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
        LinkView.CONNECTING -> tr("Connecting to the camera…")
        LinkView.NOT_REACHABLE -> CarModel.NOT_CONNECTED
        LinkView.NOT_PAIRED -> tr("No camera paired · pair on your phone")
        LinkView.PAIR_AGAIN -> RearViewPolicy.PAIR_AGAIN
    }

    private fun heatBlocked() = PictureRules.liveBlockedByHeat(session.state.value?.thermal)

    private suspend fun loop(s: CameraSide) {
        val tries = LiveTries()
        while (true) {
            if (heatBlocked()) {
                coolDown(s, RearViewPolicy.HOT)
                continue
            }
            when (val next = tries.next(playOnce(s))) {
                null -> delay(RearViewPolicy.SLOT_RETRY_MS)
                is RearViewPolicy.Next.Retry -> {
                    _status.update { it.copy(live = false, note = next.note) }
                    if (next.stills) stillsFor(s, next.afterMs) else delay(next.afterMs)
                }
                is RearViewPolicy.Next.WaitForCool -> coolDown(s, next.note)
                is RearViewPolicy.Next.Stop -> {
                    _status.update { it.copy(live = false, note = next.note, still = null) }
                    awaitCancellation()
                }
            }
        }
    }

    /** One live stream. Returns the stop code ([LiveEnded.code]) and whether a frame was shown. */
    private suspend fun playOnce(s: CameraSide): LiveEnded {
        streamsStarted++
        var played = false
        var waiting = false
        val end = try {
            repo.live(s).watched(
                holdMs, stallMs,
                onHeld = { held ->
                    if (held) {
                        if (played) {
                            waiting = true
                            _status.update { it.copy(note = RearViewPolicy.WAITING) }
                        }
                    } else if (waiting) {
                        waiting = false
                        _status.update { it.copy(note = null) }
                    }
                },
            ) { f ->
                sink.onFrame(f)
                if (f is LiveFrame.Media && !played) {
                    played = true
                    _status.update { it.copy(live = true, note = null, still = null) }
                }
            }
        } catch (e: CancellationException) {
            sink.stop()
            throw e
        }
        sink.stop()
        _status.update { it.copy(live = false) }
        return end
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
            val front = s.side == CameraSide.FRONT
            val where = if (front) tr("Front") else tr("Rear")
            return when {
                // A held picture during a short gap keeps the card's words: the label is on the
                // video, and a template refresh per gap would run into the host's refresh limit.
                s.live -> if (front) tr("Front camera · live") else tr("Rear camera · live")
                s.note != null && s.still != null -> tr("{0} · {1} · still pictures", where, s.note)
                s.note != null -> "$where · ${s.note}"
                else -> if (front) tr("Front camera") else tr("Rear camera") // starting: the card lags the video by up to a refresh, so no "starting…"
            }
        }
    }
}
