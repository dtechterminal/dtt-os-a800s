package dtt.a800s.ui.live

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.car.LiveEnded
import dtt.a800s.car.LiveTries
import dtt.a800s.car.RearViewPolicy
import dtt.a800s.car.watched
import dtt.a800s.connection.CameraSession
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import dtt.a800s.live.LiveFrameSink
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.camera.logic.KnownSettings
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.flow.flatMapLatest
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlin.math.roundToInt
import dtt.a800s.camera.Feature
import dtt.a800s.i18n.tr
import dtt.a800s.live.DecodeMode
import dtt.a800s.live.PhoneHeatReading
import dtt.a800s.live.PhoneLiveMode
import dtt.a800s.live.ThermalPolicy
import dtt.a800s.ui.haptics.HapticEvent

/** The stream's codec (`avc1.…`, `hvc1.…`, or `jpeg` from the simulated camera) and picture size, from its Meta. */
data class LiveVideo(val codec: String, val width: Int, val height: Int)

data class LiveUi(
    val main: CameraSide = CameraSide.FRONT,
    /** The simulated camera's latest JPEG frame (becomes the picture-in-picture still on swap). */
    val mainFrame: ByteArray? = null,
    /** Set once a stream has started; the frames themselves go to the attached [LiveFrameSink]. */
    val video: LiveVideo? = null,
    /** The other camera, frozen: one still when the stream starts (only one live stream at a time, API §7). */
    val pipFrame: ByteArray? = null,
    val streaming: Boolean = false,
    val note: String? = null,
    val mic: Boolean = true,
    /** The camera reports no rear camera (`cameras.rear.state = absent`): nothing to swap to. */
    val rearAbsent: Boolean = false,
    /** What the camera reports; null until it has said. */
    val recording: dtt.a800s.camera.RecordingState? = null,
    /** GPS speed and position, only while the camera has a fix and reports them. */
    val speedKmh: Int? = null,
    val lat: Double? = null,
    val lon: Double? = null,
    /** Not connected (A35): why the picture is black, and the button that helps. */
    val offline: OfflineNote? = null,
    /** The first connection attempt: "Connecting to the camera…" over the black picture. */
    val connecting: Boolean = false,
    /** The phone's own heat: reduced (key frames only) or paused (tap to resume). Recording is never touched. */
    val phoneHeat: PhoneLiveMode = PhoneLiveMode.NORMAL,
    /** In picture-in-picture: only the video shows, and only the main camera is fetched. */
    val inPip: Boolean = false,
    /** The camera has `moments`, so Lock clip works (A44). */
    val canLock: Boolean = false,
    /** The window is covered (Android 15+): decoding is paused, the stream keeps running. */
    val covered: Boolean = false,
)

