package dtt.a800s.connection

import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.camera.logic.PairingRules
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

/**
 * The emulator's link to the simulated camera. It shows an in-app stand-in for the CDM sheet,
 * "joins" after a short delay and hands out made-up network handles. It checks the same rules
 * as the real link (anchored SSID, pinnable BSSID), so the pairing flow behaves the same way.
 */
class SimulatedCameraLink(
    private val camera: FakeCameraRepository,
    private val joinDelayMs: Long = 600,
    /** Tests use this to simulate a camera whose BSSID changed between CDM and the bundle. */
    private val reportedBssid: () -> String = { camera.bssid },
    /**
     * BSSIDs the simulated CDM already holds. The app passes the stored pairing's, as it
     * re-introduces the pairing to the simulated camera (a real association survives restarts).
     */
    associated: Collection<String> = emptyList(),
) : CameraLink {
    private var nextHandle = 1000L

    private val radioState = MutableStateFlow(WifiRadio(enabled = true))
    override val radio: StateFlow<WifiRadio> = radioState

    /** STA+STA: the emulator and tests may flip it to see both notes. */
    override var keepsOtherWifi: Boolean = true

    /**
     * Makes every join fail with this Android 14+ reason (tests, emulator); null joins as usual.
     * A wrong passphrase without it fails as on Android 10–13: unavailable, no reason.
     */
    @Volatile var failJoinsWith: JoinFailure? = null

    /** The phone's Wi-Fi switched (tests, emulator): turning it off drops the link, as on a phone. */
    fun setRadio(r: WifiRadio) {
        radioState.value = r
        if (!r.enabled) dropAll()
    }
    private val links = mutableMapOf<Long, MutableStateFlow<Boolean>>()

    /** Like CDM: every association gets a new id, and nothing stops two for one camera. */
    private val held = associated.mapIndexed { i, b -> Association(i + 1, camera.ssid, b) }.toMutableList()
    private var nextId = held.size + 1

    /** Removes the simulated associations, as the user can in Android's settings. */
    fun dropAssociations() = synchronized(held) { held.clear() }

    /** Drop the current link, as if the camera went out of range. */
    fun dropAll() = links.values.forEach { it.value = true }

    override suspend fun associate(ui: AssociationUi, target: AssociationTarget): Association {
        delay(joinDelayMs)
        if (target is AssociationTarget.Exact && (target.ssid != camera.ssid || target.bssid != camera.bssid)) {
            throw LinkException(LinkException.Reason.NOT_FOUND, "No camera with that network nearby.")
        }
        if (target is AssociationTarget.Exact) {
            CdmAssociations.reusable(associations(), target)?.let { return it.copy(reused = true) }
        }
        if (!ui.confirmSimulated(camera.ssid)) throw LinkException(LinkException.Reason.CANCELLED, "No camera chosen.")
        val bssid = reportedBssid()
        return synchronized(held) { Association(nextId++, camera.ssid, bssid).also { held += it } }
    }

    /** How many times the app asked to join (tests: no retry storm). */
    @Volatile var joins = 0
        private set

    override suspend fun join(spec: JoinSpec): JoinedLink {
        joins++
        delay(joinDelayMs)
        failJoinsWith?.let { f ->
            val reason = if (f == JoinFailure.USER_REJECT) LinkException.Reason.CANCELLED else LinkException.Reason.UNAVAILABLE
            throw LinkException(reason, JoinFailureWords.message(f), f)
        }
        if (spec.ssid != camera.ssid) throw LinkException(LinkException.Reason.UNAVAILABLE, "No such network.")
        // A wrong passphrase looks like an unavailable network to the app (onUnavailable).
        if (spec.passphrase != camera.passphrase) throw LinkException(LinkException.Reason.UNAVAILABLE, "The camera's Wi-Fi is not available.")
        val handle = nextHandle++
        val lost = MutableStateFlow(false)
        links[handle] = lost
        return object : JoinedLink {
            override val networkHandle = handle
            override val lost: StateFlow<Boolean> = lost
        }
    }

    override fun release(link: JoinedLink) {
        links.remove(link.networkHandle)
    }

    override fun forget(associationId: Int?) = dropAssociations()

    override fun associations(): List<Association> = synchronized(held) { held.toList() }

    override fun disassociate(association: Association) {
        synchronized(held) { held.removeAll { it.id == association.id } }
    }

    override fun hasAssociation(bssid: String): Boolean =
        PairingRules.associationCovers(bssid, associations().map { it.bssid })
}
