package dtt.a800s.update

import dtt.a800s.camera.CameraState
import dtt.a800s.i18n.tr

/** Dotted version numbers (`1.10.2`, `v1.2.0`, `1.2.0-rc1`). */
object Versions {
    /** Negative, zero or positive as [a] is older than, the same as or newer than [b]. A pre-release is older than its release. */
    fun compare(a: String, b: String): Int {
        val (an, ap) = split(a)
        val (bn, bp) = split(b)
        for (i in 0 until maxOf(an.size, bn.size)) {
            val d = an.getOrElse(i) { 0 }.compareTo(bn.getOrElse(i) { 0 })
            if (d != 0) return d
        }
        return when {
            ap == bp -> 0
            ap == null -> 1
            bp == null -> -1
            else -> ap.compareTo(bp)
        }
    }

    fun newer(candidate: String, current: String): Boolean = compare(candidate, current) > 0

    private fun split(v: String): Pair<List<Int>, String?> {
        val t = v.trim().removePrefix("v").removePrefix("V")
        val dash = t.indexOf('-')
        val main = if (dash >= 0) t.substring(0, dash) else t
        val pre = if (dash >= 0) t.substring(dash + 1).ifEmpty { null } else null
        return main.split('.').map { p -> p.takeWhile { it.isDigit() }.toIntOrNull() ?: 0 } to pre
    }
}

/** Which APK of a release is for this app, and whether it is newer. */
object AppUpdateRules {
    /** The entry for [flavor] and [packageName], when its version code is above [installedVersionCode]. */
    fun pick(index: ReleaseIndex, flavor: String, packageName: String, installedVersionCode: Long): AppRelease? =
        index.app.firstOrNull { it.flavor == flavor && it.packageName == packageName }?.takeIf { it.versionCode > installedVersionCode }
}

/**
 * The APK signing check before installing. Android itself only accepts an update whose signing
 * lineage contains the installed certificate; checking first lets the app refuse a wrong APK
 * with a reason, and pins the release certificate named in `release.json`.
 */
object CertCheck {
    /** What `PackageManager.getPackageArchiveInfo(…, GET_SIGNING_CERTIFICATES)` says about a downloaded APK. */
    data class ApkFacts(
        val packageName: String,
        val versionCode: Long,
        /** `signingCertificateHistory` as SHA-256 hex, the original first, the current last. */
        val history: List<String>,
        val multipleSigners: Boolean,
    )

    sealed interface Result {
        data object Ok : Result
        data class Refused(val reason: String) : Result
    }

    /**
     * Accepts only when the APK is the expected package and version, has one signer, its signing
     * history contains [installedCert] (the installed app is debug-signed; release APKs carry a v3
     * rotation from it to the release certificate), and its current certificate is [expectedCert].
     */
    fun check(apk: ApkFacts?, installedCert: String?, expected: AppRelease): Result {
        val facts = apk ?: return Result.Refused("not a readable APK")
        if (facts.packageName != expected.packageName) return Result.Refused("APK is ${facts.packageName}, not ${expected.packageName}")
        if (facts.versionCode != expected.versionCode) return Result.Refused("APK is version ${facts.versionCode}, not ${expected.versionCode}")
        if (facts.multipleSigners) return Result.Refused("APK has more than one signer")
        val history = facts.history.map { it.lowercase() }
        val current = history.lastOrNull() ?: return Result.Refused("APK is not signed")
        val installed = installedCert?.lowercase() ?: return Result.Refused("the installed app's certificate is unknown")
        if (installed !in history) return Result.Refused("APK's signing history does not contain this app's certificate")
        if (current != expected.certSha256.lowercase()) return Result.Refused("APK is not signed with the release certificate")
        return Result.Ok
    }
}

/** Whether the camera can take a release's package over the API (updater README "Anti-rollback"). */
sealed interface CameraEligibility {
    /** The camera runs this counter or a newer one. */
    data object UpToDate : CameraEligibility

    data object Eligible : CameraEligibility

    /** The camera is below the release's floor: update it another way first (SD card set, an older release). */
    data class TooOld(val currentCounter: Int, val minCounter: Int) : CameraEligibility
}

object CameraUpdateRules {
    fun eligibility(currentCounter: Int, release: CameraRelease): CameraEligibility = when {
        currentCounter >= release.counter -> CameraEligibility.UpToDate
        currentCounter < release.minCounter -> CameraEligibility.TooOld(currentCounter, release.minCounter)
        else -> CameraEligibility.Eligible
    }

