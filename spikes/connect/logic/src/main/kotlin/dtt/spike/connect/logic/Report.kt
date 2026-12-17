package dtt.spike.connect.logic

/** Step ids, in test order. The README results table refers to these. */
object Steps {
    const val DEVICE = "device"
    const val BASELINE = "baseline"
    const val PAIR = "pair"
    const val PINNED = "pinned"
    const val REPEAT = "repeat"
    const val SSID1 = "ssid1"
    const val SSID2 = "ssid2"
    const val BACKGROUND = "background"
}

data class Event(val tMs: Long, val text: String) {
    override fun toString() = "+${tMs}ms $text"
}

/** One HTTP GET made through a specific network. */
class Probe(
    val name: String,
    val via: String,
    val url: String,
    val expectFailure: Boolean = false,
) {
    var code: Int? = null
    var ms: Long? = null
    var bytes: Int? = null
    var error: String? = null

    /** Got any HTTP response (status code), i.e. the path works. */
    val reached: Boolean get() = code != null

    fun toJV(): JV = obj {
        put("name", name)
        put("via", via)
        put("url", url)
        put("httpCode", code)
        put("ms", ms)
        putIfNotNull("bytes", bytes)
        putIfNotNull("error", error)
        if (expectFailure) put("expected", "failure (no internet on the app-only link)")
    }
}

enum class Outcome { PENDING, AVAILABLE, UNAVAILABLE, TIMEOUT, ERROR }

/** One ConnectivityManager.requestNetwork() with a WifiNetworkSpecifier, from request to release. */
class Attempt(
    val step: String,
    val label: String,
    /** True when the specifier pins the BSSID (SSID + BSSID): the only shape the CDM bypass checks. */
    val pinned: Boolean,
    val ssid: String,
    val bssid: String?,
    val security: Security,
    val startedAtMs: Long,
) {
    var outcome = Outcome.PENDING
    var error: String? = null
    var msToAvailable: Long? = null
    var msToUnavailable: Long? = null

    /** Times our activity was paused between the request and its result: a system dialog took focus. */
    var activityPauses = 0

    /** The owner's answer to "did a system dialog appear?"; null until answered. */
    var userSawDialog: Boolean? = null

    var network: String? = null
    var freqMhz: Int? = null
    var rssi: Int? = null
    var linkSpeedMbps: Int? = null
    var wifiStandard: String? = null
    var gateway: String? = null
    var localAddress: String? = null
    var linkHasInternetCapability: Boolean? = null

    var defaultBefore: String? = null
    var defaultIsWifiBefore: Boolean? = null
    var defaultDuring: String? = null
    var defaultAfterHold: String? = null
    var defaultAfterRelease: String? = null

    /** Default network is the same handle as before the request and still Wi-Fi. */
    var keptDefaultNetwork: Boolean? = null

    /** Default network moved to the requested (app-only) network. Should never happen. */
    var defaultIsAppLink: Boolean? = null
    var wifiNetworksDuring: Int? = null

    val probes = mutableListOf<Probe>()

    var holdMs: Long? = null
    var lostDuringHoldAfterMs: Long? = null
    var msToLostAfterRelease: Long? = null
    val notes = mutableListOf<String>()

    fun dialogVerdict(): String = Verdict.dialog(activityPauses > 0, userSawDialog)

    fun probe(name: String): Probe? = probes.firstOrNull { it.name == name }

    fun toJV(): JV = obj {
        put("step", step)
        put("label", label)
        put("specifier", if (pinned) "ssid+bssid" else "ssid")
        put("ssid", ssid)
        put("bssid", bssid)
        put("security", security)
        put("startedAtMs", startedAtMs)
        put("outcome", outcome)
        putIfNotNull("error", error)
        put("msToAvailable", msToAvailable)
        putIfNotNull("msToUnavailable", msToUnavailable)
        put("dialog", dialogVerdict())
        put("activityPausedDuringRequest", activityPauses)
        put("ownerSawDialog", userSawDialog)
        put("link", obj {
            put("network", network)
            put("frequencyMhz", freqMhz)
            put("band", WifiMath.bandOf(freqMhz))
            put("channel", WifiMath.channelOf(freqMhz))
            put("rssiDbm", rssi)
            put("linkSpeedMbps", linkSpeedMbps)
            put("wifiStandard", wifiStandard)
            put("gateway", gateway)
            put("localAddress", localAddress)
            put("hasInternetCapability", linkHasInternetCapability)
        })
        put("defaultNetwork", obj {
            put("before", defaultBefore)
            put("beforeIsWifi", defaultIsWifiBefore)
            put("during", defaultDuring)
            put("afterHold", defaultAfterHold)
            put("afterRelease", defaultAfterRelease)
            put("keptSameDefault", keptDefaultNetwork)
            put("defaultIsAppLink", defaultIsAppLink)
            put("wifiNetworksDuring", wifiNetworksDuring)
        })
        put("probes", probes.map { it.toJV() })
        put("holdMs", holdMs)
        put("lostDuringHoldAfterMs", lostDuringHoldAfterMs)
        put("msToLostAfterRelease", msToLostAfterRelease)
        put("notes", notes.toList())
    }
}

