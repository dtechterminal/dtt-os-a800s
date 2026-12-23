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

    /**
     * The CDM name pattern for exactly [ssid] (from the QR code): anchored and quoted, so an SSID
     * with regex characters (the stock `70mai_…` has none, but any SSID may) matches only itself.
     */
    fun exactSsidPattern(ssid: String): String = "^" + java.util.regex.Pattern.quote(ssid) + "$"

    /** The check code both the camera and the phone show while the camera asks for approval (API §3.3). */
    const val CHECK_CODE_LENGTH = 4

    /** Hotspot passphrases are 8–63 printable ASCII characters (WPA2). The fallback types it from the display. */
    fun isPassphrase(p: String): Boolean = p.length in 8..63 && p.all { it.code in 0x20..0x7e }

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

    /**
     * Whether one of this app's CDM associations ([associatedMacs]: `AssociationInfo.deviceMacAddress`
     * on API 33+, `getAssociations()` before) is the paired camera's hotspot [bssid]. A Wi-Fi
     * association records the AP's BSSID as its MAC. Malformed entries never match.
     */
    fun associationCovers(bssid: String?, associatedMacs: Collection<String?>): Boolean {
        val b = normalizeBssid(bssid) ?: return false
        return associatedMacs.any { normalizeBssid(it) == b }
    }

    /** The suffix the camera display shows (`DTT-A800S-7F2C` → `7F2C`; any SSID: its last 4 characters). */
    fun suffix(ssid: String): String = ssid.takeLast(4)
}

/**
 * API §10.3 app policy: set the time on connect when `time_valid` is false, or off by > 2 s with no GPS fix.
 * Also when the camera's UTC offset is not the phone's (a new camera, travel, daylight saving): the
 * camera's clock holds UTC, and its screen, clip names and video stamp add the offset it was last
 * given (CONTRACTS "Camera clock"), so a wrong offset shows and names a wrong local time.
 * And when the camera takes a country (`device.country` present) that is not the phone's: the time
 * carries it, and the camera's anti-flicker follows that country's mains (car test, 20 Dec 2026:
 * 60 Hz in India).
 */
object TimeSyncPolicy {
    val MAX_SKEW: Duration = Duration.ofSeconds(2)

    fun shouldSet(
        device: DeviceInfo?,
        gps: Gps?,
        phoneNow: Instant,
        phoneOffsetS: Int? = null,
        phoneCountry: String? = null,
    ): Boolean {
        if (device == null) return false
        if (!device.timeValid) return true
        if (phoneOffsetS != null && device.utcOffsetS != phoneOffsetS) return true
        if (phoneCountry != null && device.country != null && !device.country.equals(phoneCountry, ignoreCase = true)) return true
        val skew = Duration.between(device.time, phoneNow).abs()
        val hasFix = gps != null && (gps.fix == GpsFix.FIX_2D || gps.fix == GpsFix.FIX_3D)
        return skew > MAX_SKEW && !hasFix
    }
}

/** The phone's country for the camera's anti-flicker (API §10.3): the first usable candidate. */
object PhoneCountry {
    /**
     * [candidates] in order of trust: the mobile network's country (where the phone is), the SIM's,
     * the locale's. Upper-cased ISO 3166-1 alpha-2, or null when none is two letters.
     */
    fun pick(vararg candidates: String?): String? = candidates
        .map { it?.trim().orEmpty() }
        .firstOrNull { c -> c.length == 2 && c.all { it in 'a'..'z' || it in 'A'..'Z' } }
        ?.uppercase(java.util.Locale.ROOT)
}
