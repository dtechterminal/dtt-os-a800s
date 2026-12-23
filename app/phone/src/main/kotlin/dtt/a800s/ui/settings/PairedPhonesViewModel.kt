package dtt.a800s.ui.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ClientInfo
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.data.PairingStore
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trError
import dtt.a800s.i18n.trn
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class PairedPhonesUi(
    /** Null until the camera answered `GET /clients`. */
    val clients: List<ClientInfo>? = null,
    val connected: Boolean = false,
    /** Key ids being removed. */
    val removing: Set<String> = emptySet(),
    val forgettingAll: Boolean = false,
    /** The camera can change its hotspot passphrase (`network` feature, API §10.4). */
    val canRotate: Boolean = false,
    val message: String? = null,
)



/** What the camera confirmed, for the screen's haptics. */
enum class PhonesOutcome { DONE, FAILED }

/**
 * S9 *Paired phones* (API §10.5, §3.5): the phones and browser sessions the camera accepts, removing
 * one, and *Forget all*, which removes every other client and changes the hotspot passphrase so a
 * lost phone can't even join the camera's Wi-Fi. This phone stays paired and stores the new passphrase.
 */
class PairedPhonesViewModel(
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val store: PairingStore,
) : ViewModel() {
    private val _ui = MutableStateFlow(PairedPhonesUi())
    val ui: StateFlow<PairedPhonesUi> = _ui.asStateFlow()

    private val _outcomes = MutableSharedFlow<PhonesOutcome>(extraBufferCapacity = 4)
    val outcomes: SharedFlow<PhonesOutcome> = _outcomes.asSharedFlow()

    init {
        viewModelScope.launch {
            session.connection.collect { c ->
                val connected = c is ConnectionState.Connected
                _ui.update { it.copy(connected = connected) }
                if (connected) load()
            }
        }
        viewModelScope.launch { session.features.collect { f -> _ui.update { it.copy(canRotate = Feature.NETWORK in f) } } }
    }

    private suspend fun load() {
        try {
            val list = repo.clients()
            _ui.update { it.copy(clients = list) }
        } catch (e: CameraApiException) {
            _ui.update { it.copy(message = tr("Couldn't read the camera's list ({0})", e.code)) }
        }
    }

    fun revoke(client: ClientInfo) {
        if (client.current || client.kid in _ui.value.removing) return
        _ui.update { it.copy(removing = it.removing + client.kid, message = null) }
        viewModelScope.launch {
            try {
                repo.revokeClient(client.kid)
                _ui.update { u -> u.copy(clients = u.clients?.filterNot { it.kid == client.kid }, message = tr("Removed {0}", client.name)) }
                _outcomes.tryEmit(PhonesOutcome.DONE)
            } catch (e: CameraApiException) {
                if (e.code == ErrorCodes.NOT_FOUND) {
                    _ui.update { u -> u.copy(clients = u.clients?.filterNot { it.kid == client.kid }, message = tr("{0} was already removed", client.name)) }
                    _outcomes.tryEmit(PhonesOutcome.DONE)
                } else {
                    _ui.update { it.copy(message = tr("Couldn't remove {0} ({1})", client.name, e.code)) }
                    _outcomes.tryEmit(PhonesOutcome.FAILED)
                }
            } finally {
                _ui.update { it.copy(removing = it.removing - client.kid) }
            }
        }
    }

    /**
     * Removes every client but this phone, then changes the hotspot passphrase (when the camera
     * can) and stores it here, so the next join uses it. Removal first: a removed key is useless
     * even if the passphrase change fails. If the new one can't be stored, this phone must pair again.
     */
    fun forgetAll() {
        if (_ui.value.forgettingAll) return
        _ui.update { it.copy(forgettingAll = true, message = null) }
        viewModelScope.launch {
            val message = try {
                val others = repo.clients().filterNot { it.current }
                for (c in others) {
                    try {
                        repo.revokeClient(c.kid)
                    } catch (e: CameraApiException) {
                        if (e.code != ErrorCodes.NOT_FOUND) throw e
                    }
                }
                val removed = trn(others.size, "Removed {0} other client.", "Removed {0} other clients.")
                val (ok, wifi) = if (_ui.value.canRotate) rotatePassphrase()
                else true to tr("The Wi-Fi password did not change. To change it, choose Forget all on the camera: Phone, More, Phones, All.")
                _outcomes.tryEmit(if (ok) PhonesOutcome.DONE else PhonesOutcome.FAILED)
                "$removed $wifi"
            } catch (e: CameraApiException) {
                _outcomes.tryEmit(PhonesOutcome.FAILED)
                tr("Forget all stopped: {0}", e.message?.let(::trError) ?: e.code)
            }
            _ui.update { it.copy(forgettingAll = false, message = message) }
            load()
        }
    }

    /** Changes the camera's Wi-Fi password and stores it; whether that worked, and what to say. */
    private suspend fun rotatePassphrase(): Pair<Boolean, String> {
        val p = store.load() ?: return false to tr("The Wi-Fi password did not change. Try again.")
        val new = try {
            repo.rotateHotspotPassphrase()
        } catch (e: CameraApiException) {
            return false to if (e.httpStatus != 0) tr("The Wi-Fi password did not change ({0}). Try again.", e.code)
            else tr("The camera didn't say whether its Wi-Fi password changed. If this phone can't connect, pair it again: on the camera, choose Phone, then Pair.")
        }
        // The camera has the new password now, whatever happens here.
        return try {
            store.save(p.withPassphrase(new))
            session.reloadPairing()
            true to tr("The camera's Wi-Fi password changed; this phone knows the new one.")
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            AppLog.w("DttPhones", "new Wi-Fi password not saved: ${e.javaClass.simpleName}")
            false to tr("The camera's Wi-Fi password changed, but this phone couldn't save it. To connect again, pair it again: on the camera, choose Phone, then Pair.")
        }
    }

    fun messageShown() = _ui.update { it.copy(message = null) }
}
