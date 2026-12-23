package dtt.a800s.connection

import android.app.Activity
import android.companion.AssociationInfo
import android.companion.AssociationRequest
import android.companion.CompanionDeviceManager
import android.companion.WifiDeviceFilter
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.IntentSender
import android.net.ConnectivityManager
import android.net.MacAddress
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.ScanResult
import android.net.wifi.WifiManager
import android.net.wifi.WifiNetworkSpecifier
import android.os.Build
import android.os.Handler
import android.os.Looper
import androidx.annotation.RequiresApi
import androidx.core.content.ContextCompat
import dtt.a800s.camera.HotspotSecurity
import dtt.a800s.camera.logic.PairingRules
import dtt.a800s.data.CarDevice
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.suspendCancellableCoroutine
import java.net.Inet4Address
import java.net.NetworkInterface
import java.util.regex.Pattern
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

/**
 * The real link (PLAN §6, spikes/connect findings). Untested on hardware: it needs a phone and a
 * camera running `netd` (or a 5 GHz AP named like one).
 *
 * - CDM association with a `WifiDeviceFilter` for exactly the SSID and BSSID from the pairing QR
 *   code (one device, so the chooser only asks to confirm it), or, for the typed fallback,
 *   `^DTT-A800S-[0-9A-F]{4}$` (anchored: CDM uses `find()`). The association records the AP's
 *   BSSID as the device MAC.
 * - `WifiNetworkSpecifier` with the SSID *and the pinned BSSID*: only such requests can skip the
 *   system dialog through the CDM association (AOSP `WifiNetworkFactory`; Android 11+, none on 10).
 * - No `NET_CAPABILITY_INTERNET` (a specifier request must not ask for it), no `setBand()`.
 * - The request must come from a foreground app or foreground service ([CameraConnectionService]).
 * - STA+STA (phone keeps its own Wi-Fi) needs targetSdk ≥ 31 and phone support; otherwise the link
 *   takes the primary STA and the phone's internet moves to mobile data ([keepsOtherWifi]).
 * - Android 14+: a `LocalOnlyConnectionFailureListener` for the duration of each join says why
 *   a join failed ([JoinFailure]); the join then fails at once instead of at the 30 s timeout.
 * - [car]: the car's Bluetooth association ([CarPresence]) is this app's too, but never the
 *   camera link's: [associations], [forget] and [disassociate] leave it alone.
 */
