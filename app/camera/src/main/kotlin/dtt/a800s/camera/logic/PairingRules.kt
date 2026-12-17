package dtt.a800s.camera.logic

import dtt.a800s.camera.DeviceInfo
import dtt.a800s.camera.Gps
import dtt.a800s.camera.GpsFix
import java.time.Duration
import java.time.Instant

/** Pairing and connection rules from PLAN §6, API §3 and CONTRACTS. */
object PairingRules {
    /**
     * The Companion Device Manager SSID filter. CDM matches with `Matcher.find()`, a substring
     * search, so it must be anchored (spikes/connect findings, CONTRACTS).
     */
    const val CDM_SSID_PATTERN = "^DTT-A800S-[0-9A-F]{4}$"
    private val SSID = Regex(CDM_SSID_PATTERN)

    /** Same semantics as CDM: `find()`. Anchors make it an exact match. */
    fun cdmMatches(ssid: String): Boolean = SSID.containsMatchIn(ssid)

    const val CODE_LENGTH = 6
    const val CODE_LIFETIME_S = 120
    const val MAX_ATTEMPTS = 5

    /** Keeps digits only, at most six. */
    fun normalizeCode(input: String): String = input.filter { it in '0'..'9' }.take(CODE_LENGTH)

    fun isCompleteCode(code: String): Boolean = code.length == CODE_LENGTH && code.all { it in '0'..'9' }

    private val MAC = Regex("^[0-9a-f]{2}(:[0-9a-f]{2}){5}$")

    /** Lowercase, colon-separated; null if it is not a MAC address. Accepts `-` separators and upper case. */
    fun normalizeBssid(s: String?): String? {
        val v = s?.trim()?.lowercase()?.replace('-', ':') ?: return null
        return v.takeIf { MAC.matches(it) }
    }

    /** A BSSID that can be pinned in a `WifiNetworkSpecifier`: not all-zero, not broadcast, not multicast. */
    fun isPinnableBssid(s: String?): Boolean {
        val v = normalizeBssid(s) ?: return false
        if (v == "00:00:00:00:00:00" || v == "ff:ff:ff:ff:ff:ff") return false
        val first = v.substring(0, 2).toInt(16)
        return first and 0x01 == 0
    }

    /** API §3.2 step 6: the bundle's BSSID must equal the CDM association's MAC, or pairing aborts. */
    fun bssidMatches(association: String?, bundle: String?): Boolean {
        val a = normalizeBssid(association) ?: return false
        return a == normalizeBssid(bundle)
    }

    /** The suffix the camera display shows (`DTT-A800S-7F2C` → `7F2C`). */
    fun suffix(ssid: String): String = ssid.substringAfterLast('-')
}

/** API §10.3 app policy: set the time on connect when `time_valid` is false, or off by > 2 s with no GPS fix. */
object TimeSyncPolicy {
    val MAX_SKEW: Duration = Duration.ofSeconds(2)

    fun shouldSet(device: DeviceInfo?, gps: Gps?, phoneNow: Instant): Boolean {
        if (device == null) return false
        if (!device.timeValid) return true
        val skew = Duration.between(device.time, phoneNow).abs()
        val hasFix = gps != null && (gps.fix == GpsFix.FIX_2D || gps.fix == GpsFix.FIX_3D)
        return skew > MAX_SKEW && !hasFix
    }
}