    /**
     * Why the package must not go to the camera now, or null. Not while the camera writes an event
     * clip (the upload competes for the card) or while the phone downloads clips (one transfer at
     * a time over the camera's Wi-Fi).
     */
    fun uploadBlocked(state: CameraState?, clipDownloads: Int): String? = when {
        state?.recording?.eventActive == true -> tr("The camera is saving an event clip")
        clipDownloads > 0 -> tr("Clips are being saved to the phone")
        else -> null
    }
}

/** The phone's internet as WorkManager and ConnectivityManager see it. */
enum class Net { NONE, UNMETERED, METERED }

/** Large downloads (APK, camera package): unmetered by default, mobile data when allowed, and Data Saver respected. */
object DownloadPolicy {
    sealed interface Decision {
        data object Go : Decision
        data class Wait(val reason: String) : Decision
    }

    /**
     * [dataSaverOn]: Android's Data Saver restricts this app (`RESTRICT_BACKGROUND_STATUS_ENABLED`);
     * then nothing large goes over a metered network, whatever the setting says.
     */
    fun decide(net: Net, allowMobile: Boolean, dataSaverOn: Boolean): Decision = when (net) {
        Net.NONE -> Decision.Wait(tr("Waiting for a network"))
        Net.UNMETERED -> Decision.Go
        Net.METERED -> when {
            dataSaverOn -> Decision.Wait(tr("Waiting for Wi-Fi (Data Saver is on)"))
            !allowMobile -> Decision.Wait(tr("Waiting for Wi-Fi"))
            else -> Decision.Go
        }
    }
}

/** How often the app asks GitHub (unauthenticated: 60 requests an hour per address). */
object CheckPolicy {
    /** On app start, at most every 6 hours. */
    const val START_MIN_MS = 6L * 3600_000
    /** A scheduled (daily) check is skipped after one within 20 hours. */
    const val SCHEDULED_MIN_MS = 20L * 3600_000
    /** "Check now" at most once a minute. */
    const val MANUAL_MIN_MS = 60_000L
    /** After an error that is not GitHub's limit: 1 h, doubling to a day. */
    const val BACKOFF_FIRST_MS = 3600_000L
    const val BACKOFF_MAX_MS = 24L * 3600_000

    enum class Trigger { START, SCHEDULED, MANUAL }

    /** Why a check should not run now, or null. GitHub's rate limit ([notBeforeMs]) holds for every trigger. */
    fun skip(trigger: Trigger, lastCheckMs: Long?, notBeforeMs: Long?, nowMs: Long): String? {
        if (notBeforeMs != null && nowMs < notBeforeMs) return tr("GitHub asked to wait")
        val since = lastCheckMs?.let { nowMs - it }?.takeIf { it >= 0 } ?: return null
        return when (trigger) {
            Trigger.START -> if (since < START_MIN_MS) tr("checked less than 6 hours ago") else null
            Trigger.SCHEDULED -> if (since < SCHEDULED_MIN_MS) tr("checked recently") else null
            Trigger.MANUAL -> if (since < MANUAL_MIN_MS) tr("checked less than a minute ago") else null
        }
    }

    fun backoffMs(failures: Int): Long {
        val n = failures.coerceAtLeast(1)
        return if (n >= 6) BACKOFF_MAX_MS else (BACKOFF_FIRST_MS shl (n - 1)).coerceAtMost(BACKOFF_MAX_MS)
    }

    /**
     * When GitHub allows the next request after a 403/429 (docs.github.com "Rate limits for the
     * REST API"): `retry-after` seconds; else, with `x-ratelimit-remaining: 0`, `x-ratelimit-reset`
     * (epoch seconds); else at least a minute, then exponential (the secondary limit's advice).
     */
    fun limitedUntil(retryAfterS: Long?, remaining: Long?, resetEpochS: Long?, nowMs: Long, failures: Int): Long = when {
        retryAfterS != null && retryAfterS >= 0 -> nowMs + retryAfterS * 1000
        remaining == 0L && resetEpochS != null -> maxOf(resetEpochS * 1000, nowMs + 60_000)
        else -> nowMs + maxOf(60_000L, backoffMs(failures))
    }
}