class AndroidCameraLink(
    private val context: Context,
    private val car: () -> CarDevice? = { null },
) : CameraLink {
    private val cm = context.getSystemService(ConnectivityManager::class.java)
    private val cdm: CompanionDeviceManager? = context.getSystemService(CompanionDeviceManager::class.java)
    private val main = Handler(Looper.getMainLooper())
    private val active = mutableMapOf<Long, ConnectivityManager.NetworkCallback>()
    private val wifi: WifiManager? = context.getSystemService(WifiManager::class.java)

    private val radioState = MutableStateFlow(readRadio(null))
    override val radio: StateFlow<WifiRadio> = radioState

    override val keepsOtherWifi: Boolean
        get() = Build.VERSION.SDK_INT >= 31 && runCatching { wifi?.isStaConcurrencyForLocalOnlyConnectionsSupported == true }.getOrDefault(false)

    init {
        // Wi-Fi on/off is sticky; the hotspot's state is not (HotspotDetect), so it starts as a guess.
        val filter = IntentFilter().apply {
            addAction(WifiManager.WIFI_STATE_CHANGED_ACTION)
            addAction(HotspotDetect.ACTION_AP_STATE)
        }
        ContextCompat.registerReceiver(context, object : BroadcastReceiver() {
            override fun onReceive(c: Context, intent: Intent) {
                radioState.value = readRadio(intent).also { if (it != radioState.value) AppLog.i(TAG, "radio $it") }
            }
        }, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
    }

    private fun readRadio(intent: Intent?): WifiRadio {
        val on = wifi?.isWifiEnabled != false
        val ap = intent?.takeIf { it.action == HotspotDetect.ACTION_AP_STATE }
            ?.let { HotspotDetect.fromApState(it.getIntExtra(HotspotDetect.EXTRA_AP_STATE, -1)) }
        return WifiRadio(on, ap ?: HotspotDetect.fromInterfaces(on, ipv4Interfaces()))
    }

    private fun ipv4Interfaces(): List<String> = runCatching {
        NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
            .filter { it.isUp && it.inetAddresses.toList().any { a -> a is Inet4Address } }
            .map { it.name }
    }.getOrDefault(emptyList())

    override suspend fun associate(ui: AssociationUi, target: AssociationTarget): Association {
        val c = cdm ?: throw LinkException(LinkException.Reason.NOT_SUPPORTED, tr("This phone has no Companion Device Manager."))
        val (filter, single) = when (target) {
            is AssociationTarget.Exact -> {
                if (!PairingRules.isPinnableBssid(target.bssid)) throw LinkException(LinkException.Reason.BAD_DEVICE, tr("BSSID {0} cannot be pinned.", target.bssid))
                // CDM would add another association for the same camera (A31): reuse the one held.
                CdmAssociations.reusable(associations(), target)?.let { held ->
                    AppLog.i(TAG, "reusing association ${held.id}")
                    return held.copy(ssid = held.ssid.ifEmpty { target.ssid }, reused = true)
                }
                val b = WifiDeviceFilter.Builder().setNamePattern(Pattern.compile(PairingRules.exactSsidPattern(target.ssid)))
                // Android 10 has no BSSID filter: the exact SSID only, and the view model refuses an
                // association whose BSSID differs from the QR code.
                if (Build.VERSION.SDK_INT >= 30) b.setBssid(MacAddress.fromString(target.bssid))
                b.build() to true
            }
            AssociationTarget.AnyDtt -> WifiDeviceFilter.Builder().setNamePattern(Pattern.compile(PairingRules.CDM_SSID_PATTERN)).build() to false
        }
        val request = AssociationRequest.Builder().addDeviceFilter(filter).setSingleDevice(single).build()
        val a = if (Build.VERSION.SDK_INT >= 33) associate33(c, request, ui) else associateLegacy(c, request, ui)
        return if (a.ssid.isEmpty() && target is AssociationTarget.Exact) a.copy(ssid = target.ssid) else a
    }

    @RequiresApi(33)
    private suspend fun associate33(c: CompanionDeviceManager, request: AssociationRequest, ui: AssociationUi): Association {
        val info = c.associateWithChooser(context, request, ui, tr("No camera chosen."))
        val mac = PairingRules.normalizeBssid(info.deviceMacAddress?.toString())
            ?: throw LinkException(LinkException.Reason.BAD_DEVICE, tr("The association has no BSSID."))
        val ssid = info.displayName?.toString().orEmpty()
        return Association(info.id, ssid, mac)
    }

    @Suppress("DEPRECATION") // The API 29–32 path: Handler callback and EXTRA_DEVICE.
    private suspend fun associateLegacy(c: CompanionDeviceManager, request: AssociationRequest, ui: AssociationUi): Association {
        val sender = suspendCancellableCoroutine { cont ->
            c.associate(request, object : CompanionDeviceManager.Callback() {
                @Deprecated("API 29–32 path")
                override fun onDeviceFound(chooserLauncher: IntentSender) {
                    if (cont.isActive) cont.resume(chooserLauncher)
                }

                override fun onFailure(error: CharSequence?) {
                    if (cont.isActive) cont.resumeWithException(LinkException(LinkException.Reason.NOT_FOUND, error?.toString() ?: tr("No camera found.")))
                }
            }, main)
        }
        val result = ui.launchSystemChooser(sender)
        if (result.resultCode != Activity.RESULT_OK) throw LinkException(LinkException.Reason.CANCELLED, tr("No camera chosen."))
        val sr = result.data?.getParcelableExtra<ScanResult>(CompanionDeviceManager.EXTRA_DEVICE)
            ?: throw LinkException(LinkException.Reason.BAD_DEVICE, tr("The chooser returned no device."))
        val mac = PairingRules.normalizeBssid(sr.BSSID) ?: throw LinkException(LinkException.Reason.BAD_DEVICE, tr("Bad BSSID."))
        return Association(null, sr.SSID, mac)
    }

    override suspend fun join(spec: JoinSpec): JoinedLink {
        if (!PairingRules.isPinnableBssid(spec.bssid)) throw LinkException(LinkException.Reason.BAD_DEVICE, tr("BSSID {0} cannot be pinned.", spec.bssid))
        val b = WifiNetworkSpecifier.Builder()
            .setSsid(spec.ssid)
            .setBssid(MacAddress.fromString(spec.bssid))
        when (spec.security) {
            HotspotSecurity.WPA3_SAE -> b.setWpa3Passphrase(spec.passphrase)
            // A WPA3 transition-mode AP also accepts WPA2 clients, so WPA2 covers both of these.
            HotspotSecurity.WPA2_PSK, HotspotSecurity.WPA3_SAE_TRANSITION -> b.setWpa2Passphrase(spec.passphrase)
        }
        val specifier = b.build()
        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .setNetworkSpecifier(specifier)
            .build()
        val lost = MutableStateFlow(false)
        val available = CompletableDeferred<Network>()
        // After onUnavailable (the request's timeout) Android has already removed the request:
        // unregistering again only logs "NetworkCallback was already unregistered".
        val released = java.util.concurrent.atomic.AtomicBoolean(false)
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                available.complete(network)
            }

            override fun onUnavailable() {
                released.set(true)
                available.completeExceptionally(LinkException(LinkException.Reason.UNAVAILABLE, tr("The camera's Wi-Fi is not available.")))
            }

            override fun onLost(network: Network) {
                lost.value = true
            }
        }
        // Android 14+: why a join failed, for this join only (the listener is removed below).
        val failures = if (Build.VERSION.SDK_INT >= 34) addFailureListener(specifier, available) else null
        val network = try {
            cm.requestNetwork(request, cb, main, spec.timeoutMs)
            available.await()
        } catch (e: Throwable) {
            if (!released.get()) runCatching { cm.unregisterNetworkCallback(cb) }
            throw e
        } finally {
            if (failures != null && Build.VERSION.SDK_INT >= 34) runCatching { wifi?.removeLocalOnlyConnectionFailureListener(failures) }
        }
        val handle = network.networkHandle
        synchronized(active) { active[handle] = cb }
        AppLog.i(TAG, "link up: net $network handle=$handle")
        return object : JoinedLink {
            override val networkHandle = handle
            override val lost: StateFlow<Boolean> = lost
        }
    }

    @RequiresApi(34)
    private fun addFailureListener(specifier: WifiNetworkSpecifier, available: CompletableDeferred<Network>): WifiManager.LocalOnlyConnectionFailureListener? {
        val w = wifi ?: return null
        val listener = WifiManager.LocalOnlyConnectionFailureListener { failed, status ->
            // Android reports only this app's requests, and the listener lives for this join
            // only. WifiNetworkSpecifier has no getters, and the copy reported back may be a
            // redacted one, so a mismatch is logged rather than ignored.
            val f = JoinFailure.fromStatus(status)
            AppLog.i(TAG, "join failed: $f ($status)" + if (failed == specifier) "" else " (reported for an unequal specifier)")
            val reason = if (f == JoinFailure.USER_REJECT) LinkException.Reason.CANCELLED else LinkException.Reason.UNAVAILABLE
            available.completeExceptionally(LinkException(reason, JoinFailureWords.message(f), f))
        }
        return runCatching { w.addLocalOnlyConnectionFailureListener(context.mainExecutor, listener); listener }
            .onFailure { AppLog.w(TAG, "no failure listener: ${it.message}") }
            .getOrNull()
    }

    override fun release(link: JoinedLink) {
        val cb = synchronized(active) { active.remove(link.networkHandle) } ?: return
        runCatching { cm.unregisterNetworkCallback(cb) }
    }

    override fun forget(associationId: Int?) {
        val c = cdm ?: return
        // An association the user already removed in system settings throws; unpairing must not.
        // Never the car's Bluetooth association (CarPresence): that is the owner's separate choice.
        val carDevice = car()
        if (Build.VERSION.SDK_INT >= 33) {
            if (associationId != null && associationId != carDevice?.associationId) runCatching { c.disassociate(associationId) }
            else if (associationId == null) {
                c.myAssociations.filter { it.id != carDevice?.associationId }.forEach { runCatching { c.disassociate(it.id) } }
            }
        } else {
            val carMac = PairingRules.normalizeBssid(carDevice?.address)
            @Suppress("DEPRECATION")
            c.associations.filter { carMac == null || PairingRules.normalizeBssid(it) != carMac }.forEach { runCatching { c.disassociate(it) } }
        }
    }

    override fun hasAssociation(bssid: String): Boolean =
        PairingRules.associationCovers(bssid, associations().map { it.bssid })

    override fun associations(): List<Association> {
        val c = cdm ?: return emptyList()
        return CarAssociations.withoutCar(allAssociations(c), car())
    }

    private fun allAssociations(c: CompanionDeviceManager): List<Association> {
        return runCatching {
            if (Build.VERSION.SDK_INT >= 33) {
                c.myAssociations.mapNotNull { info ->
                    PairingRules.normalizeBssid(info.deviceMacAddress?.toString())
                        ?.let { Association(info.id, info.displayName?.toString().orEmpty(), it) }
                }
            } else {
                @Suppress("DEPRECATION")
                c.associations.mapNotNull { mac -> PairingRules.normalizeBssid(mac)?.let { Association(null, "", it) } }
            }
        }.getOrDefault(emptyList())
    }

    override fun disassociate(association: Association) {
        val c = cdm ?: return
        if (CarAssociations.withoutCar(listOf(association), car()).isEmpty()) return
        // One the user already removed in system settings throws; that is fine here.
        runCatching {
            val id = association.id
            if (Build.VERSION.SDK_INT >= 33 && id != null) {
                c.disassociate(id)
            } else if (Build.VERSION.SDK_INT < 33) {
                @Suppress("DEPRECATION") c.disassociate(association.bssid)
            }
        }
        AppLog.i(TAG, "removed association ${association.id}")
    }

    private companion object {
        const val TAG = "DttLink"
    }
}