object Verdict {
    /**
     * Combines the automatic signal (our activity was paused while the request was pending, which is
     * what a system dialog does) with the owner's answer. The owner's answer wins; a disagreement is
     * kept visible.
     */
    fun dialog(paused: Boolean, ownerSaw: Boolean?): String = when (ownerSaw) {
        true -> if (paused) "dialog" else "dialog (owner; app not paused)"
        false -> if (paused) "none (owner; app was paused)" else "none"
        null -> if (paused) "dialog?" else "none?"
    }

    /** "yes" / "no" / "mixed" / "-" over a list of nullable booleans. */
    fun allOf(values: List<Boolean?>): String {
        val known = values.filterNotNull()
        return when {
            known.isEmpty() -> "-"
            known.all { it } -> "yes"
            known.none { it } -> "no"
            else -> "mixed (${known.count { it }}/${known.size} yes)"
        }
    }

    fun median(values: List<Long>): Long? {
        if (values.isEmpty()) return null
        val s = values.sorted()
        val mid = s.size / 2
        return if (s.size % 2 == 1) s[mid] else (s[mid - 1] + s[mid]) / 2
    }
}

class Association {
    var outcome: String = "not run"
    var method: String? = null
    var id: Int? = null
    var mac: String? = null
    var ssid: String? = null
    var freqMhz: Int? = null
    var scanCapabilities: String? = null
    var pattern: String? = null
    var singleDevice: Boolean? = null
    var msToChooser: Long? = null
    var msToResult: Long? = null
    var existingBefore: Int? = null
    var error: String? = null

    fun toJV(): JV = obj {
        put("outcome", outcome)
        put("api", method)
        put("namePattern", pattern)
        put("singleDevice", singleDevice)
        put("associationId", id)
        put("deviceMac", mac)
        put("ssid", ssid)
        put("frequencyMhz", freqMhz)
        put("band", WifiMath.bandOf(freqMhz))
        put("channel", WifiMath.channelOf(freqMhz))
        put("scanCapabilities", scanCapabilities)
        put("msToChooser", msToChooser)
        put("msToResult", msToResult)
        put("existingAssociationsBefore", existingBefore)
        putIfNotNull("error", error)
    }
}

class Session(val appVersion: String) {
    var generatedAt: String = ""
    var model: String = ""
    var androidRelease: String = ""
    var sdkInt: Int = 0
    var device: JV = obj {}
    var capabilities: JV = obj {}
    var inputs: JV = obj {}

    /** WifiManager.isStaConcurrencyForLocalOnlyConnectionsSupported(); null below API 31. */
    var staLocalOnly: Boolean? = null
    val association = Association()
    val attempts = mutableListOf<Attempt>()
    val events = mutableListOf<Event>()

    fun attemptsIn(step: String) = attempts.filter { it.step == step }

    private fun verdictOf(step: String): String =
        attemptsIn(step).joinToString(", ") { it.dialogVerdict() }.ifEmpty { "-" }

    private fun available() = attempts.filter { it.outcome == Outcome.AVAILABLE }

