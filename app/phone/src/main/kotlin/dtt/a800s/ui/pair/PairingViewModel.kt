package dtt.a800s.ui.pair

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Confirmation
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Hello
import dtt.a800s.camera.HotspotSecurity
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.PairingBundle
import dtt.a800s.camera.PairingPassword
import dtt.a800s.camera.PairingWindowState
import dtt.a800s.camera.logic.PairingQr
import dtt.a800s.camera.logic.PairingQrException
import dtt.a800s.camera.logic.PairingRules
import dtt.a800s.connection.Association
import dtt.a800s.connection.AssociationTarget
import dtt.a800s.connection.AssociationUi
import dtt.a800s.connection.CameraLink
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.CdmAssociations
import dtt.a800s.connection.JoinSpec
import dtt.a800s.connection.JoinedLink
import dtt.a800s.connection.LinkException
import dtt.a800s.data.PairedCamera
import dtt.a800s.data.PairingStore
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trError
import dtt.a800s.i18n.trn
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

/**
 * The pairing flow (UI-12, API §3): scan the QR code on the camera display, or type its code and
 * Wi-Fi passphrase; then the camera asks its user to press *Approve* while both show a check code.
 */
sealed interface PairStep {
    /**
     * "Press Pair phone on the camera, then scan its QR code". [note] after a cancel; [reset]: what
     * the factory reset that led here did.
     */
    data class Intro(val note: String? = null, val reset: String? = null) : PairStep

    /** The scanner. [error] after a code that is not usable; scanning goes on. */
    data class Scan(val error: String? = null) : PairStep

    /** The system "Allow DTT to connect to …?" chooser is up. [exact]: for the scanned network only. */
    data class Finding(val exact: Boolean) : PairStep

    data class Joining(val ssid: String) : PairStep

    /**
     * The typed fallback: the six digits and, until the phone has joined the camera's Wi-Fi, the
     * passphrase from the camera display. [progress] while it finds and joins the camera.
     */
    data class EnterCode(
        val ssid: String?,
        val attemptsLeft: Int,
        val needsPassphrase: Boolean,
        val error: String? = null,
        val busy: Boolean = false,
        val progress: String? = null,
    ) : PairStep

    /** The camera asks its user to approve this phone; both show [checkCode] (API §3.2 step 6). */
    data class Approval(val cameraName: String, val checkCode: String, val expiresInS: Int?) : PairStep

    data class Done(val cameraName: String) : PairStep

    data class Failed(val title: String, val message: String) : PairStep
}

