package dtt.a800s.ui.home

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.car.LiveBridgeProvider
import dtt.a800s.car.RearViewPolicy
import dtt.a800s.car.watched
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.i18n.tr
import dtt.a800s.live.LiveFrameSink
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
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
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.yield
import java.time.Instant

/**
 * Drives the Home picture by UI-10 ([PictureRules]): stills every 2–5 s while the picture is on
 * screen, live after a tap or 8 s of sustained view, nothing when the sheet is raised, another
 * screen is on top, the app is in the background or the screen is off.
 *
 * While Android Auto shows the camera ([carFeeds] above 0) only a tap starts live: the camera has
 * two viewer slots, and the car's next camera switch or reconnect may need the second one.
 */
class PictureController(
    private val session: CameraSession,
    private val repo: CameraRepository,
    private val scope: CoroutineScope,
    private val nowMs: () -> Long,
    /** Live views open in "A800S live" ([LiveBridgeProvider.openFeeds]). */
    private val carFeeds: Flow<Int> = LiveBridgeProvider.openFeeds,
) {
    data class Picture(
        val mode: PictureRules.Mode = PictureRules.Mode.OFF,
        val front: ByteArray? = null,
        val rear: ByteArray? = null,
        val refreshS: Int = PictureRules.DEFAULT_REFRESH_S,
        val capturedAt: Instant? = null,
        /** Why the picture is not live or not updating (heat, viewers, no rear camera). */
        val note: String? = null,
        /** The camera's current `cameras` section reports the rear camera working (A52). */
        val rearAvailable: Boolean = false,
        /**
         * A camera stream (fMP4 H.264/H.265) is the picture: it goes to the [LiveFrameSink] given
         * to [attachVideo], not to [front], which holds JPEGs only (stills, the simulated camera).
         */
        val video: Boolean = false,
    )

    private val foreground = MutableStateFlow(false)
    private val onScreen = MutableStateFlow(true)
    private val sheetRaised = MutableStateFlow(false)
    private val liveTapped = MutableStateFlow(false)
    private val liveBlockedUntil = MutableStateFlow(0L)

    private val _picture = MutableStateFlow(Picture())
    val picture: StateFlow<Picture> = _picture.asStateFlow()

    private val sinkLock = Any()
    private var sink: LiveFrameSink? = null
    /** Meta and Init of the camera stream playing now, for a sink attached after it started. */
    private val replay = mutableListOf<LiveFrame>()

    private var visibleSince: Long? = null
    @Volatile private var frontEtag: String? = null
    @Volatile private var rearEtag: String? = null

    fun setForeground(v: Boolean) { foreground.value = v }
    fun setOnScreen(v: Boolean) { onScreen.value = v }
    fun setSheetRaised(v: Boolean) { sheetRaised.value = v }
    fun setLiveTapped(v: Boolean) { liveTapped.value = v }

    /** The decoder for camera video while the Home picture's surface exists; null when it goes. */
    fun attachVideo(s: LiveFrameSink?) = synchronized(sinkLock) {
        sink = s
        if (s != null) replay.forEach(s::onFrame)
    }

    /** The phone cannot show the stream (no decoder, decoder failure): back to stills for a while. */
    fun videoFailed(message: String) = block(60_000, tr("Live view can't play on this phone ({0})", message))

    private fun toSink(f: LiveFrame) = synchronized(sinkLock) {
        when (f) {
            is LiveFrame.Meta -> { replay.clear(); replay += f }
            is LiveFrame.Init -> { replay.removeAll { it is LiveFrame.Init }; replay += f }
            else -> Unit
        }
        sink?.onFrame(f)
    }

    private fun endVideo() {
        synchronized(sinkLock) {
            replay.clear()
            sink?.stop()
        }
        _picture.update { it.copy(video = false) }
    }

    private data class Inputs(
        val foreground: Boolean,
        val onScreen: Boolean,
        val sheetRaised: Boolean,
        val connected: Boolean,
        val features: Set<Feature>,
        val heatBlocked: Boolean,
        val blockedUntil: Long,
        val tapped: Boolean,
        /** The car shows the camera: no live view without a tap. */
        val carLive: Boolean,
    )

    @OptIn(ExperimentalCoroutinesApi::class)
    fun start() {
        // A52: the rear inset follows the camera's current `cameras` section. A still kept from an
        // earlier connection or boot (a recorderd switch boot with a rear stream) is dropped on
        // every new connection and whenever the rear is not reported working; a camera without
        // stills (cardv boots) would otherwise never replace it.
        scope.launch {
            session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged().collect { connected ->
                if (connected) {
                    frontEtag = null
                    rearEtag = null
                    _picture.update { it.copy(rear = null) }
                }
            }
        }
        scope.launch {
            session.state.map { it?.cameras?.get(CameraSide.REAR)?.state == FeedState.OK }.distinctUntilChanged().collect { ok ->
                if (!ok) rearEtag = null
                _picture.update { if (ok) it.copy(rearAvailable = true) else it.copy(rearAvailable = false, rear = null) }
            }
        }
        val ui = combine(foreground, onScreen, sheetRaised, liveTapped) { f, o, s, t -> listOf(f, o, s, t) }
        val cam = combine(
            session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged(),
            session.features,
            session.state.map { PictureRules.liveBlockedByHeat(it?.thermal) }.distinctUntilChanged(),
            liveBlockedUntil,
        ) { c, feats, heat, until -> Triple(c, feats, heat) to until }
        scope.launch {
            combine(ui, cam, carFeeds.map { it > 0 }.distinctUntilChanged()) { u, (c, until), car ->
                Inputs(u[0], u[1], u[2], c.first, c.second, c.third, until, u[3], car)
            }.distinctUntilChanged().collectLatest { run(it) }
        }
    }

    private fun situation(i: Inputs): PictureRules.Situation {
        val visible = i.foreground && i.onScreen && !i.sheetRaised && i.connected
        // The car's view stops the dwell clock: once it closes, the 8 s start again.
        visibleSince = if (visible && !i.carLive) (visibleSince ?: nowMs()) else null
        return PictureRules.Situation(
            foreground = i.foreground,
            pictureOnScreen = i.onScreen,
            sheetRaised = i.sheetRaised,
            connected = i.connected,
            // Before hello has answered, assume a full build; the camera answers 501 otherwise.
            stillSupported = i.features.isEmpty() || Feature.STILL in i.features,
            liveSupported = i.features.isEmpty() || Feature.LIVE in i.features,
            liveBlocked = i.heatBlocked || nowMs() < i.blockedUntil,
            liveTapped = i.tapped,
            visibleSinceMs = visibleSince,
        )
    }

    private suspend fun run(i: Inputs) {
        val heatNote = if (i.heatBlocked) tr("Live view is off while the camera is hot") else null
        while (true) {
            // Re-read the values live() itself changes, so a refused stream falls back to stills
            // instead of retrying at once.
            val s = situation(i.copy(blockedUntil = liveBlockedUntil.value, tapped = liveTapped.value))
            when (PictureRules.mode(s, nowMs())) {
                PictureRules.Mode.OFF -> {
                    // A camera without stills (Phase 1): say how to get a picture, then go live after the dwell.
                    val next = PictureRules.nextChangeAtMs(s, nowMs())
                    val hint = if (next != null && !s.stillSupported) tr("Tap for live view") else null
                    _picture.update { it.copy(mode = PictureRules.Mode.OFF, note = heatNote ?: hint ?: it.note.takeIf { _ -> nowMs() < i.blockedUntil }) }
                    if (next == null) awaitCancellation()
                    delay((next - nowMs()).coerceAtLeast(0))
                }
                PictureRules.Mode.STILL -> {
                    _picture.update { it.copy(mode = PictureRules.Mode.STILL, note = heatNote ?: it.note.takeIf { _ -> nowMs() < i.blockedUntil }) }
                    stills(PictureRules.nextChangeAtMs(s, nowMs()))
                }
                PictureRules.Mode.LIVE -> {
                    _picture.update { it.copy(mode = PictureRules.Mode.LIVE, note = null) }
                    live()
                    yield() // let a changed input (heat, block, sheet) cancel this run first
                }
            }
        }
    }

    /** Refreshes front and rear stills until [untilMs] (the dwell running out), or forever. */
    private suspend fun stills(untilMs: Long?) {
        while (untilMs == null || nowMs() < untilMs) {
            var refresh = PictureRules.DEFAULT_REFRESH_S
            try {
                val f = repo.still(CameraSide.FRONT, StillSize.SMALL, frontEtag)
                refresh = PictureRules.refreshIntervalS(f.refreshS)
                if (f is Still.Frame) {
                    frontEtag = f.etag
                    _picture.update { it.copy(front = f.jpeg, capturedAt = f.capturedAt) }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: CameraApiException) {
                _picture.update { it.copy(note = stillProblem(e)) }
            }
            rearStill()
            _picture.update { it.copy(refreshS = refresh) }
            val wait = refresh * 1000L
            delay(if (untilMs == null) wait else minOf(wait, (untilMs - nowMs()).coerceAtLeast(0)))
        }
    }

    private suspend fun rearStill() {
        if (!_picture.value.rearAvailable) return
        try {
            when (val r = repo.still(CameraSide.REAR, StillSize.SMALL, rearEtag)) {
                is Still.Frame -> {
                    rearEtag = r.etag
                    _picture.update { if (it.rearAvailable) it.copy(rear = r.jpeg) else it }
                }
                is Still.NotModified -> Unit
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: CameraApiException) {
            if (e.code == ErrorCodes.CAMERA_UNAVAILABLE) {
                rearEtag = null
                _picture.update { it.copy(rear = null) }
            }
        }
    }

    private fun stillProblem(e: CameraApiException): String = when (e.code) {
        ErrorCodes.HEAT -> tr("The camera is too hot for pictures")
        ErrorCodes.CAMERA_UNAVAILABLE -> tr("No picture from the camera")
        ErrorCodes.NOT_SUPPORTED -> tr("This camera build has no still picture; tap for live")
        else -> tr("Picture unavailable ({0})", e.code)
    }

    /** One live stream (front). Returns to re-evaluate after the server ends it with a reconnectable code. */
    private suspend fun live() {
        var format = "jpeg"
        val end = try {
            repo.live(CameraSide.FRONT).watched(
                onHeld = { held -> _picture.update { if (held) it.copy(note = RearViewPolicy.WAITING) else it.copy(note = null) } },
            ) { f ->
                if (f is LiveFrame.Meta) format = f.format
                when {
                    format == "jpeg" -> if (f is LiveFrame.Media) _picture.update { it.copy(front = f.bytes, capturedAt = null) }
                    else -> {
                        if (f is LiveFrame.Media && !_picture.value.video) _picture.update { it.copy(video = true) }
                        toSink(f)
                    }
                }
            }
        } catch (e: CancellationException) {
            endVideo()
            throw e
        }
        endVideo()
        val code = end.code
        if (code == null || code == RearViewPolicy.STALLED) { // closed without a reason, or gone quiet: reconnect if still wanted, gently
            delay(1_000)
            return
        }
        if (!end.byCamera) {
            block(15_000, tr("Live view unavailable ({0})", code))
            return
        }
        when (val a = PictureRules.onLiveEnded(code)) {
            PictureRules.EndAction.Reconnect -> delay(250)
            PictureRules.EndAction.StillsUntilCool -> block(60_000, tr("Live view is off while the camera is hot"))
            is PictureRules.EndAction.StillsFor -> block(a.retryAfterMs, endNote(code))
        }
    }

    private fun endNote(code: String) = when (code) {
        ErrorCodes.TOO_MANY_VIEWERS -> tr("Two viewers are already watching live (Android Auto counts)")
        else -> tr("Live view stopped ({0})", code)
    }

    private fun block(ms: Long, note: String) {
        _picture.update { it.copy(note = note) }
        liveTapped.value = false
        liveBlockedUntil.value = nowMs() + ms
        scope.launch {
            delay(ms)
            if (nowMs() >= liveBlockedUntil.value) liveBlockedUntil.value = 0
        }
    }
}
