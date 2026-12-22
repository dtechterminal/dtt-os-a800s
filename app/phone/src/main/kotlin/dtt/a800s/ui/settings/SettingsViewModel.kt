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
import dtt.a800s.camera.logic.OnTheVideo
import dtt.a800s.camera.logic.PairingRules
import dtt.a800s.connection.AssociationTarget
import dtt.a800s.connection.CameraLink
import dtt.a800s.connection.CdmAssociations
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.CarPresence
import dtt.a800s.connection.NoCarPresence
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.connection.LinkException
import dtt.a800s.data.CarDevice
import dtt.a800s.data.PairedCamera
import dtt.a800s.data.PairingStore
import dtt.a800s.data.Prefs
import dtt.a800s.diag.AppLog
import dtt.a800s.ui.pair.PendingAssociationUi
import kotlinx.coroutines.CancellationException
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

/** What Settings asks before a device action; [gateReason]: the screen lock is asked for too (PLAN S9). */
data class ActionQuestion(val title: String, val text: String, val button: String, val gateReason: String?) {
    companion object {
        fun of(a: CameraAction): ActionQuestion? = when (a) {
            CameraAction.REBOOT -> ActionQuestion("Restart the camera?", "It stops recording until it is back, about a minute.", "Restart", null)
            CameraAction.FORMAT_SD -> ActionQuestion(
                "Format the card?",
                "Everything on the card is erased: every clip, also locked ones, and any other files. The camera sets the card up again as DTTOS and goes on recording.",
                "Format", "Format the camera's card",
            )
            CameraAction.FACTORY_RESET -> ActionQuestion("Reset the camera?", "Settings and pairings are erased. Clips stay on the card.", "Reset", "Reset the camera")
            CameraAction.RECORD_START, CameraAction.RECORD_STOP, CameraAction.PHOTO -> null
        }
    }
}

data class SettingsUi(
    val doc: SettingsDoc? = null,
    val features: Set<Feature> = emptySet(),
    val pending: Set<String> = emptySet(),
    val message: String? = null,
    val cameraName: String? = null,
    val unpair: UnpairStep = UnpairStep.Idle,
    /** Paired, but Android holds no CDM association with the camera, so the car triggers can't start the link (UI-6). */
    val carStartMissing: Boolean = false,
    /** The CDM chooser for [carStartMissing] is up. */
    val carStartAsking: Boolean = false,
    /** "Choose your car's Bluetooth" is offered (Android 13+ with Companion Device Manager). */
    val carChoiceSupported: Boolean = false,
    /** The car chosen for the car trigger, or null: any car kit's Bluetooth counts (UI-6). */
    val car: CarDevice? = null,
    /** Android's chooser for the car is up. */
    val carChoosing: Boolean = false,
    /** The camera link is up (the board's Connected badge). */
    val connected: Boolean = false,
    /** Not connected (A35): why, and the button that helps; null while connected or first connecting. */
    val offline: OfflineNote? = null,
) {
    /** Schema groups in the camera's order (API §10.1), with the camera screen's "On the video" group. */
    val groups: List<Pair<String, List<SettingSpec>>>
        get() = doc?.schema?.let(OnTheVideo::regroup).orEmpty()
}