/**
 * CDM association with Android's chooser (API 33+), shared by the camera ([AndroidCameraLink])
 * and the car ([AndroidCarPresence]). Throws [LinkException]: CANCELLED when the user backs out,
 * NOT_FOUND when CDM reports a failure (nothing found, timeout).
 */
@RequiresApi(33)
internal suspend fun CompanionDeviceManager.associateWithChooser(
    context: Context,
    request: AssociationRequest,
    ui: AssociationUi,
    cancelled: String,
): AssociationInfo {
    val created = CompletableDeferred<AssociationInfo>()
    val chooser = CompletableDeferred<IntentSender>()
    associate(request, context.mainExecutor, object : CompanionDeviceManager.Callback() {
        override fun onAssociationPending(intentSender: IntentSender) {
            chooser.complete(intentSender)
        }

        override fun onAssociationCreated(associationInfo: AssociationInfo) {
            created.complete(associationInfo)
        }

        override fun onFailure(error: CharSequence?) {
            val e = LinkException(LinkException.Reason.NOT_FOUND, error?.toString() ?: tr("Association failed."))
            chooser.completeExceptionally(e)
            created.completeExceptionally(e)
        }
    })
    val result = ui.launchSystemChooser(chooser.await())
    if (result.resultCode != Activity.RESULT_OK) throw LinkException(LinkException.Reason.CANCELLED, cancelled)
    return created.await()
}

