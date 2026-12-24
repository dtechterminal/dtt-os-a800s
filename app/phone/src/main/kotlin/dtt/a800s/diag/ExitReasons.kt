package dtt.a800s.diag

import android.app.ActivityManager
import android.content.Context
import android.os.Build
import dtt.a800s.i18n.tr

/** Why an earlier run of the app ended (`ApplicationExitInfo`, Android 11), as System › Diagnostics shows it. */
data class ExitRecord(
    val atMs: Long,
    val reason: Int,
    val label: String,
    /** Android's per-app memory limit ended it ("Memory Limiter"). */
    val memoryLimiter: Boolean,
    val description: String?,
    val pssKb: Long,
    val rssKb: Long,
    val processName: String?,
)

/**
 * `ApplicationExitInfo.REASON_*` → words (pure; unit-tested). `REASON_MEMORY_LIMITER` (17) and
 * `REASON_ANOMALY` (18) exist from Android 17 QPR2; on 17.0 and 17.1 a Memory Limiter kill comes as
 * `REASON_OTHER` with "MemoryLimiter" (for example "MemoryLimiter:AnonSwap") in the description.
 */
object ExitReasons {
    const val SDK_FULL_37_2 = 3_700_002
    const val REASON_OTHER = 13
    const val REASON_MEMORY_LIMITER = 17
    const val REASON_ANOMALY = 18

    fun isMemoryLimiter(reason: Int, description: String?, sdkFull: Int): Boolean =
        (reason == REASON_MEMORY_LIMITER && sdkFull >= SDK_FULL_37_2) || description?.contains("MemoryLimiter") == true

    fun label(reason: Int, description: String?, sdkFull: Int): String {
        if (isMemoryLimiter(reason, description, sdkFull)) return tr("Over Android's memory limit for the app")
        return when (reason) {
            0 -> tr("Unknown")
            1 -> tr("The app closed itself")
            2 -> tr("Stopped by a signal")
            3 -> tr("The phone ran low on memory")
            4 -> tr("Crashed")
            5 -> tr("Crashed (native code)")
            6 -> tr("Not responding (ANR)")
            7 -> tr("Failed to start")
            8 -> tr("A permission changed")
            9 -> tr("Used too much of the phone's resources")
            10 -> tr("Stopped by you (Force stop)")
            11 -> tr("Stopped by you (task manager)")
            12 -> tr("A process it needs ended")
            REASON_OTHER -> tr("Ended by the system")
            14 -> tr("Ended while frozen")
            15 -> tr("The app was disabled")
            16 -> tr("The app was updated")
            REASON_ANOMALY -> if (sdkFull >= SDK_FULL_37_2) tr("The system saw unusual resource use") else tr("Reason {0}", reason)
            else -> tr("Reason {0}", reason)
        }
    }

    /** Android's own name of [reason], for logs and reports: those stay English. */
    fun name(reason: Int): String =
        listOf(
            "UNKNOWN", "EXIT_SELF", "SIGNALED", "LOW_MEMORY", "CRASH", "CRASH_NATIVE", "ANR", "INITIALIZATION_FAILURE",
            "PERMISSION_CHANGE", "EXCESSIVE_RESOURCE_USAGE", "USER_REQUESTED", "USER_STOPPED", "DEPENDENCY_DIED", "OTHER",
            "FREEZER", "PACKAGE_STATE_CHANGE", "PACKAGE_UPDATED", "MEMORY_LIMITER", "ANOMALY",
        ).getOrElse(reason) { "REASON_$reason" }

    /** The newest [max] exits of this app's processes; empty before Android 11. Logged as `DttDiag`. */
    fun read(context: Context, max: Int = 5): List<ExitRecord> {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return emptyList()
        val am = context.getSystemService(ActivityManager::class.java) ?: return emptyList()
        val sdkFull = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) Build.VERSION.SDK_INT_FULL else Build.VERSION.SDK_INT * 100_000
        val list = try {
            am.getHistoricalProcessExitReasons(context.packageName, 0, max)
        } catch (e: RuntimeException) {
            AppLog.w(TAG, "exit reasons unavailable", e)
            return emptyList()
        }
        return list.map {
            ExitRecord(
                it.timestamp, it.reason, label(it.reason, it.description, sdkFull),
                isMemoryLimiter(it.reason, it.description, sdkFull), it.description, it.pss, it.rss, it.processName,
            )
        }
    }

    fun log(records: List<ExitRecord>) {
        if (records.isEmpty()) return
        records.forEach {
            AppLog.i(TAG, "earlier exit ${java.time.Instant.ofEpochMilli(it.atMs)}: ${name(it.reason)} (reason ${it.reason}${it.description?.let { d -> ", \"$d\"" } ?: ""}), pss ${it.pssKb} kB, rss ${it.rssKb} kB, ${it.processName}")
        }
    }

    private const val TAG = "DttDiag"
}
