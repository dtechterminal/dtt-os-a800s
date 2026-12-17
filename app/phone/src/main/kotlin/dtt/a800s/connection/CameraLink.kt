package dtt.a800s.connection

import android.content.Intent
import android.content.IntentSender
import dtt.a800s.camera.HotspotSecurity
import kotlinx.coroutines.flow.StateFlow

/**
 * The phone side of PLAN §6: Companion Device Manager pairing and the app-only Wi-Fi link
 * (`WifiNetworkSpecifier`). [AndroidCameraLink] is the real one; [SimulatedCameraLink] stands in
 * for it in the emulator, where there is no camera hotspot to find.
 */
interface CameraLink {
    /** CDM association with the anchored SSID filter (API §3.2 step 2). Throws [LinkException] on cancel or failure. */
    suspend fun associate(ui: AssociationUi): Association

    /**
     * Requests the camera's hotspot as an app-only network: SSID + pinned BSSID (+ passphrase unless
     * open). Suspends until `onAvailable`. The returned link's [JoinedLink.networkHandle] is handed
     * to the repository for socket binding. Throws [LinkException] on `onUnavailable` or timeout.
     */
    suspend fun join(spec: JoinSpec): JoinedLink

    fun release(link: JoinedLink)

    /** Removes this app's CDM association with the camera (unpair). */
    fun forget(associationId: Int?)
}

data class Association(val id: Int?, val ssid: String, val bssid: String)

data class JoinSpec(
    val ssid: String,
    val bssid: String,
    /** Null for the open network during the pairing window (API §3.1 A). */
    val passphrase: String?,
    val security: HotspotSecurity,
    val timeoutMs: Int = 30_000,
)

interface JoinedLink {
    /** `android.net.Network.getNetworkHandle()`. */
    val networkHandle: Long

    /** True once the network is lost (camera off, out of range, user disconnected it). */
    val lost: StateFlow<Boolean>
}

class LinkException(val reason: Reason, message: String) : Exception(message) {
    enum class Reason { CANCELLED, NOT_FOUND, UNAVAILABLE, TIMEOUT, NOT_SUPPORTED, BAD_DEVICE }
}

/** How a link asks the UI to show the CDM chooser. The pairing view model implements it. */
interface AssociationUi {
    /** Launch the system chooser [sender] and return its activity result. */
    suspend fun launchSystemChooser(sender: IntentSender): ChooserResult

    /** The simulated link's stand-in for the system sheet ("Allow DTT to manage …?"). True = Allow. */
    suspend fun confirmSimulated(deviceName: String): Boolean
}

data class ChooserResult(val resultCode: Int, val data: Intent?)
