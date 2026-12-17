package dtt.spike.connect

import android.app.Activity
import android.app.Application
import android.companion.AssociationInfo
import android.companion.AssociationRequest
import android.companion.CompanionDeviceManager
import android.companion.WifiDeviceFilter
import android.content.Intent
import android.content.IntentSender
import android.content.pm.PackageManager
import android.location.LocationManager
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
import android.os.SystemClock
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dtt.spike.connect.logic.Attempt
import dtt.spike.connect.logic.DEFAULT_NEUTRAL_URL
import dtt.spike.connect.logic.Event
import dtt.spike.connect.logic.Mac
import dtt.spike.connect.logic.Outcome
import dtt.spike.connect.logic.Passphrase
import dtt.spike.connect.logic.Probe
import dtt.spike.connect.logic.Security
import dtt.spike.connect.logic.Session
import dtt.spike.connect.logic.SsidMatch
import dtt.spike.connect.logic.Steps
import dtt.spike.connect.logic.WifiMath
import dtt.spike.connect.logic.obj
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import java.time.OffsetDateTime
import java.util.regex.Pattern

private const val REQUEST_TIMEOUT_MS = 60_000
private const val MAX_EVENTS = 1500

/**
 * Runs the spike steps and records everything into [session]. All callbacks are delivered on the
 * main thread (main Handler / main executor), so state is only touched from there.
 */
class SpikeViewModel(app: Application) : AndroidViewModel(app) {
    private val cm = app.getSystemService(ConnectivityManager::class.java)
    private val wm = app.getSystemService(WifiManager::class.java)
    private val cdm: CompanionDeviceManager? = app.getSystemService(CompanionDeviceManager::class.java)
    private val main = Handler(Looper.getMainLooper())
    private val t0 = SystemClock.elapsedRealtime()
    private fun now() = SystemClock.elapsedRealtime() - t0

    val session = Session(appVersion(app))

    /** Bumped on every change to [session], which is not itself observable. */
    var rev by mutableIntStateOf(0)
        private set

    private fun bump() {
        rev++
    }

    // ---- inputs ----
    var ssid by mutableStateOf("")
        private set
    /** Edited by a secure text field; never written to the report. */
    val passphraseState = TextFieldState()
    val passphrase: String get() = passphraseState.text.toString()
    var security by mutableStateOf(Security.WPA2)
    var cdmPattern by mutableStateOf("")
        private set
    private var cdmPatternEdited = false
    var singleDevice by mutableStateOf(true)
    var gatewayUrl by mutableStateOf("")
    var neutralUrl by mutableStateOf(DEFAULT_NEUTRAL_URL)
    var holdSeconds by mutableStateOf("10")

    var running by mutableStateOf<String?>(null)
        private set
    val stepStatus = mutableStateMapOf<String, String>()

    fun onSsidChange(v: String) {
        ssid = v
        if (!cdmPatternEdited) cdmPattern = if (v.isEmpty()) "" else SsidMatch.exactPatternFor(v)
    }

    fun onPatternChange(v: String) {
        cdmPattern = v
        cdmPatternEdited = true
    }

    // ---- activity lifecycle: a system dialog pauses our activity ----
    private var pausesSinceMark = 0
    private var stopsSinceMark = 0

    fun onLifecycle(event: String) {
        log("activity $event")
        if (event == "ON_PAUSE") pausesSinceMark++
        if (event == "ON_STOP") stopsSinceMark++
    }

    fun log(text: String) {
        session.events += Event(now(), text)
        if (session.events.size > MAX_EVENTS) session.events.removeAt(0)
        bump()
    }

