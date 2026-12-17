package dtt.a800s.ui.pair

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.HotspotSecurity
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.PairingWindowState
import dtt.a800s.camera.logic.PairingRules
import dtt.a800s.connection.Association
import dtt.a800s.connection.AssociationUi
import dtt.a800s.connection.CameraLink
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.JoinSpec
import dtt.a800s.connection.JoinedLink
import dtt.a800s.connection.LinkException
import dtt.a800s.data.PairedCamera
import dtt.a800s.data.PairingStore
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

/** The pairing flow (Pair, PairAllow, PairCode, PairDone boards; API §3). */
sealed interface PairStep {
    /** Pair board: "Hold the Wi-Fi button on the camera for 3 seconds". [note] after a cancel. */
    data class Intro(val note: String? = null) : PairStep

    /** PairAllow: the system "Allow DTT to connect to DTT-A800S-7F2C?" chooser is up. */
    data object Finding : PairStep

    data class Joining(val ssid: String) : PairStep

    /** PairCode: six digits from the camera display. */
    data class EnterCode(
        val ssid: String,
        val attemptsLeft: Int,
        val error: String? = null,
        val busy: Boolean = false,
    ) : PairStep

    data class Done(val cameraName: String) : PairStep

    data class Failed(val title: String, val message: String) : PairStep
}

class PairingViewModel(
    private val repo: CameraRepository,
    private val link: CameraLink,
    private val store: PairingStore,
    private val session: CameraSession,
    private val clientName: String,
) : ViewModel() {

    /** The system chooser bridge; lives here so a pending chooser survives rotation. */
    val associationUi = PendingAssociationUi()

    private val _step = MutableStateFlow<PairStep>(PairStep.Intro())
    val step: StateFlow<PairStep> = _step.asStateFlow()

    private var association: Association? = null
    private var joined: JoinedLink? = null
    private var job: Job? = null

    /** Starts CDM association, joins the open pairing network and checks the window is open. */
    fun start(ui: AssociationUi) {
        if (job?.isActive == true) return
        job = viewModelScope.launch {
            dropLink()
            _step.value = PairStep.Finding
            val a = try {
                link.associate(ui)
            } catch (e: LinkException) {
                _step.value = when (e.reason) {
                    LinkException.Reason.CANCELLED -> PairStep.Intro("No camera chosen. Hold the Wi-Fi button on the camera, then try again.")
                    LinkException.Reason.NOT_FOUND -> PairStep.Failed("Camera not found", "Make sure the camera is on and showing a pairing code, then try again.")
                    else -> PairStep.Failed("Couldn't start pairing", e.message ?: e.reason.name)
                }
                return@launch
            }
            association = a
            if (!PairingRules.cdmMatches(a.ssid)) {
                _step.value = PairStep.Failed("Not a DTT camera", "${a.ssid} is not an A800S network.")
                return@launch
            }
            _step.value = PairStep.Joining(a.ssid)
            try {
                // During the pairing window the hotspot is open (API §3.1).
                val j = link.join(JoinSpec(a.ssid, a.bssid, passphrase = null, security = HotspotSecurity.OPEN))
                joined = j
                repo.bind(LinkBinding(j.networkHandle))
                val hello = repo.hello()
                if (hello.pairing.state != PairingWindowState.OPEN) {
                    fail("Pairing is closed", "Hold the Wi-Fi button on the camera for 3 seconds until it shows a code, then try again.")
                    return@launch
                }
                _step.value = PairStep.EnterCode(a.ssid, hello.pairing.attemptsLeft ?: PairingRules.MAX_ATTEMPTS)
            } catch (e: LinkException) {
                fail("Couldn't connect to ${a.ssid}", e.message ?: e.reason.name)
            } catch (e: CameraApiException) {
                fail("Camera didn't answer", e.message ?: e.code)
            }
        }
    }

    /** PairCode: one attempt with the six digits. A wrong code makes the camera show a new one. */
    fun submitCode(input: String) {
        val current = _step.value as? PairStep.EnterCode ?: return
        val code = PairingRules.normalizeCode(input)
        if (!PairingRules.isCompleteCode(code)) {
            _step.value = current.copy(error = "Enter all ${PairingRules.CODE_LENGTH} digits")
            return
        }
        if (current.busy) return
        _step.value = current.copy(busy = true, error = null)
        job = viewModelScope.launch {
            try {
                val s = repo.pairStart(clientName, code)
                val bundle = repo.pairFinish(s)
                val a = association
                // The bundle must name the network the system associated (API §3.4); otherwise stop.
                if (!PairingRules.bssidMatches(a?.bssid, bundle.bssid)) {
                    fail("This isn't the camera you chose", "The camera reported a different network address. Nothing was saved.")
                    return@launch
                }
                repo.pairConfirm(bundle)
                store.save(PairedCamera.from(bundle, a?.id))
                dropLink()
                session.reloadPairing()
                _step.value = PairStep.Done(bundle.cameraName)
            } catch (e: CameraApiException) {
                when (e.code) {
                    ErrorCodes.BAD_SIGNATURE -> {
                        // dtt-core's error carries no details; hello has the camera's count (§4.1).
                        val left = e.details["attempts_left"]?.toIntOrNull()
                            ?: try { repo.hello().pairing.attemptsLeft } catch (_: CameraApiException) { null }
                            ?: (current.attemptsLeft - 1)
                        _step.value = current.copy(
                            attemptsLeft = left, busy = false,
                            error = "That code didn't match. The camera now shows a new code. $left ${if (left == 1) "try" else "tries"} left.",
                        )
                    }
                    ErrorCodes.RATE_LIMITED -> _step.value = current.copy(busy = false, error = "Wait a second and try again.")
                    ErrorCodes.TOO_MANY_ATTEMPTS -> fail("Too many wrong codes", "The camera closed pairing. Hold its Wi-Fi button for 3 seconds to start again.")
                    ErrorCodes.PAIRING_CLOSED -> fail("Pairing is closed", "The code expired or the camera left pairing. Hold its Wi-Fi button for 3 seconds to start again.")
                    else -> fail("Pairing failed", e.message ?: e.code)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                fail("Pairing failed", e.message ?: e.javaClass.simpleName)
            }
        }
    }

    fun retry() {
        _step.value = PairStep.Intro()
    }

    fun cancel() {
        job?.cancel()
        dropLink()
        _step.value = PairStep.Intro()
    }

    private fun fail(title: String, message: String) {
        dropLink()
        _step.value = PairStep.Failed(title, message)
    }

    private fun dropLink() {
        joined?.let {
            repo.bind(null)
            link.release(it)
        }
        joined = null
    }

    override fun onCleared() {
        dropLink()
    }
}