class SettingsViewModel(
    private val repo: CameraRepository,
    private val session: CameraSession,
    val prefs: Prefs,
    private val store: PairingStore,
    private val link: CameraLink,
    private val carPresence: CarPresence = NoCarPresence(prefs),
) : ViewModel() {
    private val _ui = MutableStateFlow(SettingsUi(carChoiceSupported = carPresence.supported))
    val ui: StateFlow<SettingsUi> = _ui.asStateFlow()

    /** The CDM chooser bridge for "Let the car start the connection"; survives rotation here. */
    val associationUi = PendingAssociationUi()

    init {
        viewModelScope.launch {
            session.connection.collect { c ->
                _ui.update { it.copy(connected = c is ConnectionState.Connected, offline = Offline.note(c)) }
                if (c is ConnectionState.Connected) load()
            }
        }
        viewModelScope.launch { session.features.collect { f -> _ui.update { it.copy(features = f) } } }
        viewModelScope.launch { carPresence.car.collect { c -> _ui.update { it.copy(car = c) } } }
        viewModelScope.launch {
            session.paired.collect { p -> _ui.update { it.copy(cameraName = p?.name, carStartMissing = carStartMissing(p)) } }
        }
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
        val before = _ui.value.doc?.values ?: return
        _ui.update { it.copy(doc = it.doc?.with(id, value), pending = it.pending + id) }
        viewModelScope.launch {
            try {
                val applied = repo.updateSettings(mapOf(id to value))
                val nextStart = OnTheVideo.appliesAtNextStart(id, applied[id]) || applied.values.any { it == ApplyMode.RESTART }
                _ui.update { it.copy(pending = it.pending - id, message = if (nextStart) OnTheVideo.NEXT_START else null) }
            } catch (e: CameraApiException) {
                // Only this setting goes back: others may have been changed meanwhile.
                _ui.update { it.copy(doc = it.doc?.with(id, before[id]), pending = it.pending - id, message = e.message ?: "Not saved (${e.code})") }
                return@launch
            }
            // A change can move others: recorderd's picture preset becomes Custom with a picture value.
            val now = try {
                repo.settings()
            } catch (e: CameraApiException) {
                AppLog.w("DttSettings", "settings not read again: ${e.code}")
                return@launch
            }
            // What the user set and the camera has not answered yet stays as shown.
            _ui.update { u -> u.copy(doc = u.pending.fold(now) { d, p -> d.with(p, u.doc?.values?.get(p)) }) }
        }
    }

    private fun SettingsDoc.with(id: String, value: String?) = copy(values = if (value == null) values - id else values + (id to value))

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

    private fun carStartMissing(p: PairedCamera?): Boolean = p != null && !link.hasAssociation(p.bssid)

    /** The user can remove the association in Android's settings, so Settings checks again on resume. */
    fun refreshCarStart() {
        _ui.update { it.copy(carStartMissing = carStartMissing(session.paired.value)) }
        carPresence.refresh()
    }

    /**
     * "Choose your car's Bluetooth" (UI-6): Android's chooser lists the phone's Bluetooth devices;
     * the one picked gets an association of its own, and from then on only that car starts the
     * connection. The camera's association is not touched.
     */
    fun chooseCar() {
        if (_ui.value.carChoosing || !carPresence.supported) return
        _ui.update { it.copy(carChoosing = true, message = null) }
        viewModelScope.launch {
            val message = try {
                val c = carPresence.choose(associationUi)
                "Done. The connection starts when ${c.name} connects."
            } catch (e: CancellationException) {
                throw e
            } catch (e: LinkException) {
                when (e.reason) {
                    LinkException.Reason.CANCELLED -> "No car chosen."
                    LinkException.Reason.NOT_FOUND -> "No Bluetooth device found. Turn Bluetooth and the car on, then try again."
                    else -> e.message ?: e.reason.name
                }
            } catch (e: Exception) {
                "Android couldn't ask (${e.message ?: e.javaClass.simpleName})."
            }
            _ui.update { it.copy(carChoosing = false, message = message) }
        }
    }

    /** Forgets the chosen car (its association only); any car kit's Bluetooth counts again. */
    fun removeCar() {
        val c = _ui.value.car ?: return
        carPresence.remove()
        _ui.update { it.copy(message = "${c.name} removed. Any car's Bluetooth starts the connection again.") }
    }

    /**
     * UI-6, for phones paired before pairing kept the association, or whose association was
     * removed: asks Android (one system dialog) to associate this app with exactly the paired
     * camera's hotspot, the same filter as the QR path. The camera must be on and nearby.
     */
    fun allowCarStart() {
        val p = session.paired.value ?: return
        if (_ui.value.carStartAsking) return
        _ui.update { it.copy(carStartAsking = true, message = null) }
        viewModelScope.launch {
            val message = try {
                val a = link.associate(associationUi, AssociationTarget.Exact(p.ssid, p.bssid))
                val current = store.load()
                when {
                    current == null -> null // unpaired meanwhile
                    !PairingRules.bssidMatches(current.bssid, a.bssid) -> "Android chose a different network. Try again."
                    else -> {
                        val kept = current.withAssociation(a.id)
                        store.save(kept)
                        session.reloadPairing()
                        CdmAssociations.stale(link.associations(), kept.associationId, kept.bssid).forEach(link::disassociate)
                        "Done. The car can now start the connection."
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: LinkException) {
                when (e.reason) {
                    LinkException.Reason.CANCELLED -> "Not allowed. Try again when you're ready."
                    LinkException.Reason.NOT_FOUND -> "Camera not found. Turn it on, stay near it and try again."
                    else -> e.message ?: e.reason.name
                }
            } catch (e: Exception) {
                "Android couldn't ask (${e.message ?: e.javaClass.simpleName})."
            }
            _ui.update { it.copy(carStartAsking = false, message = message, carStartMissing = carStartMissing(session.paired.value)) }
        }
    }

    fun messageShown() = _ui.update { it.copy(message = null) }
}