    fun summary(): JV.Obj {
        val ok = available()
        val noDialogTimes = ok.filter { it.activityPauses == 0 && it.userSawDialog != true }
            .mapNotNull { it.msToAvailable }
        val freq = ok.firstNotNullOfOrNull { it.freqMhz } ?: association.freqMhz
        val bg = attemptsIn(Steps.BACKGROUND).lastOrNull()
        return obj {
            put("staConcurrencyForLocalOnly", staLocalOnly)
            put("baselineSsidOnlyUnpaired", verdictOf(Steps.BASELINE))
            put("cdmPairing", association.outcome)
            put("pinnedFirst", verdictOf(Steps.PINNED))
            put("pinnedRepeats", verdictOf(Steps.REPEAT))
            put("ssidOnlyAfterPairing1", verdictOf(Steps.SSID1))
            put("ssidOnlyAfterPairing2", verdictOf(Steps.SSID2))
            put("defaultWasWifiAtStart", attempts.firstNotNullOfOrNull { it.defaultIsWifiBefore })
            put("keptOwnWifiAsDefault", Verdict.allOf(ok.map { it.keptDefaultNetwork }))
            put("defaultEverMovedToAppLink", Verdict.allOf(ok.map { it.defaultIsAppLink }))
            put("maxConcurrentWifiNetworks", ok.mapNotNull { it.wifiNetworksDuring }.maxOrNull())
            put("internetOnDefaultDuringLink",
                Verdict.allOf(ok.mapNotNull { it.probe(PROBE_NEUTRAL_DEFAULT) }.map { it.code == 204 }))
            put("gatewayReachableViaAppLink",
                Verdict.allOf(ok.mapNotNull { it.probe(PROBE_GATEWAY) }.map { it.reached }))
            put("appLinkBlocksInternet",
                Verdict.allOf(ok.mapNotNull { it.probe(PROBE_NEUTRAL_APP_LINK) }.map { it.code != 204 }))
            put("connectMsNoDialogMedian", Verdict.median(noDialogTimes))
            put("connectMsNoDialogAll", noDialogTimes)
            put("releaseToLostMs", ok.mapNotNull { it.msToLostAfterRelease })
            put("apFrequencyMhz", freq)
            put("apBand", WifiMath.bandOf(freq))
            put("apChannel", WifiMath.channelOf(freq))
            put("backgroundHold", when {
                bg == null -> "-"
                bg.outcome != Outcome.AVAILABLE -> "not connected"
                bg.lostDuringHoldAfterMs != null -> "lost after ${bg.lostDuringHoldAfterMs} ms"
                else -> "kept ${(bg.holdMs ?: 0) / 1000} s"
            })
        }
    }

    /** One row for the README results table (same column order as the template there). */
    fun markdownRow(): String {
        val s = summary().fields.toMap()
        fun f(key: String): String = when (val v = s[key]) {
            null, JV.Null -> "-"
            is JV.Str -> v.v
            is JV.Bool -> if (v.v) "yes" else "no"
            is JV.Num -> v.v.toString()
            else -> v.toJson()
        }.replace("|", "/")
        val band = if (f("apBand") == "-") "-" else "${f("apBand")} ch ${f("apChannel")}"
        val cells = listOf(
            model.ifEmpty { "-" },
            "$androidRelease ($sdkInt)",
            f("staConcurrencyForLocalOnly"),
            f("baselineSsidOnlyUnpaired"),
            f("cdmPairing"),
            f("pinnedFirst"),
            f("pinnedRepeats"),
            "${f("ssidOnlyAfterPairing1")} / ${f("ssidOnlyAfterPairing2")}",
            f("keptOwnWifiAsDefault"),
            f("internetOnDefaultDuringLink"),
            f("gatewayReachableViaAppLink"),
            f("connectMsNoDialogMedian"),
            band,
            f("backgroundHold"),
        )
        return cells.joinToString(" | ", prefix = "| ", postfix = " |")
    }

    fun toJV(): JV = obj {
        put("report", "DTT OS A800S connection spike")
        put("format", 1)
        put("appVersion", appVersion)
        put("generatedAt", generatedAt)
        put("device", device)
        put("capabilities", capabilities)
        put("inputs", inputs)
        put("summary", summary())
        put("association", association.toJV())
        put("attempts", attempts.map { it.toJV() })
        put("events", events.map { it.toString() })
    }

    /** Plain-text report followed by the same data as JSON, for the share sheet. */
    fun shareText(): String = buildString {
        append("DTT OS A800S connection spike report\n")
        append("Phone: ").append(model).append(", Android ").append(androidRelease)
            .append(" (API ").append(sdkInt).append(")\n")
        append("Generated: ").append(generatedAt).append("\n\n")
        append("Results table row:\n").append(markdownRow()).append("\n\n")
        append(toJV().toText()).append("\n\n")
        append("----- JSON -----\n")
        append(toJV().toJson()).append('\n')
    }

    companion object {
        const val PROBE_GATEWAY = "gateway via app link"
        const val PROBE_NEUTRAL_DEFAULT = "neutral via default network"
        const val PROBE_NEUTRAL_APP_LINK = "neutral via app link"
        const val PROBE_NEUTRAL_UNBOUND = "neutral unbound (process default)"
    }
}
