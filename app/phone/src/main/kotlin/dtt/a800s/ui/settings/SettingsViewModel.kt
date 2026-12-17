package dtt.a800s.ui.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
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

data class SettingsUi(
    val doc: SettingsDoc? = null,
    val features: Set<Feature> = emptySet(),
    val pending: Set<String> = emptySet(),
    val message: String? = null,
    val cameraName: String? = null,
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
     * Forget this camera on the phone: Keystore-wrapped key, CDM association, link. Revoking the
     * phone's key on the camera (`clients` feature) is not wired yet.
     */
    fun unpair() {
        val p = store.load()
        store.clear()
        link.forget(p?.associationId)
        session.reloadPairing()
    }

    fun messageShown() = _ui.update { it.copy(message = null) }
}
