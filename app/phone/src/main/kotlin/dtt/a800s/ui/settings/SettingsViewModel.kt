package dtt.a800s.ui.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.ActionResult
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
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.CarPresence
import dtt.a800s.connection.CdmAssociations
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.LinkException
import dtt.a800s.connection.NoCarPresence
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.data.CarDevice
import dtt.a800s.data.PairedCamera
import dtt.a800s.data.PairingStore
import dtt.a800s.data.Prefs
import dtt.a800s.data.ScreenLanguages
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trError
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.pair.PendingAssociationUi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** Unpairing (API §4.4): the camera is told first; forgetting on the phone only is a separate choice. */
sealed interface UnpairStep {
    data object Idle : UnpairStep
    data object Working : UnpairStep

    /** The camera was not told ([reason]); the pairing is still stored on the phone. */
    data class Failed(val reason: String) : UnpairStep
}

/** Factory reset (API §10.2): afterwards the camera knows no phone, so this one goes to pairing. */
sealed interface ResetStep {
    data object Idle : ResetStep
    data object Working : ResetStep

    /** The camera did not answer: it may have been reset. The pairing is still on the phone. */
    data object Unconfirmed : ResetStep
}

/** What Settings asks before a device action; [gateReason]: the screen lock is asked for too (PLAN S9). */
data class ActionQuestion(val title: String, val text: String, val button: String, val gateReason: String?) {
    companion object {
        fun of(a: CameraAction): ActionQuestion? = when (a) {
            CameraAction.REBOOT -> ActionQuestion(tr("Restart the camera?"), tr("It stops recording until it is back, about a minute."), tr("Restart"), null)
            CameraAction.FORMAT_SD -> ActionQuestion(
                tr("Format the card?"),
                tr("Everything on the card is erased: every clip, also locked ones, and any other files. The camera sets the card up again as DTTOS and goes on recording."),
                tr("Format"), tr("Format the camera's card"),
            )
            CameraAction.FACTORY_RESET -> ActionQuestion(
                tr("Reset the camera?"),
                tr("Settings, pairings and the home Wi-Fi are erased, and the camera's Wi-Fi password changes. Every phone must pair again, this one too. Clips stay on the card."),
                tr("Reset"), tr("Reset the camera"),
            )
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
    val reset: ResetStep = ResetStep.Idle,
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
    /** What the pairing screen says first after a factory reset. */
    private val pairNote: MutableStateFlow<String?> = MutableStateFlow(null),
    /** Deletes what the phone keeps of the camera's clips ([dtt.a800s.ui.library.LibraryStore.forget]). */
    private val forgetClips: () -> Unit = {},
    /** The camera's settings as last read or changed, shared by the pages of Settings: each has its own view model and shows them at once. */
    private val docs: MutableStateFlow<SettingsDoc?> = MutableStateFlow(null),
    /** Sends the camera the language it is to show, before that is set. */
    private val languages: ScreenLanguages? = null,
) : ViewModel() {
    private val _ui = MutableStateFlow(SettingsUi(doc = docs.value, carChoiceSupported = carPresence.supported))
    val ui: StateFlow<SettingsUi> = _ui.asStateFlow()

    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** What the camera or Android made of the user's request, to be felt. A setting that was saved is silent: its switch or slider was felt. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    /** The CDM chooser bridge for "Let the car start the connection"; survives rotation here. */
    val associationUi = PendingAssociationUi()

    init {
        viewModelScope.launch { docs.collect { d -> _ui.update { it.copy(doc = d?.let { now -> it.keepPending(now) }) } } }
        viewModelScope.launch {
            session.connection.collectLatest { c ->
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

    /** Reads the settings; a busy camera that does not answer in time is asked again before the user hears of it. */
    private suspend fun load(again: Boolean = true) {
        try {
            val d = repo.settings()
            show { it.copy(doc = it.keepPending(d)) }
        } catch (e: CameraApiException) {
            if (again && e.code == ErrorCodes.NOT_CONNECTED) {
                delay(READ_AGAIN_MS)
                return load(again = false)
            }
            _ui.update { it.copy(message = tr("Couldn't read camera settings ({0})", e.code)) }
        }
    }

    /** Changes what this page shows of the camera's settings, and what the others do. */
    private fun show(change: (SettingsUi) -> SettingsUi) {
        _ui.update(change)
        docs.value = _ui.value.doc
    }

    /** What the user set and the camera has not answered yet stays as shown. */
    private fun SettingsUi.keepPending(now: SettingsDoc) = pending.fold(now) { d, p -> d.with(p, doc?.values?.get(p)) }

    /** One setting change; the camera applies a PATCH atomically or not at all (API §10.2). */
    fun set(id: String, value: String) {
        val before = _ui.value.doc?.values ?: return
        show { it.copy(doc = it.doc?.with(id, value), pending = it.pending + id) }
        viewModelScope.launch {
            try {
                if (id == ScreenLanguages.SETTING) {
                    languages?.prepare(value) { name -> _ui.update { it.copy(message = tr("Sending {0} to the camera…", name)) } }
                }
                val applied = repo.updateSettings(mapOf(id to value))
                val nextStart = OnTheVideo.appliesAtNextStart(id, applied[id]) || applied.values.any { it == ApplyMode.RESTART }
                _ui.update { it.copy(pending = it.pending - id, message = if (nextStart) OnTheVideo.NEXT_START else null) }
            } catch (e: CameraApiException) {
                // Only this setting goes back: others may have been changed meanwhile.
                show { it.copy(doc = it.doc?.with(id, before[id]), pending = it.pending - id, message = ScreenLanguages.problem(e) ?: e.message?.let(::trError) ?: tr("Not saved ({0})", e.code)) }
                _outcomes.tryEmit(HapticEvent.Error)
                return@launch
            }
            // A change can move others: recorderd's picture preset becomes Custom with a picture value.
            val now = try {
                repo.settings()
            } catch (e: CameraApiException) {
                AppLog.w("DttSettings", "settings not read again: ${e.code}")
                return@launch
            }
            show { it.copy(doc = it.keepPending(now)) }
        }
    }

    private fun SettingsDoc.with(id: String, value: String?) = copy(values = if (value == null) values - id else values + (id to value))

    fun action(a: CameraAction) {
        if (a == CameraAction.FACTORY_RESET) return factoryReset()
        viewModelScope.launch {
            try {
                repo.action(a)
                _ui.update { it.copy(message = sentText(a)) }
                _outcomes.tryEmit(HapticEvent.Success)
            } catch (e: CameraApiException) {
                _ui.update { it.copy(message = tr("Failed ({0})", e.code)) }
                _outcomes.tryEmit(HapticEvent.Error)
            }
        }
    }

    /**
     * Factory reset: once the camera did it, this phone's pairing is void, so it is forgotten here
     * too and the app goes to pairing, which says whether the Wi-Fi password changed. Without an
     * answer, the camera closing the connection because it no longer knows this phone says the same;
     * else the user chooses ([ResetStep.Unconfirmed]).
     */
    private fun factoryReset() {
        if (_ui.value.reset == ResetStep.Working) return
        if (session.connection.value !is ConnectionState.Connected) {
            _ui.update { it.copy(message = tr("The camera isn't connected, so it wasn't reset.")) }
            _outcomes.tryEmit(HapticEvent.Error)
            return
        }
        _ui.update { it.copy(reset = ResetStep.Working, message = null) }
        viewModelScope.launch {
            val done = try {
                repo.action(CameraAction.FACTORY_RESET)
            } catch (e: CameraApiException) {
                if (e.httpStatus != 0) {
                    val message = if (e.code == ErrorCodes.PAIRING_MODE) tr("The camera wasn't reset. It is pairing a phone. Try again in a moment.") else tr("The camera wasn't reset. ({0})", e.code)
                    _ui.update { it.copy(reset = ResetStep.Idle, message = message) }
                    _outcomes.tryEmit(HapticEvent.Error)
                    return@launch
                }
                withTimeoutOrNull(REVOKED_WAIT_MS) {
                    session.connection.first { it is ConnectionState.Disconnected && it.needsPairing }
                }?.let { ActionResult() }
            }
            if (done == null) {
                _ui.update { it.copy(reset = ResetStep.Unconfirmed) }
                _outcomes.tryEmit(HapticEvent.Warning)
                return@launch
            }
            _outcomes.tryEmit(HapticEvent.Success)
            pairNote.value = resetNote(done)
            forgetOnPhone()
            _ui.update { it.copy(reset = ResetStep.Idle) }
        }
    }

    /** After [ResetStep.Unconfirmed], at the user's choice: forget the camera here and pair again. */
    fun pairAfterReset() {
        pairNote.value = resetNote(ActionResult())
        forgetOnPhone()
        _ui.update { it.copy(reset = ResetStep.Idle) }
    }

    fun dismissReset() = _ui.update { it.copy(reset = ResetStep.Idle) }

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
                tr("The camera isn't connected, so it can't be told to forget this phone.")
            } else {
                try {
                    repo.unpair()
                    null
                } catch (e: CameraApiException) {
                    when (e.code) {
                        ErrorCodes.NOT_CONNECTED -> tr("Couldn't reach the camera.")
                        ErrorCodes.PAIRING_MODE -> tr("The camera is pairing another phone. Try again in a moment.")
                        else -> tr("The camera didn't unpair this phone ({0}).", e.code)
                    }
                }
            }
            _outcomes.tryEmit(if (problem == null) HapticEvent.Success else HapticEvent.Error)
            if (problem == null) {
                forgetOnPhone()
                _ui.update { it.copy(unpair = UnpairStep.Idle, message = tr("Unpaired. The camera no longer accepts this phone.")) }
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
        // After the pairing: nothing asked for from here on is kept.
        forgetClips()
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
                _outcomes.tryEmit(HapticEvent.Success)
                tr("Done. The connection starts when {0} connects.", c.name)
            } catch (e: CancellationException) {
                throw e
            } catch (e: LinkException) {
                if (e.reason != LinkException.Reason.CANCELLED) _outcomes.tryEmit(HapticEvent.Error)
                when (e.reason) {
                    LinkException.Reason.CANCELLED -> tr("No car chosen.")
                    LinkException.Reason.NOT_FOUND -> tr("No Bluetooth device found. Turn Bluetooth and the car on, then try again.")
                    else -> e.message?.let(::trError) ?: e.reason.name
                }
            } catch (e: Exception) {
                _outcomes.tryEmit(HapticEvent.Error)
                tr("Android couldn't ask ({0}).", e.message ?: e.javaClass.simpleName)
            }
            _ui.update { it.copy(carChoosing = false, message = message) }
        }
    }

    /** Forgets the chosen car (its association only); any car kit's Bluetooth counts again. */
    fun removeCar() {
        val c = _ui.value.car ?: return
        carPresence.remove()
        _ui.update { it.copy(message = tr("{0} removed. Any car's Bluetooth starts the connection again.", c.name)) }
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
                    !PairingRules.bssidMatches(current.bssid, a.bssid) -> {
                        _outcomes.tryEmit(HapticEvent.Error)
                        tr("Android chose a different network. Try again.")
                    }
                    else -> {
                        val kept = current.withAssociation(a.id)
                        store.save(kept)
                        session.reloadPairing()
                        CdmAssociations.stale(link.associations(), kept.associationId, kept.bssid).forEach(link::disassociate)
                        _outcomes.tryEmit(HapticEvent.Success)
                        tr("Done. The car can now start the connection.")
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: LinkException) {
                if (e.reason != LinkException.Reason.CANCELLED) _outcomes.tryEmit(HapticEvent.Error)
                when (e.reason) {
                    LinkException.Reason.CANCELLED -> tr("Not allowed. Try again when you're ready.")
                    LinkException.Reason.NOT_FOUND -> tr("Camera not found. Turn it on, stay near it and try again.")
                    else -> e.message?.let(::trError) ?: e.reason.name
                }
            } catch (e: Exception) {
                _outcomes.tryEmit(HapticEvent.Error)
                tr("Android couldn't ask ({0}).", e.message ?: e.javaClass.simpleName)
            }
            _ui.update { it.copy(carStartAsking = false, message = message, carStartMissing = carStartMissing(session.paired.value)) }
        }
    }

    fun messageShown() = _ui.update { it.copy(message = null) }

    companion object {
        /** How long the camera closing the connection may come after a reset's lost answer. */
        const val REVOKED_WAIT_MS = 5_000L

        /** How long after an unanswered read of the settings the next one comes. */
        const val READ_AGAIN_MS = 1_500L

        private fun sentText(a: CameraAction): String = when (a) {
            CameraAction.REBOOT -> tr("Sent: reboot")
            CameraAction.FORMAT_SD -> tr("Sent: format sd")
            CameraAction.FACTORY_RESET -> tr("Sent: factory reset")
            CameraAction.RECORD_START -> tr("Sent: record start")
            CameraAction.RECORD_STOP -> tr("Sent: record stop")
            CameraAction.PHOTO -> tr("Sent: photo")
        }

        /** What the pairing screen says after a reset: a new Wi-Fi password only when the camera said so. */
        fun resetNote(r: ActionResult): String = listOfNotNull(
            when (r.rotated) {
                true -> tr("The camera was reset and its Wi-Fi password changed.")
                false -> tr("The camera was reset, but its Wi-Fi password did not change. To change it, choose Forget all on the camera first: Phone, More, Phones, All.")
                null -> tr("The camera didn't say whether its Wi-Fi password changed.")
            },
            if (r.homeCleared == false) tr("Its home Wi-Fi may still be saved.") else null,
            tr("To pair again, choose Phone, then Pair on the camera."),
        ).joinToString(" ")
    }
}