/**
 * The full-screen live view (Live board). Streams only while started and in the foreground (UI-10).
 * Every frame (fMP4 from a camera, JPEG from the simulated one) goes to the [LiveFrameSink] the
 * screen attaches: a [dtt.a800s.live.LivePlayer] on its Surface.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class LiveViewModel(
    private val session: CameraSession,
    private val repo: CameraRepository,
    /** The phone's thermal readings ([dtt.a800s.live.PhoneHeatMonitor]); collected only while the screen is in the foreground. */
    private val phoneHeat: Flow<PhoneHeatReading> = emptyFlow(),
    /** Drops the app's caches that come back by themselves (the clip pictures). */
    private val trimCaches: () -> Unit = {},
) : ViewModel() {

    private val _ui = MutableStateFlow(LiveUi())
    val ui: StateFlow<LiveUi> = _ui.asStateFlow()
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages.asSharedFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** The camera took or refused what the user asked for, to be felt. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    private val foreground = MutableStateFlow(false)
    private val side = MutableStateFlow(CameraSide.FRONT)
    private val pip = MutableStateFlow(false)
    private val covered = MutableStateFlow(false)
    private val thermal = ThermalPolicy()
    private val heatMode = MutableStateFlow(PhoneLiveMode.NORMAL)
    private var decodeMode = DecodeMode.ALL
    private var pipStill: Job? = null
    /** The player gave up on this stream: its frames still arrive, but the picture is not live. */
    private var videoBroken = false

    // Main thread only: the screen's player, and what a player attached mid-stream (rotation
    // recreates the surface) needs first: Meta, Init (video starts at the next key frame), or
    // Meta and the last JPEG.
    @Volatile private var sink: LiveFrameSink? = null
    private val replay = mutableListOf<LiveFrame>()

    init {
        start()
        viewModelScope.launch { session.state.collect { s -> s?.recording?.audio?.let { a -> _ui.update { it.copy(mic = a) } } } }
        viewModelScope.launch {
            session.state.map { s ->
                val g = s?.gps?.takeIf { it.fix == dtt.a800s.camera.GpsFix.FIX_2D || it.fix == dtt.a800s.camera.GpsFix.FIX_3D }
                Readout(s?.recording?.state, g?.speedMps?.let { (it * 3.6).roundToInt() }, g?.lat, g?.lon)
            }.distinctUntilChanged().collect { r ->
                _ui.update { it.copy(recording = r.recording, speedKmh = r.speedKmh, lat = r.lat, lon = r.lon) }
            }
        }
        viewModelScope.launch {
            session.state.map { it?.cameras?.get(CameraSide.REAR)?.state == dtt.a800s.camera.FeedState.ABSENT }.distinctUntilChanged()
                .collect { absent -> _ui.update { it.copy(rearAbsent = absent) } }
        }
        viewModelScope.launch {
            session.features.map { Feature.MOMENTS in it }.distinctUntilChanged().collect { m -> _ui.update { it.copy(canLock = m) } }
        }
        viewModelScope.launch {
            foreground.flatMapLatest { if (it) phoneHeat else emptyFlow() }.collect { r ->
                val before = thermal.mode
                val mode = thermal.onReading(r)
                if (mode != before) AppLog.i(TAG, "phone heat: status ${r.status}, headroom ${r.headroom} → live view $mode")
                heatMode.value = mode
            }
        }
        viewModelScope.launch {
            combine(heatMode, covered, pip) { h, c, p -> Triple(h, c && !p, p) }.distinctUntilChanged().collect { (h, c, p) ->
                _ui.update { it.copy(phoneHeat = h, covered = c, inPip = p) }
                decodeMode = when {
                    c -> DecodeMode.NONE
                    h == PhoneLiveMode.REDUCED -> DecodeMode.KEY_FRAMES
                    else -> DecodeMode.ALL
                }
                sink?.setDecodeMode(decodeMode)
            }
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    private fun start() {
        val connected = session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged()
        viewModelScope.launch {
            session.connection.collect { c -> _ui.update { it.copy(offline = Offline.note(c), connecting = Offline.connecting(c)) } }
        }
        val heat = session.state.map { PictureRules.liveBlockedByHeat(it?.thermal) }.distinctUntilChanged()
        val paused = heatMode.map { it == PhoneLiveMode.PAUSED }.distinctUntilChanged()
        val wanted = combine(foreground, paused) { f, p -> f to p }
        viewModelScope.launch {
            combine(wanted, side, connected, heat) { (f, p), s, c, h -> Run(f, s, c, h, p) }
                .distinctUntilChanged()
                .collectLatest { run(it) }
        }
    }

    private data class Readout(val recording: dtt.a800s.camera.RecordingState?, val speedKmh: Int?, val lat: Double?, val lon: Double?)

    private data class Run(val foreground: Boolean, val side: CameraSide, val connected: Boolean, val heat: Boolean, val phonePaused: Boolean)

    /**
     * One camera's live view for as long as nothing about it changes: like the car's rear view it
     * opens the stream again by itself, by [RearViewPolicy], whatever refused or broke it. Only a
     * camera that no longer knows this phone, or has no live view, ends it.
     */
    private suspend fun run(r: Run) {
        pipStill?.cancel()
        _ui.update { it.copy(main = r.side, streaming = false) }
        if (!r.foreground || !r.connected) awaitCancellation()
        if (r.heat) {
            _ui.update { it.copy(note = HOT_NOTE) }
            awaitCancellation()
        }
        if (r.phonePaused) {
            // The stream stops (the viewer slot is freed); the camera keeps recording.
            _ui.update { it.copy(note = PHONE_PAUSED_NOTE) }
            awaitCancellation()
        }
        // Picture-in-picture shows one camera only: no still of the other one. Not awaited (the
        // video must not wait for it) and not a child of this run, which would have to wait for it.
        if (!pip.value) pipStill = viewModelScope.launch { freezePip(other(r.side)) }
        val tries = LiveTries()
        while (true) {
            val end = play(r.side)
            _ui.update { it.copy(streaming = false) }
            when (val next = tries.next(end)) {
                null -> delay(RearViewPolicy.SLOT_RETRY_MS) // after a swap: the slot of the camera before
                is RearViewPolicy.Next.Retry -> {
                    _ui.update { it.copy(note = noteFor(end.code, next.note)) }
                    delay(next.afterMs)
                }
                is RearViewPolicy.Next.WaitForCool -> {
                    _ui.update { it.copy(note = HOT_NOTE) }
                    do delay(PictureRules.MAX_REFRESH_S * 1_000L) while (PictureRules.liveBlockedByHeat(session.state.value?.thermal))
                }
                is RearViewPolicy.Next.Stop -> {
                    _ui.update { it.copy(note = noteFor(end.code, next.note)) }
                    awaitCancellation()
                }
            }
        }
    }

    /** One live stream into the screen's player. A note from before stays up until its first picture. */
    private suspend fun play(s: CameraSide): LiveEnded {
        var format = "jpeg"
        videoBroken = false
        val end = try {
            repo.live(s).watched(
                onHeld = { held ->
                    _ui.update {
                        if (held && it.streaming) it.copy(note = RearViewPolicy.WAITING)
                        else if (!held && it.note == RearViewPolicy.WAITING) it.copy(note = null)
                        else it
                    }
                },
            ) { f ->
                when (f) {
                    is LiveFrame.Meta -> {
                        format = f.format
                        replay.clear()
                        replay += f
                        _ui.update { it.copy(video = LiveVideo(f.codec, f.width, f.height)) }
                    }
                    is LiveFrame.Init -> {
                        replay.removeAll { it is LiveFrame.Init }
                        replay += f
                    }
                    is LiveFrame.Media -> {
                        if (format == "jpeg") {
                            replay.removeAll { it is LiveFrame.Media }
                            replay += f
                            _ui.update { it.copy(mainFrame = f.bytes) }
                        }
                        if (!_ui.value.streaming && !videoBroken) _ui.update { it.copy(streaming = true, note = null) }
                    }
                    is LiveFrame.End -> Unit
                }
                sink?.onFrame(f)
            }
        } catch (e: CancellationException) {
            endVideo()
            throw e
        }
        endVideo()
        return end
    }

    private suspend fun freezePip(s: CameraSide) {
        val jpeg = try {
            val st = repo.still(s, StillSize.SMALL, null)
            (st as? Still.Frame ?: return).jpeg
        } catch (e: CancellationException) {
            throw e
        } catch (_: CameraApiException) {
            null
        }
        // Swapped meanwhile: this is the main camera now.
        if (side.value != s) _ui.update { it.copy(pipFrame = jpeg) }
    }

    private fun endVideo() {
        replay.clear()
        sink?.stop()
    }

    /** The screen's player came (or went). One attached mid-stream gets the stream's Meta and Init (or last JPEG) at once. */
    fun attachVideo(s: LiveFrameSink?) {
        sink = s
        if (s != null) {
            videoBroken = false // a new player gets its own chance
            s.setDecodeMode(decodeMode)
            replay.forEach(s::onFrame)
        }
    }

    /** Memory is tight (Android 17 QPR2 over-budget callback, any thread): the player drops its queues, the app its clip pictures. */
    fun trimMemory() {
        trimCaches()
        sink?.trimMemory()
    }

    /** The activity entered or left picture-in-picture. */
    fun setPip(on: Boolean) { pip.value = on }

    /** The window is covered (false) or presented (true) again (Android 15+ trusted presentation). */
    fun setPresented(presented: Boolean) { covered.value = !presented }

    /** The owner tapped "resume" while live view was paused for the phone's heat: back, reduced. */
    fun resumeAfterHeat() {
        heatMode.value = thermal.resume()
        _ui.update { if (it.note == PHONE_PAUSED_NOTE) it.copy(note = null) else it }
    }

    /** The player could not show the stream (no decoder for the codec, decoder failure): not live until the next one. */
    fun videoFailed(message: String) {
        videoBroken = true
        _ui.update { it.copy(note = message, streaming = false) }
    }

    private companion object {
        const val TAG = "DttLive"
        val PHONE_PAUSED_NOTE get() = tr("Phone is too hot · live view paused")
        val HOT_NOTE get() = tr("Live view is off while the camera is hot")
    }

    private fun other(s: CameraSide) = if (s == CameraSide.FRONT) CameraSide.REAR else CameraSide.FRONT

    /** The car's words ([RearViewPolicy]) are for the car's screen; these say it on the phone. */
    private fun noteFor(code: String?, carsNote: String) = when (code) {
        ErrorCodes.TOO_MANY_VIEWERS -> tr("Two viewers are already watching live (Android Auto counts)")
        ErrorCodes.CAMERA_UNAVAILABLE -> tr("That camera isn't connected")
        ErrorCodes.REVOKED, ErrorCodes.UNKNOWN_KEY, ErrorCodes.AUTH_REQUIRED, "session_expired" -> tr("This phone was unpaired from the camera")
        ErrorCodes.NOT_CONNECTED -> tr("Lost the connection to the camera · reconnecting")
        else -> carsNote
    }

    fun setForeground(v: Boolean) { foreground.value = v }

    /** Swap main and picture-in-picture; the stream restarts on the other camera. */
    fun swap() {
        if (_ui.value.rearAbsent && side.value == CameraSide.FRONT) return
        _ui.update { it.copy(mainFrame = null, pipFrame = it.mainFrame ?: it.pipFrame) }
        side.value = other(side.value)
    }

    fun takePhoto() = act({ tr("Photo failed: {0}", it) }) { repo.action(CameraAction.PHOTO); _messages.tryEmit(tr("Photo saved")) }
    fun lockClip() = act({ tr("Lock clip failed: {0}", it) }) { repo.markMoment(); _messages.tryEmit(tr("Locking this moment…")) }
    fun setMic(on: Boolean) = act({ tr("Mic failed: {0}", it) }, done = null) { KnownSettings.setAudio(repo, on) }

    /** Start or stop recording (both cameras together, D18). */
    fun setRecording(on: Boolean) = act({ if (on) tr("Start recording failed: {0}", it) else tr("Stop recording failed: {0}", it) }) {
        repo.action(if (on) CameraAction.RECORD_START else CameraAction.RECORD_STOP)
    }

    /** [failed]: the message for an error code. [done]: null where the touch itself said it all (a switch). */
    private fun act(failed: (String) -> String, done: HapticEvent? = HapticEvent.Success, block: suspend () -> Unit) {
        viewModelScope.launch {
            try {
                block()
                done?.let(_outcomes::tryEmit)
            } catch (e: CameraApiException) {
                if (e.code == ErrorCodes.EVENT_SPACE_FULL) {
                    _messages.tryEmit(tr("Not kept: no space left for event clips"))
                    _outcomes.tryEmit(HapticEvent.Error)
                    return@launch
                }
                _outcomes.tryEmit(HapticEvent.Error)
                _messages.tryEmit(failed(e.code))
            }
        }
    }
}
