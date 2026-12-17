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
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.home.KnownSettings
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.ExperimentalCoroutinesApi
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
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.transformWhile
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class LiveUi(
    val main: CameraSide = CameraSide.FRONT,
    val mainFrame: ByteArray? = null,
    /** The other camera, frozen: one still when the stream starts (only one live stream at a time, API §7). */
    val pipFrame: ByteArray? = null,
    val streaming: Boolean = false,
    val note: String? = null,
    val mic: Boolean = true,
)

/** The full-screen live view (Live board). Streams only while started and in the foreground (UI-10). */
class LiveViewModel(
    private val session: CameraSession,
    private val repo: CameraRepository,
) : ViewModel() {

    private val _ui = MutableStateFlow(LiveUi())
    val ui: StateFlow<LiveUi> = _ui.asStateFlow()
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages.asSharedFlow()

    private val foreground = MutableStateFlow(false)
    private val side = MutableStateFlow(CameraSide.FRONT)
    private val retry = MutableStateFlow(0)

    init {
        start()
        viewModelScope.launch { session.state.collect { s -> s?.recording?.audio?.let { a -> _ui.update { it.copy(mic = a) } } } }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    private fun start() {
        val connected = session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged()
        val heat = session.state.map { PictureRules.liveBlockedByHeat(it?.thermal) }.distinctUntilChanged()
        viewModelScope.launch {
            combine(foreground, side, connected, heat, retry) { f, s, c, h, r -> Run(f, s, c, h, r) }
                .distinctUntilChanged()
                .collectLatest { run(it) }
        }
    }

    private data class Run(val foreground: Boolean, val side: CameraSide, val connected: Boolean, val heat: Boolean, val attempt: Int)

    private suspend fun run(r: Run) {
        _ui.update { it.copy(main = r.side, streaming = false) }
        if (!r.foreground || !r.connected) awaitCancellation()
        if (r.heat) {
            _ui.update { it.copy(note = "Live view is off while the camera is hot") }
            awaitCancellation()
        }
        freezePip(other(r.side))
        var end: LiveFrame.End? = null
        var format = "jpeg"
        try {
            _ui.update { it.copy(note = null) }
            repo.live(r.side)
                .transformWhile { f -> if (f is LiveFrame.End) { end = f; false } else { emit(f); true } }
                .collect { f ->
                    when (f) {
                        is LiveFrame.Meta -> {
                            format = f.format
                            if (format != "jpeg") _ui.update { it.copy(note = "${f.codec.uppercase()} ${f.width}×${f.height}: video decoding is not built yet") }
                        }
                        is LiveFrame.Media -> if (format == "jpeg") _ui.update { it.copy(mainFrame = f.bytes, streaming = true) }
                        is LiveFrame.Init, is LiveFrame.End -> Unit
                    }
                }
        } catch (e: CancellationException) {
            throw e
        } catch (e: CameraApiException) {
            _ui.update { it.copy(streaming = false, note = noteFor(e.code)) }
            awaitCancellation()
        }
        _ui.update { it.copy(streaming = false) }
        val e = end ?: run { delay(1_000); retry.value++; return }
        when (val a = PictureRules.onLiveEnded(e.code)) {
            PictureRules.EndAction.Reconnect -> { delay(250); retry.value++ }
            PictureRules.EndAction.StillsUntilCool -> { _ui.update { it.copy(note = noteFor(ErrorCodes.HEAT)) }; awaitCancellation() }
            is PictureRules.EndAction.StillsFor -> {
                _ui.update { it.copy(note = noteFor(e.code)) }
                delay(a.retryAfterMs)
                retry.value++
            }
        }
    }

    private suspend fun freezePip(s: CameraSide) {
        try {
            val st = repo.still(s, StillSize.SMALL, null)
            if (st is Still.Frame) _ui.update { it.copy(pipFrame = st.jpeg) }
        } catch (e: CancellationException) {
            throw e
        } catch (_: CameraApiException) {
            _ui.update { it.copy(pipFrame = null) }
        }
    }

    private fun other(s: CameraSide) = if (s == CameraSide.FRONT) CameraSide.REAR else CameraSide.FRONT

    private fun noteFor(code: String) = when (code) {
        ErrorCodes.HEAT -> "Live view is off while the camera is hot"
        ErrorCodes.TOO_MANY_VIEWERS -> "Two phones are already watching live"
        ErrorCodes.CAMERA_UNAVAILABLE -> "That camera isn't connected"
        else -> "Live view stopped ($code)"
    }

    fun setForeground(v: Boolean) { foreground.value = v }

    /** Swap main and picture-in-picture; the stream restarts on the other camera. */
    fun swap() {
        _ui.update { it.copy(mainFrame = null, pipFrame = it.mainFrame) }
        side.value = other(side.value)
    }

    fun takePhoto() = act("Photo") { repo.action(CameraAction.PHOTO); _messages.tryEmit("Photo saved") }
    fun lockClip() = act("Lock clip") { repo.markMoment(); _messages.tryEmit("Locking this moment…") }
    fun setMic(on: Boolean) = act("Mic") { repo.updateSettings(mapOf(KnownSettings.AUDIO to on.toString())) }

    private fun act(what: String, block: suspend () -> Unit) {
        viewModelScope.launch {
            try { block() } catch (e: CameraApiException) { _messages.tryEmit("$what failed: ${e.code}") }
        }
    }
}
