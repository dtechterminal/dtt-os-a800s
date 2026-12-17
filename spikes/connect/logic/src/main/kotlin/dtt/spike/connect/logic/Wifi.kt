package dtt.spike.connect.logic

import java.util.regex.Pattern
import java.util.regex.PatternSyntaxException

/** The camera hotspot SSID from docs/CONTRACTS.md: `DTT-A800S-XXXX`, last 4 hex of the Wi-Fi MAC. */
const val CAMERA_SSID_PATTERN = "^DTT-A800S-[0-9A-F]{4}$"

/** Neutral connectivity endpoint Android itself uses for captive-portal checks (HTTP 204, empty body). */
const val DEFAULT_NEUTRAL_URL = "http://connectivitycheck.gstatic.com/generate_204"

enum class Security { OPEN, WPA2, WPA3 }

object WifiMath {
    /** Band label for a centre frequency in MHz, or null when unknown. */
    fun bandOf(freqMhz: Int?): String? = when {
        freqMhz == null || freqMhz <= 0 -> null
        freqMhz in 2400..2500 -> "2.4 GHz"
        freqMhz in 4900..5899 -> "5 GHz"
        freqMhz in 5925..7125 -> "6 GHz"
        freqMhz in 58000..71000 -> "60 GHz"
        else -> null
    }

    /** IEEE channel number for a centre frequency in MHz, or null when unknown. */
    fun channelOf(freqMhz: Int?): Int? = when {
        freqMhz == null || freqMhz <= 0 -> null
        freqMhz == 2484 -> 14
        freqMhz in 2412..2472 -> (freqMhz - 2407) / 5
        freqMhz in 4900..5899 -> (freqMhz - 5000) / 5
        freqMhz == 5935 -> 2
        freqMhz in 5950..7125 -> (freqMhz - 5950) / 5
        freqMhz in 58320..70200 -> (freqMhz - 56160) / 2160
        else -> null
    }

    /** True for 5180–5240 MHz, the only 5 GHz range in the A800S FCC grant (channels 36–48). */
    fun inCameraUnii1(freqMhz: Int?): Boolean = freqMhz != null && freqMhz in 5170..5250
}

object SsidMatch {
    private val REGEX_META = "\\^$.|?*+()[]{}".toSet()

    /** Escapes regex metacharacters so [ssid] matches literally (readable, unlike \Q..\E). */
    fun escapeRegex(ssid: String): String = buildString {
        for (c in ssid) {
            if (c in REGEX_META) append('\\')
            append(c)
        }
    }

    /** An anchored CDM name pattern that matches exactly [ssid]. */
    fun exactPatternFor(ssid: String): String = "^" + escapeRegex(ssid) + "$"

    /** Null when [pattern] compiles, else the error message. */
    fun patternProblem(pattern: String): String? {
        if (pattern.isEmpty()) return "Pattern is empty: it would match every network."
        return try {
            Pattern.compile(pattern)
            null
        } catch (e: PatternSyntaxException) {
            e.description ?: "invalid pattern"
        }
    }

    /**
     * Mirrors how CompanionDeviceManager's WifiDeviceFilter matches a scan result:
     * `namePattern.matcher(ssid).find()` (AOSP BluetoothDeviceFilterUtils.matchesName), i.e. a
     * substring search unless the pattern is anchored with ^ and $.
     */
    fun cdmFilterMatches(pattern: String, ssid: String?): Boolean =
        ssid != null && Pattern.compile(pattern).matcher(ssid).find()

    /** True when [pattern] contains both ^ and $ anchors (otherwise CDM does a substring match). */
    fun isAnchored(pattern: String): Boolean = pattern.startsWith("^") && pattern.endsWith("$")
}

object Mac {
    private val HEX2 = Regex("[0-9a-fA-F]{2}")

    /** Normalises `AA-BB-..` / `aa:bb:..` to lowercase colon form, or null when not a MAC. */
    fun normalize(s: String?): String? {
        if (s == null) return null
        val parts = s.trim().split(':', '-')
        if (parts.size != 6 || parts.any { !HEX2.matches(it) }) return null
        return parts.joinToString(":") { it.lowercase() }
    }

    /** A BSSID a WifiNetworkSpecifier can pin: unicast, not all-zero, not broadcast. */
    fun isUsableBssid(s: String?): Boolean {
        val m = normalize(s) ?: return false
        if (m == "00:00:00:00:00:00" || m == "ff:ff:ff:ff:ff:ff") return false
        val firstOctet = m.substring(0, 2).toInt(16)
        return firstOctet and 0x01 == 0
    }
}

object Passphrase {
    /** Null when usable with WifiNetworkSpecifier for [security], else why not. */
    fun problem(security: Security, p: String): String? = when (security) {
        Security.OPEN -> if (p.isNotEmpty()) "Open network selected: the passphrase will be ignored." else null
        Security.WPA2 -> when {
            p.any { it.code !in 0x20..0x7e } -> "WPA2 passphrase must be printable ASCII."
            // The specifier always quotes the passphrase, so a 64-hex raw PSK is not accepted.
            p.length !in 8..63 -> "WPA2 passphrase must be 8–63 characters."
            else -> null
        }
        Security.WPA3 -> when {
            p.isEmpty() -> "WPA3 needs a passphrase."
            p.any { it.code !in 0x20..0x7e } -> "WPA3 passphrase must be printable ASCII."
            else -> null
        }
    }
}