class PairingViewModel(
    private val repo: CameraRepository,
    private val link: CameraLink,
    private val store: PairingStore,
    private val session: CameraSession,
    private val clientName: String,
    /** Between `pair/confirm` polls (API §3.4 sends `Retry-After: 1`). */
    private val pollMs: Long = 1_000,
    /** Shown first: what a factory reset did. */
    startNote: String? = null,
) : ViewModel() {

    /** The system chooser bridge; lives here so a pending chooser survives rotation. */
    val associationUi = PendingAssociationUi()

    /** STA+STA: false where the phone's other Wi-Fi drops while on the camera's (one line on pairing). */
    val keepsOtherWifi: Boolean get() = link.keepsOtherWifi

    private val _step = MutableStateFlow<PairStep>(PairStep.Intro(reset = startNote))
    val step: StateFlow<PairStep> = _step.asStateFlow()

    private var association: Association? = null

    /**
     * The association this flow made (not one it reused) while no pairing owns it yet: removed if
     * the attempt fails or is abandoned, so attempts leave no associations behind (A31).
     */
    private var created: Association? = null
    private var joined: JoinedLink? = null
    private var job: Job? = null

    /** Intro → the scanner. */
    fun scan() {
        reset()
        _step.value = PairStep.Scan()
    }

    /** Intro or the scanner → typing the code and passphrase from the camera display. */
    fun enterCodeInstead() {
        reset()
        _step.value = PairStep.EnterCode(null, PairingRules.MAX_ATTEMPTS, needsPassphrase = true)
    }

    /**
     * A QR code the scanner read. Returns true when it is a DTT pairing code and pairing starts
     * (the screen confirms with a haptic); other codes leave the scanner running.
     */
    fun onScanned(text: String): Boolean {
        if (_step.value !is PairStep.Scan || job?.isActive == true) return false
        if (!PairingQr.isDtt(text)) {
            _step.value = PairStep.Scan(tr("That QR code isn't from a DTT camera. Scan the code on the camera display."))
            return false
        }
        val qr = try {
            PairingQr.parse(text)
        } catch (_: PairingQrException) {
            _step.value = PairStep.Scan(tr("That pairing code is damaged or from a newer camera. Try again, or enter the code instead."))
            return false
        }
        job = viewModelScope.launch { pairByQr(text, qr) }
        return true
    }

    private suspend fun pairByQr(payload: String, qr: PairingQr) {
        _step.value = PairStep.Finding(exact = true)
        val a = associate(AssociationTarget.Exact(qr.ssid, qr.bssid)) { e ->
            when (e.reason) {
                LinkException.Reason.CANCELLED -> PairStep.Intro(tr("No camera chosen. Scan the code again to retry."))
                LinkException.Reason.NOT_FOUND -> PairStep.Failed(tr("Camera not found"), tr("The camera in the QR code isn't nearby. Make sure it is on and still shows the code."))
                else -> PairStep.Failed(tr("Couldn't start pairing"), e.message ?: e.reason.name)
            }
        } ?: return
        // CDM was asked for exactly this BSSID; refuse anything else (API §3.2 step 3).
        if (!PairingRules.bssidMatches(qr.bssid, a.bssid)) {
            fail(tr("This isn't the camera you scanned"), tr("Android chose a different network. Nothing was saved."))
            return
        }
        _step.value = PairStep.Joining(qr.ssid)
        try {
            joinAndCheck(a, qr.passphrase, qr.security, expectCameraId = qr.cameraId) ?: return
            val bundle = repo.pairFinish(repo.pairStart(clientName, PairingPassword.Qr(payload)))
            if (!bundleMatches(bundle, a, qr.cameraId)) return
            awaitApproval(bundle, a)
        } catch (e: CameraApiException) {
            when (e.code) {
                // The secret in the scanned code no longer matches: the camera shows a new one.
                ErrorCodes.BAD_SIGNATURE -> {
                    dropLink()
                    _step.value = PairStep.Scan(tr("The camera now shows a new QR code. Scan it again."))
                }
                else -> failFor(e)
            }
        } catch (e: LinkException) {
            fail(tr("Couldn't connect to {0}", qr.ssid), e.message ?: e.reason.name)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            fail(tr("Pairing failed"), e.message ?: e.javaClass.simpleName)
        }
    }

    /** The typed fallback: one attempt with the six digits (and the passphrase until joined). */
    fun submitCode(input: String, passphraseInput: String = "") {
        val current = _step.value as? PairStep.EnterCode ?: return
        if (current.busy) return
        val code = PairingRules.normalizeCode(input)
        if (!PairingRules.isCompleteCode(code)) {
            _step.value = current.copy(error = tr("Enter all {0} digits", PairingRules.CODE_LENGTH))
            return
        }
        val passphrase = passphraseInput.trim()
        if (current.needsPassphrase && !PairingRules.isPassphrase(passphrase)) {
            _step.value = current.copy(error = tr("Enter the Wi-Fi passphrase the camera shows (8 to 63 characters)"))
            return
        }
        _step.value = current.copy(busy = true, error = null)
        job = viewModelScope.launch { pairByCode(current, code, passphrase) }
    }

    private suspend fun pairByCode(form: PairStep.EnterCode, code: String, passphrase: String) {
        var current = form.copy(busy = true, error = null)
        try {
            var a = association
            if (joined == null || a == null) {
                _step.value = current.copy(progress = tr("Looking for the camera. Choose it when Android asks."))
                a = associate(AssociationTarget.AnyDtt) { e ->
                    when (e.reason) {
                        LinkException.Reason.CANCELLED -> form.copy(busy = false, error = tr("No camera chosen. Try again and choose the camera."))
                        LinkException.Reason.NOT_FOUND -> PairStep.Failed(tr("Camera not found"), tr("Make sure the camera is on and showing a pairing code, then try again."))
                        else -> PairStep.Failed(tr("Couldn't start pairing"), e.message ?: e.reason.name)
                    }
                } ?: return
                if (!PairingRules.cdmMatches(a.ssid)) {
                    fail(tr("Not a DTT camera"), tr("{0} is not an A800S network.", a.ssid))
                    return
                }
                current = current.copy(ssid = a.ssid)
                _step.value = current.copy(progress = tr("Connecting to {0}…", a.ssid))
                // The typed path doesn't know the security type: WPA2 also reaches a WPA3 transition hotspot.
                val hello = try {
                    joinAndCheck(a, passphrase, HotspotSecurity.WPA2_PSK, expectCameraId = null)
                } catch (_: LinkException) {
                    association = null
                    discardCreated()
                    _step.value = form.copy(
                        ssid = a.ssid, busy = false,
                        error = tr("Couldn't join {0}. Check the Wi-Fi passphrase on the camera display.", a.ssid),
                    )
                    return
                } ?: return
                current = current.copy(attemptsLeft = hello.pairing.attemptsLeft ?: current.attemptsLeft, needsPassphrase = false)
                _step.value = current.copy(progress = null)
            }
            val bundle = repo.pairFinish(repo.pairStart(clientName, PairingPassword.Code(code)))
            if (!bundleMatches(bundle, a, expectCameraId = null)) return
            awaitApproval(bundle, a)
        } catch (e: CameraApiException) {
            when (e.code) {
                ErrorCodes.BAD_SIGNATURE -> {
                    // dtt-core's error carries no details; hello has the camera's count (§4.1).
                    val left = e.details["attempts_left"]?.toIntOrNull()
                        ?: try { repo.hello().pairing.attemptsLeft } catch (_: CameraApiException) { null }
                        ?: (current.attemptsLeft - 1)
                    _step.value = current.copy(
                        attemptsLeft = left, busy = false, progress = null,
                        error = trn(left, "That code didn't match. The camera now shows a new code. {0} try left.", "That code didn't match. The camera now shows a new code. {0} tries left."),
                    )
                }
                ErrorCodes.RATE_LIMITED -> _step.value = current.copy(busy = false, progress = null, error = tr("Wait a second and try again."))
                else -> failFor(e)
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            fail(tr("Pairing failed"), e.message?.let(::trError) ?: e.javaClass.simpleName)
        }
    }

    /** CDM association; on failure sets the step [onError] gives and returns null. */
    private suspend fun associate(target: AssociationTarget, onError: (LinkException) -> PairStep): Association? {
        dropLink()
        association = null
        return try {
            link.associate(associationUi, target).also { a ->
                // The link may hand back the one an earlier attempt made (a new QR code, same camera).
                if (created?.id != a.id) discardCreated()
                if (!a.reused) created = a
                association = a
            }
        } catch (e: LinkException) {
            discardCreated()
            _step.value = onError(e)
            null
        }
    }

    /** Removes [created] unless a pairing may still need it ([CdmAssociations.discardable]). */
    private fun discardCreated() {
        val a = created ?: return
        created = null
        if (CdmAssociations.discardable(a, session.paired.value?.bssid)) link.disassociate(a)
    }

    /**
     * Joins the hotspot with the passphrase (it never runs open, UI-12), binds and reads `hello`.
     * Null (and a failed step) when the camera is not the expected one or not pairing.
     */
    private suspend fun joinAndCheck(a: Association, passphrase: String, security: HotspotSecurity, expectCameraId: String?): Hello? {
        val j = link.join(JoinSpec(a.ssid, a.bssid, passphrase, security))
        joined = j
        repo.bind(LinkBinding(j.networkHandle))
        val hello = repo.hello()
        if (expectCameraId != null && !hello.cameraId.equals(expectCameraId, ignoreCase = true)) {
            fail(tr("This isn't the camera you scanned"), tr("The camera on this network has a different id. Nothing was saved."))
            return null
        }
        if (hello.pairing.state != PairingWindowState.OPEN) {
            fail(tr("Pairing is closed"), tr("Press Pair a phone on the camera (or hold its Wi-Fi button for 3 seconds) until it shows a code, then try again."))
            return null
        }
        return hello
    }

    /** The bundle must name the network the phone associated and joined (API §3.4); otherwise stop. */
    private fun bundleMatches(bundle: PairingBundle, a: Association, expectCameraId: String?): Boolean {
        val ok = PairingRules.bssidMatches(a.bssid, bundle.bssid) && bundle.ssid == a.ssid &&
            (expectCameraId == null || bundle.cameraId.equals(expectCameraId, ignoreCase = true))
        if (!ok) fail(tr("This isn't the camera you chose"), tr("The camera reported a different network or id. Nothing was saved."))
        return ok
    }

    /**
     * API §3.4: `pair/confirm` answers 202 until someone presses *Approve* on the camera. Polls once
     * a second; the camera gives up after 60 s ([ErrorCodes.APPROVAL_TIMEOUT]), the phone after
     * [MAX_POLLS] in case the camera stops answering.
     */
    private suspend fun awaitApproval(bundle: PairingBundle, a: Association) {
        _step.value = PairStep.Approval(bundle.cameraName, bundle.checkCode, null)
        var polls = 0
        while (true) {
            when (val c = repo.pairConfirm(bundle)) {
                Confirmation.Approved -> break
                is Confirmation.Pending -> {
                    if (++polls > MAX_POLLS) {
                        fail(tr("Nobody approved"), tr("The camera didn't say yes in time. Nothing was saved."))
                        return
                    }
                    _step.value = PairStep.Approval(bundle.cameraName, bundle.checkCode, c.expiresInS)
                    delay(pollMs)
                }
            }
        }
        val saved = PairedCamera.from(bundle, a.id)
        store.save(saved)
        created = null // the pairing owns it now
        dropLink()
        session.reloadPairing()
        val kept = keepAssociation(saved)
        // One camera at a time: associations for an earlier pairing or attempts are stale.
        CdmAssociations.stale(link.associations(), kept.associationId, kept.bssid).forEach(link::disassociate)
        _step.value = PairStep.Done(bundle.cameraName)
    }

    /**
     * UI-6: the car triggers can start the link from the background only while Android holds a
     * CDM association with the camera. Pairing asked for it at the start (one system dialog); if
     * it is gone by now, ask once more while the camera is surely nearby. If that fails too, the
     * pairing stands and Settings offers it again ("Let the car start the connection").
     */
    private suspend fun keepAssociation(saved: PairedCamera): PairedCamera {
        if (link.hasAssociation(saved.bssid)) return saved
        _step.value = PairStep.Finding(exact = true)
        try {
            val again = link.associate(associationUi, AssociationTarget.Exact(saved.ssid, saved.bssid))
            if (PairingRules.bssidMatches(saved.bssid, again.bssid)) {
                val kept = saved.withAssociation(again.id)
                store.save(kept)
                session.reloadPairing()
                return kept
            }
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            // Cancelled or not found: paired all the same; Settings shows the row.
        }
        return saved
    }

    private fun failFor(e: CameraApiException) = when (e.code) {
        ErrorCodes.TOO_MANY_ATTEMPTS -> fail(tr("Too many wrong codes"), tr("The camera closed pairing. Press Pair a phone on the camera to start again."))
        ErrorCodes.PAIRING_CLOSED -> fail(tr("Pairing is closed"), tr("The code expired or the camera left pairing. Press Pair a phone on the camera to start again."))
        ErrorCodes.APPROVAL_PENDING -> fail(tr("The camera is busy"), tr("Another phone is waiting for the camera's Allow button. Try again in a minute."))
        ErrorCodes.PAIRING_DENIED -> fail(tr("Not allowed"), tr("Someone pressed Deny on the camera. Nothing was saved."))
        ErrorCodes.APPROVAL_TIMEOUT -> fail(tr("Nobody approved"), tr("Press Allow on the camera within a minute. Start pairing again on the camera."))
        ErrorCodes.RATE_LIMITED -> fail(tr("Too many tries"), tr("Wait a minute, then try again."))
        else -> fail(tr("Pairing failed"), e.message?.let(::trError) ?: e.code)
    }

    fun retry() {
        reset()
        _step.value = PairStep.Intro()
    }

    fun cancel() = retry()

    private fun reset() {
        job?.cancel()
        job = null
        dropLink()
        association = null
        discardCreated()
    }

    private fun fail(title: String, message: String) {
        dropLink()
        association = null
        discardCreated()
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
        discardCreated()
    }

    companion object {
        /** The camera's own limit is 60 s plus 30 s after *Approve* (API §3.2); a little more here. */
        const val MAX_POLLS = 95
    }
}