    // ---- passive watchers (logging only) ----
    private var lastDefault = ""
    private val defaultCb = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = log("default network -> net $network")
        override fun onLost(network: Network) = log("default network lost: net $network")
        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            val d = Net.describe(network, caps).replace(Regex(" -?\\d+ MHz$"), "")
            if (d != lastDefault) {
                lastDefault = d
                log("default network caps: $d")
            }
        }
    }
    private val wifiCb = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) =
            log("wifi network up: ${Net.describe(cm, network)}; wifi networks now ${Net.wifiNetworkCount(cm)}")
        override fun onLost(network: Network) =
            log("wifi network down: net $network; wifi networks now ${Net.wifiNetworkCount(cm)}")
    }
    private var localOnlyFailureListener: Any? = null

    init {
        cm.registerDefaultNetworkCallback(defaultCb, main)
        cm.registerNetworkCallback(
            NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build(),
            wifiCb, main,
        )
        if (Build.VERSION.SDK_INT >= 34) {
            val l = WifiManager.LocalOnlyConnectionFailureListener { spec, reason ->
                log("local-only connection failure: ${failureName(reason)} for $spec")
            }
            wm.addLocalOnlyConnectionFailureListener(app.mainExecutor, l)
            localOnlyFailureListener = l
        }
        runDevice()
    }

    override fun onCleared() {
        activeCb?.let { unregisterQuietly(it) }
        unregisterQuietly(defaultCb)
        unregisterQuietly(wifiCb)
        if (Build.VERSION.SDK_INT >= 34) {
            (localOnlyFailureListener as? WifiManager.LocalOnlyConnectionFailureListener)
                ?.let { wm.removeLocalOnlyConnectionFailureListener(it) }
        }
    }

    // ---- step 1: device and capabilities ----
    fun runDevice() {
        val ctx = getApplication<Application>()
        val pm = ctx.packageManager
        session.model = "${Build.MANUFACTURER} ${Build.MODEL}"
        session.androidRelease = Build.VERSION.RELEASE
        session.sdkInt = Build.VERSION.SDK_INT
        session.device = obj {
            put("manufacturer", Build.MANUFACTURER)
            put("brand", Build.BRAND)
            put("model", Build.MODEL)
            put("device", Build.DEVICE)
            put("androidRelease", Build.VERSION.RELEASE)
            put("apiLevel", Build.VERSION.SDK_INT)
            if (Build.VERSION.SDK_INT >= 36) put("apiLevelFull", Build.VERSION.SDK_INT_FULL)
            put("securityPatch", Build.VERSION.SECURITY_PATCH)
            put("buildId", Build.ID)
            put("wifiMainlineModule", apexVersion(pm, "com.google.android.wifi") ?: apexVersion(pm, "com.android.wifi"))
            put("playSystemUpdate", packageVersion(pm, "com.google.android.modulemetadata"))
            put("appTargetSdk", ctx.applicationInfo.targetSdkVersion)
        }
        val def = cm.activeNetwork
        val defWifiFreq = def?.let { cm.getNetworkCapabilities(it) }
            ?.let { (it.transportInfo as? android.net.wifi.WifiInfo)?.frequency }?.takeIf { it > 0 }
        val lm = ctx.getSystemService(LocationManager::class.java)
        session.staLocalOnly = if (Build.VERSION.SDK_INT >= 31) wm.isStaConcurrencyForLocalOnlyConnectionsSupported else null
        session.capabilities = obj {
            put("wifiEnabled", wm.isWifiEnabled)
            put("is5GHzBandSupported", wm.is5GHzBandSupported)
            put("is6GHzBandSupported", if (Build.VERSION.SDK_INT >= 30) wm.is6GHzBandSupported else null)
            put("isStaApConcurrencySupported", if (Build.VERSION.SDK_INT >= 30) wm.isStaApConcurrencySupported else null)
            put("isStaConcurrencyForLocalOnlyConnectionsSupported", session.staLocalOnly)
            put("isMakeBeforeBreakWifiSwitchingSupported",
                if (Build.VERSION.SDK_INT >= 31) wm.isMakeBeforeBreakWifiSwitchingSupported else null)
            put("isStaConcurrencyForMultiInternetSupported",
                if (Build.VERSION.SDK_INT >= 33) wm.isStaConcurrencyForMultiInternetSupported else null)
            put("isDualBandSimultaneousSupported",
                if (Build.VERSION.SDK_INT >= 34) wm.isDualBandSimultaneousSupported else null)
            put("maxChannelsPerNetworkSpecifierRequest",
                if (Build.VERSION.SDK_INT >= 34) wm.maxNumberOfChannelsPerNetworkSpecifierRequest else null)
            put("companionDeviceSetupFeature", pm.hasSystemFeature(PackageManager.FEATURE_COMPANION_DEVICE_SETUP))
            put("locationServicesOn", lm?.isLocationEnabled)
            put("existingAssociations", existingAssociations())
            put("defaultNetworkAtCheck", Net.describe(cm, def))
            put("defaultNetworkIsWifi", Net.isWifi(cm, def))
            put("defaultWifiFrequencyMhz", defWifiFreq)
            put("defaultWifiBand", WifiMath.bandOf(defWifiFreq))
        }
        stepStatus[Steps.DEVICE] = "done"
        log("device/capabilities read: STA+STA local-only=${session.staLocalOnly}, default=${Net.describe(cm, def)}")
    }

    private fun apexVersion(pm: PackageManager, name: String): String? = try {
        @Suppress("DEPRECATION")
        val pi = pm.getPackageInfo(name, PackageManager.MATCH_APEX)
        "$name ${pi.versionName ?: ""} (${pi.longVersionCode})"
    } catch (_: Exception) {
        null
    }

    private fun packageVersion(pm: PackageManager, name: String): String? = try {
        @Suppress("DEPRECATION")
        pm.getPackageInfo(name, 0).versionName
    } catch (_: Exception) {
        null
    }

    private fun existingAssociations(): List<String> {
        val c = cdm ?: return emptyList()
        return if (Build.VERSION.SDK_INT >= 33) {
            c.myAssociations.map { "id=${it.id} mac=${it.deviceMacAddress} name=${it.displayName}" }
        } else {
            @Suppress("DEPRECATION") c.associations
        }
    }

    fun removeAssociations() {
        val c = cdm ?: return
        if (Build.VERSION.SDK_INT >= 33) {
            c.myAssociations.forEach { c.disassociate(it.id) }
        } else {
            @Suppress("DEPRECATION") c.associations.forEach { c.disassociate(it) }
        }
        log("removed all associations of this app; now: ${existingAssociations()}")
        stepStatus[Steps.PAIR] = "associations removed"
    }

    // ---- step 3: Companion Device Manager association ----
    private var pairStart = 0L

    fun associate(launch: (IntentSender) -> Unit) {
        val c = cdm
        if (c == null) {
            stepStatus[Steps.PAIR] = "no CompanionDeviceManager on this phone"
            return
        }
        SsidMatch.patternProblem(cdmPattern)?.let {
            stepStatus[Steps.PAIR] = "bad name pattern: $it"
            return
        }
        if (running != null) return
        val a = session.association
        a.outcome = "pending"
        a.error = null
        a.id = null
        a.mac = null
        a.ssid = null
        a.freqMhz = null
        a.scanCapabilities = null
        a.msToChooser = null
        a.msToResult = null
        a.pattern = cdmPattern
        a.singleDevice = singleDevice
        a.existingBefore = existingAssociations().size
        a.method = if (Build.VERSION.SDK_INT >= 33) "associate(request, executor, callback)" else "associate(request, callback, handler)"
        running = Steps.PAIR
        stepStatus[Steps.PAIR] = "scanning (pick the AP in the system dialog)"
        val filter = WifiDeviceFilter.Builder().setNamePattern(Pattern.compile(cdmPattern)).build()
        val request = AssociationRequest.Builder().addDeviceFilter(filter).setSingleDevice(singleDevice).build()
        pairStart = now()
        log("CDM associate: pattern=$cdmPattern singleDevice=$singleDevice anchored=${SsidMatch.isAnchored(cdmPattern)}")
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                c.associate(request, getApplication<Application>().mainExecutor, object : CompanionDeviceManager.Callback() {
                    override fun onAssociationPending(intentSender: IntentSender) {
                        a.msToChooser = now() - pairStart
                        log("CDM chooser ready after ${a.msToChooser} ms")
                        launch(intentSender)
                    }

                    override fun onAssociationCreated(associationInfo: AssociationInfo) {
                        a.id = associationInfo.id
                        associationInfo.deviceMacAddress?.let { a.mac = Mac.normalize(it.toString()) }
                        if (a.ssid == null) a.ssid = associationInfo.displayName?.toString()
                        log("CDM association created: id=${a.id} mac=${a.mac} name=${associationInfo.displayName}")
                        finishPair("associated")
                    }

                    override fun onFailure(error: CharSequence?) {
                        a.error = error?.toString()
                        log("CDM failure: $error")
                        finishPair("failed")
                    }
                })
            } else {
                c.associate(request, object : CompanionDeviceManager.Callback() {
                    @Deprecated("API 26-32 path")
                    override fun onDeviceFound(chooserLauncher: IntentSender) {
                        a.msToChooser = now() - pairStart
                        log("CDM chooser ready after ${a.msToChooser} ms")
                        launch(chooserLauncher)
                    }

                    override fun onFailure(error: CharSequence?) {
                        a.error = error?.toString()
                        log("CDM failure: $error")
                        finishPair("failed")
                    }
                }, main)
            }
        } catch (e: Exception) {
            a.error = e.toString()
            finishPair("error")
        }
    }

    /** Result of the system chooser activity. */
    @Suppress("DEPRECATION") // ScanResult.SSID, getParcelableExtra(String): fine on API 29-37
    fun onChooserResult(resultCode: Int, data: Intent?) {
        val a = session.association
        if (a.outcome != "pending" && a.outcome != "associated") return
        if (resultCode != Activity.RESULT_OK) {
            log("CDM chooser closed, resultCode=$resultCode")
            if (a.outcome == "pending") finishPair("cancelled")
            return
        }
        @Suppress("DEPRECATION")
        val device = data?.getParcelableExtra<android.os.Parcelable>(CompanionDeviceManager.EXTRA_DEVICE)
        (device as? ScanResult)?.let { sr ->
            @Suppress("DEPRECATION")
            a.ssid = sr.SSID
            a.freqMhz = sr.frequency
            a.scanCapabilities = sr.capabilities
            if (a.mac == null) a.mac = Mac.normalize(sr.BSSID)
            log("CDM chooser result: SSID=${sr.SSID} BSSID=${sr.BSSID} ${sr.frequency} MHz ${sr.capabilities}")
        }
        if (Build.VERSION.SDK_INT >= 33) {
            @Suppress("DEPRECATION")
            val info = data?.getParcelableExtra<AssociationInfo>(CompanionDeviceManager.EXTRA_ASSOCIATION)
            info?.let {
                a.id = it.id
                it.deviceMacAddress?.let { m -> a.mac = Mac.normalize(m.toString()) }
            }
        }
        if (a.outcome == "pending" && (Build.VERSION.SDK_INT < 33 || a.mac != null)) {
            finishPair(if (a.mac != null) "associated" else "chooser ok, no device")
        } else {
            bump()
        }
    }

    private fun finishPair(outcome: String) {
        val a = session.association
        a.outcome = outcome
        a.msToResult = now() - pairStart
        if (outcome == "associated") {
            if (ssid.isBlank()) a.ssid?.let { onSsidChange(it) }
            if (a.ssid != null && a.ssid != ssid) {
                log("warning: paired SSID '${a.ssid}' differs from the SSID field '$ssid'")
            }
            if (!Mac.isUsableBssid(a.mac)) log("warning: association MAC '${a.mac}' cannot be pinned as a BSSID")
        }
        stepStatus[Steps.PAIR] = buildString {
            append(outcome)
            a.mac?.let { append(", BSSID $it") }
            a.freqMhz?.let { append(", $it MHz (${WifiMath.bandOf(it)} ch ${WifiMath.channelOf(it)})") }
            a.error?.let { append(": $it") }
        }
        log("CDM result: $outcome after ${a.msToResult} ms; associations now ${existingAssociations()}")
        running = null
        bump()
    }

    // ---- connection steps ----
    fun runBaseline() = launchStep(Steps.BASELINE, pinned = false) {
        val a = connectOnce(Steps.BASELINE, "baseline", pinned = false, holdMs = 0, probes = false)
        if (a.outcome == Outcome.AVAILABLE) {
            a.notes += "Connected: the dialog was approved (or skipped). The system now remembers this " +
                "SSID for this app; uninstall and reinstall the app to rerun the sequence cleanly."
        }
    }

    fun runPinned() = launchStep(Steps.PINNED, pinned = true) {
        connectOnce(Steps.PINNED, "pinned", pinned = true, holdMs = holdMs(), probes = true)
    }

    fun runRepeat() = launchStep(Steps.REPEAT, pinned = true) {
        for (i in 1..3) {
            connectOnce(Steps.REPEAT, "repeat $i", pinned = true, holdMs = 3000, probes = true)
            delay(2000)
        }
    }

    fun runSsidOnly(step: String) = launchStep(step, pinned = false) {
        val n = if (step == Steps.SSID1) 1 else 2
        connectOnce(step, "ssid-only $n", pinned = false, holdMs = holdMs(), probes = true)
    }

    fun runBackground() = launchStep(Steps.BACKGROUND, pinned = true) {
        connectOnce(Steps.BACKGROUND, "background", pinned = true, holdMs = 60_000, probes = false)
    }

    fun answerDialog(a: Attempt, saw: Boolean) {
        a.userSawDialog = saw
        log("owner: ${a.label} ${if (saw) "showed" else "did not show"} a system dialog")
    }

    private fun holdMs(): Long = (holdSeconds.toLongOrNull() ?: 10L).coerceIn(0, 600) * 1000

    private fun precheck(pinned: Boolean): String? {
        if (ssid.isBlank()) return "Enter the test AP's SSID first."
        if (ssid.toByteArray().size > 32) return "SSID is longer than 32 bytes."
        Passphrase.problem(security, passphrase)?.let { if (security != Security.OPEN) return it }
        if (pinned && !Mac.isUsableBssid(session.association.mac)) return "Pair first (step 3): no BSSID to pin."
        return null
    }

    private fun launchStep(step: String, pinned: Boolean, block: suspend () -> Unit) {
        if (running != null) return
        precheck(pinned)?.let {
            stepStatus[step] = it
            return
        }
        running = step
        stepStatus[step] = "running"
        viewModelScope.launch {
            try {
                block()
                stepStatus[step] = "done"
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                stepStatus[step] = "error: $e"
                log("$step error: $e")
            } finally {
                running = null
                bump()
            }
        }
    }

    private var activeCb: ConnectivityManager.NetworkCallback? = null

    private fun buildSpecifier(bssid: String?): WifiNetworkSpecifier {
        val b = WifiNetworkSpecifier.Builder().setSsid(ssid)
        if (bssid != null) b.setBssid(MacAddress.fromString(bssid))
        when (security) {
            Security.WPA2 -> b.setWpa2Passphrase(passphrase)
            Security.WPA3 -> b.setWpa3Passphrase(passphrase)
            Security.OPEN -> Unit
        }
        return b.build()
    }

    /**
     * One request → (available | unavailable) → checks → hold → release cycle.
     * Never sets NET_CAPABILITY_INTERNET (AOSP rejects specifier requests that ask for it).
     */
    private suspend fun connectOnce(step: String, label: String, pinned: Boolean, holdMs: Long, probes: Boolean): Attempt {
        val bssid = if (pinned) session.association.mac else null
        val a = Attempt(step, label, pinned, ssid, bssid, security, now())
        session.attempts += a
        val before = cm.activeNetwork
        a.defaultBefore = Net.describe(cm, before)
        a.defaultIsWifiBefore = Net.isWifi(cm, before)
        if (a.defaultIsWifiBefore != true) {
            a.notes += "Default network was not Wi-Fi at the start: the STA+STA question cannot be answered by this attempt."
        }
        val spec = try {
            buildSpecifier(bssid)
        } catch (e: Exception) {
            a.outcome = Outcome.ERROR
            a.error = "specifier: $e"
            bump()
            return a
        }
        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .setNetworkSpecifier(spec)
            .build()
        val result = CompletableDeferred<Network?>()
        val lost = CompletableDeferred<Unit>()
        var holdStart = -1L
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                log("[$label] onAvailable net $network")
                result.complete(network)
            }

            override fun onUnavailable() {
                log("[$label] onUnavailable")
                result.complete(null)
            }

            override fun onLost(network: Network) {
                log("[$label] onLost net $network")
                if (holdStart >= 0 && a.lostDuringHoldAfterMs == null) {
                    a.lostDuringHoldAfterMs = now() - holdStart
                } else if (holdStart < 0 && a.outcome == Outcome.AVAILABLE && !lost.isCompleted) {
                    a.notes += "Link lost before release (outside the hold)."
                }
                lost.complete(Unit)
            }

            override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                Net.fillWifi(a, caps)
            }
        }
        pausesSinceMark = 0
        val start = now()
        log("[$label] requestNetwork ${if (pinned) "SSID '$ssid' + BSSID $bssid" else "SSID '$ssid' only"} ($security)")
        try {
            cm.requestNetwork(request, cb, main, REQUEST_TIMEOUT_MS)
            activeCb = cb
        } catch (e: Exception) {
            a.outcome = Outcome.ERROR
            a.error = "requestNetwork: $e"
            bump()
            return a
        }
        val net = withTimeoutOrNull(REQUEST_TIMEOUT_MS + 5_000L) { result.await() }
        a.activityPauses = pausesSinceMark
        if (net == null) {
            a.msToUnavailable = now() - start
            // requestNetwork's own timeout also ends in onUnavailable; tell it apart from a cancel.
            a.outcome = if (result.isCompleted && a.msToUnavailable!! < REQUEST_TIMEOUT_MS - 1_000) {
                Outcome.UNAVAILABLE
            } else {
                Outcome.TIMEOUT
            }
            release(cb)
            bump()
            return a
        }
        a.outcome = Outcome.AVAILABLE
        a.msToAvailable = now() - start
        a.network = net.toString()
        bump()

        delay(500) // let capabilities and link properties settle
        cm.getNetworkCapabilities(net)?.let {
            a.linkHasInternetCapability = it.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            Net.fillWifi(a, it)
        }
        cm.getLinkProperties(net)?.let {
            a.gateway = Net.gatewayOf(it)
            a.localAddress = Net.ipv4Of(it)
        }
        val during = cm.activeNetwork
        a.defaultDuring = Net.describe(cm, during)
        a.defaultIsAppLink = during == net
        a.keptDefaultNetwork = before != null && during == before && Net.isWifi(cm, during)
        a.wifiNetworksDuring = Net.wifiNetworkCount(cm)
        log("[$label] link ${a.freqMhz} MHz gw=${a.gateway}; default during=${a.defaultDuring}; wifi networks=${a.wifiNetworksDuring}")
        bump()

        if (probes) {
            val gwUrl = gatewayUrl.trim().ifEmpty { a.gateway?.let { "http://$it/" } ?: "" }
            if (gwUrl.isNotEmpty()) {
                probe(a, Probe(Session.PROBE_GATEWAY, "app link net $net", gwUrl), net)
            } else {
                a.notes += "No gateway in the link properties; set Gateway URL to probe the AP."
            }
            if (during != null && during != net) {
                probe(a, Probe(Session.PROBE_NEUTRAL_DEFAULT, "default net $during", neutralUrl), during)
            } else {
                a.notes += "No separate default network to probe."
            }
            probe(a, Probe(Session.PROBE_NEUTRAL_APP_LINK, "app link net $net", neutralUrl, expectFailure = true), net)
            probe(a, Probe(Session.PROBE_NEUTRAL_UNBOUND, "process default", neutralUrl), null)
        }

        if (holdMs > 0) {
            a.holdMs = holdMs
            stopsSinceMark = 0
            holdStart = now()
            log("[$label] holding the link for ${holdMs / 1000} s")
            withTimeoutOrNull(holdMs) { lost.await() }
            holdStart = -1
            if (stopsSinceMark > 0) a.notes += "App went to the background during the hold ($stopsSinceMark time(s))."
            a.defaultAfterHold = Net.describe(cm, cm.activeNetwork)
        }

        // Release, then time how long until the network is gone.
        val releasedAt = now()
        release(cb)
        log("[$label] released")
        val goneAt = withTimeoutOrNull(10_000) {
            while (cm.getNetworkCapabilities(net) != null) delay(100)
            now()
        }
        a.msToLostAfterRelease = goneAt?.let { it - releasedAt }
        if (goneAt == null) a.notes += "Network still present 10 s after release."
        delay(1000)
        a.defaultAfterRelease = Net.describe(cm, cm.activeNetwork)
        log("[$label] done; default after release=${a.defaultAfterRelease}")
        bump()
        return a
    }

    private suspend fun probe(a: Attempt, p: Probe, network: Network?) {
        a.probes += p
        Net.fetch(p, network)
        log("[${a.label}] probe '${p.name}': ${p.code ?: p.error} in ${p.ms} ms")
    }

    private fun release(cb: ConnectivityManager.NetworkCallback) {
        unregisterQuietly(cb)
        if (activeCb === cb) activeCb = null
    }

    private fun unregisterQuietly(cb: ConnectivityManager.NetworkCallback) {
        try {
            cm.unregisterNetworkCallback(cb)
        } catch (_: IllegalArgumentException) {
            // not registered (already released)
        }
    }

    // ---- report ----
    fun buildReport(): String {
        session.generatedAt = OffsetDateTime.now().toString()
        session.inputs = obj {
            put("ssid", ssid)
            put("security", security)
            put("cdmNamePattern", cdmPattern)
            put("cdmNamePatternAnchored", SsidMatch.isAnchored(cdmPattern))
            put("singleDevice", singleDevice)
            put("gatewayUrlOverride", gatewayUrl.ifBlank { null })
            put("neutralUrl", neutralUrl)
            put("holdSeconds", holdMs() / 1000)
            put("requestTimeoutMs", REQUEST_TIMEOUT_MS)
        }
        return session.shareText()
    }

    private fun failureName(reason: Int): String = when (reason) {
        1 -> "association"
        2 -> "authentication"
        3 -> "IP provisioning"
        4 -> "AP not found"
        5 -> "AP not responding"
        6 -> "rejected by user"
        else -> "unknown ($reason)"
    }

    private companion object {
        fun appVersion(app: Application): String = try {
            app.packageManager.getPackageInfo(app.packageName, 0).versionName ?: "?"
        } catch (_: Exception) {
            "?"
        }
    }
}
