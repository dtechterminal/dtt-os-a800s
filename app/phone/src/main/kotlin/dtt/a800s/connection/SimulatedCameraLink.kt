package dtt.a800s.connection

import dtt.a800s.camera.fake.FakeCameraRepository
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
) : CameraLink {
    private var nextHandle = 1000L
    private val links = mutableMapOf<Long, MutableStateFlow<Boolean>>()

    /** Drop the current link, as if the camera went out of range. */
    fun dropAll() = links.values.forEach { it.value = true }

    override suspend fun associate(ui: AssociationUi): Association {
        delay(joinDelayMs)
        if (!ui.confirmSimulated(camera.ssid)) throw LinkException(LinkException.Reason.CANCELLED, "No camera chosen.")
        return Association(1, camera.ssid, reportedBssid())
    }

    override suspend fun join(spec: JoinSpec): JoinedLink {
        delay(joinDelayMs)
        if (spec.ssid != camera.ssid) throw LinkException(LinkException.Reason.UNAVAILABLE, "No such network.")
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

    override fun forget(associationId: Int?) = Unit
}
