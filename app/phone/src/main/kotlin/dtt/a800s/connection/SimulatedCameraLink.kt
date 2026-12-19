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
    private val links = mutableMapOf<Long, MutableStateFlow<Boolean>>()
    private val associations = associated.toMutableSet()

    /** Removes the simulated association, as the user can in Android's settings. */
    fun dropAssociations() = synchronized(associations) { associations.clear() }

    /** Drop the current link, as if the camera went out of range. */
    fun dropAll() = links.values.forEach { it.value = true }

    override suspend fun associate(ui: AssociationUi, target: AssociationTarget): Association {
        delay(joinDelayMs)
        if (target is AssociationTarget.Exact && (target.ssid != camera.ssid || target.bssid != camera.bssid)) {
            throw LinkException(LinkException.Reason.NOT_FOUND, "No camera with that network nearby.")
        }
        if (!ui.confirmSimulated(camera.ssid)) throw LinkException(LinkException.Reason.CANCELLED, "No camera chosen.")
        val bssid = reportedBssid()
        synchronized(associations) { associations += bssid }
        return Association(1, camera.ssid, bssid)
    }

    /** How many times the app asked to join (tests: no retry storm). */
    @Volatile var joins = 0
        private set

    override suspend fun join(spec: JoinSpec): JoinedLink {
        joins++
        delay(joinDelayMs)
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

    override fun hasAssociation(bssid: String): Boolean =
        synchronized(associations) { PairingRules.associationCovers(bssid, associations) }
}
