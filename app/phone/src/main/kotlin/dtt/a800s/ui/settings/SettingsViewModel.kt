package dtt.a800s.ui.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.SettingsDoc
import dtt.a800s.connection.CameraLink
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.data.PairingStore
import dtt.a800s.data.Prefs
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** Unpairing (API §4.4): the camera is told first; forgetting on the phone only is a separate choice. */
sealed interface UnpairStep {
    data object Idle : UnpairStep
    data object Working : UnpairStep

    /** The camera was not told ([reason]); the pairing is still stored on the phone. */
    data class Failed(val reason: String) : UnpairStep
}

data class SettingsUi(
    val doc: SettingsDoc? = null,
    val features: Set<Feature> = emptySet(),
    val pending: Set<String> = emptySet(),
    val message: String? = null,
    val cameraName: String? = null,
    val unpair: UnpairStep = UnpairStep.Idle,
) {
    /** Schema groups in the camera's order (API §10.1). */
    val groups: List<Pair<String, List<SettingSpec>>>
        get() = doc?.schema?.groupBy { it.group }?.toList().orEmpty()
}

class SettingsViewModel(
    private val repo: CameraRepository,
    private val session: CameraSession,
    val prefs: Prefs,
    private val store: PairingStore,
    private val link: CameraLink,
) : ViewModel() {
    private val _ui = MutableStateFlow(SettingsUi())
    val ui: StateFlow<SettingsUi> = _ui.asStateFlow()

    init {
        viewModelScope.launch { session.connection.collect { if (it is ConnectionState.Connected) load() } }
        viewModelScope.launch { session.features.collect { f -> _ui.update { it.copy(features = f) } } }
        viewModelScope.launch { session.paired.collect { p -> _ui.update { it.copy(cameraName = p?.name) } } }
    }

    private suspend fun load() {
        try {
            val d = repo.settings()
            _ui.update { it.copy(doc = d) }
        } catch (e: CameraApiException) {
            _ui.update { it.copy(message = "Couldn't read camera settings (${e.code})") }
        }
    }

    /** One setting change; the camera applies a PATCH atomically or not at all (API §10.2). */
    fun set(id: String, value: String) {
        val before = _ui.value.doc ?: return
        _ui.update { it.copy(doc = before.copy(values = before.values + (id to value)), pending = it.pending + id) }
        viewModelScope.launch {
            try {
                val applied = repo.updateSettings(mapOf(id to value))
                val restart = applied.values.any { it == ApplyMode.RESTART }
                _ui.update { it.copy(pending = it.pending - id, message = if (restart) "Applies after the camera restarts recording" else null) }
            } catch (e: CameraApiException) {
                _ui.update { it.copy(doc = before, pending = it.pending - id, message = e.message ?: "Not saved (${e.code})") }
            }
        }
    }

    fun action(a: CameraAction) {
        viewModelScope.launch {
            try {
                repo.action(a)
                _ui.update { it.copy(message = "Sent: ${a.wire.replace('_', ' ')}") }
            } catch (e: CameraApiException) {
                _ui.update { it.copy(message = "Failed (${e.code})") }
            }
        }
    }

    /**
     * Unpair: the camera revokes this phone's key (`DELETE /clients/{kid}`), and only when that
     * worked does the phone forget the camera (Keystore-wrapped key, CDM association, link). If the
     * camera cannot be told, the pairing stays and [UnpairStep.Failed] offers
     * [forgetOnThisPhoneOnly] as an explicit second step.
     */
    fun unpair() {
        if (_ui.value.unpair == UnpairStep.Working) return
        _ui.update { it.copy(unpair = UnpairStep.Working) }
        viewModelScope.launch {
            val problem = if (session.connection.value !is ConnectionState.Connected) {
                "The camera isn't connected, so it can't be told to forget this phone."
            } else {
                try {
                    repo.unpair()
                    null
                } catch (e: CameraApiException) {
                    when (e.code) {
                        ErrorCodes.NOT_CONNECTED -> "Couldn't reach the camera."
                        ErrorCodes.PAIRING_MODE -> "The camera is pairing another phone. Try again in a moment."
                        else -> "The camera didn't unpair this phone (${e.code})."
                    }
                }
            }
            if (problem == null) {
                forgetOnPhone()
                _ui.update { it.copy(unpair = UnpairStep.Idle, message = "Unpaired. The camera no longer accepts this phone.") }
            } else {
                _ui.update { it.copy(unpair = UnpairStep.Failed(problem)) }
            }
        }
    }

    /** After a failed [unpair], at the user's explicit request: forget the camera here; the camera keeps the key. */
    fun forgetOnThisPhoneOnly() {
        forgetOnPhone()
        _ui.update { it.copy(unpair = UnpairStep.Idle) }
    }

    fun dismissUnpair() = _ui.update { it.copy(unpair = UnpairStep.Idle) }

    private fun forgetOnPhone() {
        val p = store.load()
        store.clear()
        link.forget(p?.associationId)
        session.reloadPairing()
    }

    fun messageShown() = _ui.update { it.copy(message = null) }
}
