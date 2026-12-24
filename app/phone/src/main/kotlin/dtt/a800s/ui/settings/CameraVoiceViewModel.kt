package dtt.a800s.ui.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.VoiceStatus
import dtt.a800s.camera.logic.VoiceChoice
import dtt.a800s.camera.logic.VoicePackRef
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.data.Prefs
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trError
import dtt.a800s.speedcam.SpeedcamVoices
import dtt.a800s.voice.VoiceSource
import dtt.a800s.voice.VoiceSync
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch

data class CameraVoiceUi(
    val connected: Boolean = false,
    /** The camera's software can change its voice (`voice` feature, API §10.6). */
    val supported: Boolean = false,
    val status: VoiceStatus? = null,
    /** Packs this app carries (not built-in English, which lives on the camera). */
    val carried: List<VoicePackRef> = emptyList(),
    val followApp: Boolean = true,
    val busy: Boolean = false,
    val message: String? = null,
) {
    /** The row that is on: the active pack's id, or [VoiceChoice.BUILTIN]. */
    val selected: String? get() = status?.active?.let { if (it.builtin) VoiceChoice.BUILTIN else it.id }
}

enum class VoiceOutcome { DONE, FAILED }

/**
 * UI-13 *Camera voice*: which voice the camera speaks. Following the app's language is the
 * default; picking a voice by hand turns it off. The work is [VoiceSync]'s, so the automatic
 * and the hand-picked paths are the same code.
 */
class CameraVoiceViewModel(
    private val sync: VoiceSync,
    private val voices: VoiceSource,
    private val prefs: Prefs,
    session: CameraSession,
) : ViewModel() {
    private val carried = MutableStateFlow<List<VoicePackRef>>(emptyList())
    private val message = MutableStateFlow<String?>(null)
    private val _outcomes = MutableSharedFlow<VoiceOutcome>(extraBufferCapacity = 4)
    val outcomes: SharedFlow<VoiceOutcome> = _outcomes.asSharedFlow()

    val ui: StateFlow<CameraVoiceUi> = combine(
        combine(session.connection, session.features) { c, f -> (c is ConnectionState.Connected) to (Feature.VOICE in f) },
        sync.status,
        sync.busy,
        combine(carried, prefs.voiceFollowsApp, message) { p, f, m -> Triple(p, f, m) },
    ) { (connected, supported), status, busy, (packs, follow, msg) ->
        CameraVoiceUi(connected, supported, status, packs, follow, busy, msg)
    }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), CameraVoiceUi())

    init {
        viewModelScope.launch { carried.value = SpeedcamVoices.ordered(voices.packs()) }
    }

    /** Pick a voice by hand: a carried pack's id, or [VoiceChoice.BUILTIN]. */
    fun choose(id: String) {
        prefs.setVoice(followApp = false, choice = id)
        apply()
    }

    fun setFollowApp(on: Boolean) {
        prefs.setVoice(followApp = on, choice = if (on) null else ui.value.selected)
        apply()
    }

    fun messageShown() {
        message.value = null
    }

    private fun apply() {
        viewModelScope.launch {
            try {
                sync.sync()
                _outcomes.tryEmit(VoiceOutcome.DONE)
            } catch (e: CameraApiException) {
                message.value = when (e.code) {
                    ErrorCodes.BAD_VOICE_PACK -> tr("The camera refused this voice ({0}).", e.details["reason"] ?: e.message?.let(::trError))
                    ErrorCodes.TOO_LARGE -> tr("This voice is too large for the camera.")
                    ErrorCodes.NOT_SUPPORTED -> tr("This camera's software can't change its voice yet.")
                    else -> tr("The voice wasn't changed: {0}", e.message?.let(::trError))
                }
                _outcomes.tryEmit(VoiceOutcome.FAILED)
            } catch (e: Exception) {
                message.value = tr("The voice wasn't changed: {0}", e.message?.let(::trError))
                _outcomes.tryEmit(VoiceOutcome.FAILED)
            }
        }
    }
}
