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
    /** The phone's Wi-Fi: [ConnectionManager] waits instead of joining while it is off. */
    val radio: StateFlow<WifiRadio>

    /**
     * True when the phone keeps its own Wi-Fi while it is on the camera's hotspot (STA+STA for
     * local-only connections, `WifiManager.isStaConcurrencyForLocalOnlyConnectionsSupported`,
     * Android 12+). False on phones without it and on Android 10–11, where joining the camera
     * takes the phone off its other Wi-Fi and its internet moves to mobile data. Display only.
     */
    val keepsOtherWifi: Boolean

    /**
     * CDM association (API §3.2 step 3): exactly the SSID and BSSID from the QR code, or any DTT
     * camera for the typed fallback. For an exact target, an association this app already holds
     * for that camera is returned with [Association.reused] set, without asking again
     * ([CdmAssociations.reusable]). Throws [LinkException] on cancel or failure.
     */
    suspend fun associate(ui: AssociationUi, target: AssociationTarget): Association

    /**
     * This app's CDM associations. API 33+ gives ids and SSIDs; API 29–32 only the MAC addresses
     * (id null, SSID empty).
     */
    fun associations(): List<Association>

    /** Removes one of this app's associations; one that is already gone is ignored. */
    fun disassociate(association: Association)

    /**
     * Requests the camera's hotspot as an app-only network: SSID + pinned BSSID + passphrase (the
     * hotspot never runs open, UI-12). Suspends until `onAvailable`. The returned link's [JoinedLink.networkHandle] is handed
     * to the repository for socket binding. Throws [LinkException] on `onUnavailable` or timeout;
     * on Android 14+ as soon as Android reports why the join failed, with [LinkException.failure].
     */
    suspend fun join(spec: JoinSpec): JoinedLink

    fun release(link: JoinedLink)

    /** Removes this app's CDM association with the camera (unpair). */
    fun forget(associationId: Int?)

    /**
     * True when this app holds a CDM association for the hotspot [bssid]. Besides skipping the
     * Wi-Fi prompt, the association (with `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND`)
     * is what lets the car triggers start [CameraConnectionService] from the background (UI-6).
     */
    fun hasAssociation(bssid: String): Boolean
}

/** A CDM association. [reused]: [CameraLink.associate] returned one the app already held. */
data class Association(val id: Int?, val ssid: String, val bssid: String, val reused: Boolean = false)

/** Which camera the CDM chooser looks for. */
sealed interface AssociationTarget {
    /** From the QR code: exactly this SSID and BSSID (any SSID, also the stock one in Phase 1). */
    data class Exact(val ssid: String, val bssid: String) : AssociationTarget

    /** The typed fallback: any camera named `DTT-A800S-XXXX`; the user picks the suffix the display shows. */
    data object AnyDtt : AssociationTarget
}

class JoinSpec(
    val ssid: String,
    val bssid: String,
    val passphrase: String,
    val security: HotspotSecurity,
    val timeoutMs: Int = 30_000,
) {
    override fun toString() = "JoinSpec($ssid, $bssid, ${security.wire}, passphrase=<redacted>)"
}

interface JoinedLink {
    /** `android.net.Network.getNetworkHandle()`. */
    val networkHandle: Long

    /** True once the network is lost (camera off, out of range, user disconnected it). */
    val lost: StateFlow<Boolean>
}

class LinkException(
    val reason: Reason,
    message: String,
    /** Android's reason for a failed join (Android 14+), else null. */
    val failure: JoinFailure? = null,
) : Exception(message) {
    enum class Reason { CANCELLED, NOT_FOUND, UNAVAILABLE, TIMEOUT, NOT_SUPPORTED, BAD_DEVICE }
}

/** How a link asks the UI to show the CDM chooser. The pairing view model implements it. */
interface AssociationUi {
    /** Launch the system chooser [sender] and return its activity result. */
    suspend fun launchSystemChooser(sender: IntentSender): ChooserResult

    /** The simulated link's stand-in for the system sheet ("Allow DTT Dashcam to manage …?"). True = Allow. */
    suspend fun confirmSimulated(deviceName: String): Boolean
}

data class ChooserResult(val resultCode: Int, val data: Intent?)
