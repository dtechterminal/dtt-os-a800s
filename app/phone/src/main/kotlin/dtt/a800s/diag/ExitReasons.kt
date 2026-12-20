package dtt.a800s.diag

import android.app.ActivityManager
import android.content.Context
import android.os.Build
import android.util.Log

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
        if (isMemoryLimiter(reason, description, sdkFull)) return "Over Android's memory limit for the app"
        return when (reason) {
            0 -> "Unknown"
            1 -> "The app closed itself"
            2 -> "Stopped by a signal"
            3 -> "The phone ran low on memory"
            4 -> "Crashed"
            5 -> "Crashed (native code)"
            6 -> "Not responding (ANR)"
            7 -> "Failed to start"
            8 -> "A permission changed"
            9 -> "Used too much of the phone's resources"
            10 -> "Stopped by you (Force stop)"
            11 -> "Stopped by you (task manager)"
            12 -> "A process it needs ended"
            REASON_OTHER -> "Ended by the system"
            14 -> "Ended while frozen"
            15 -> "The app was disabled"
            16 -> "The app was updated"
            REASON_ANOMALY -> if (sdkFull >= SDK_FULL_37_2) "The system saw unusual resource use" else "Reason $reason"
            else -> "Reason $reason"
        }
    }

    /** The newest [max] exits of this app's processes; empty before Android 11. Logged as `DttDiag`. */
    fun read(context: Context, max: Int = 5): List<ExitRecord> {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return emptyList()
        val am = context.getSystemService(ActivityManager::class.java) ?: return emptyList()
        val sdkFull = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) Build.VERSION.SDK_INT_FULL else Build.VERSION.SDK_INT * 100_000
        val list = try {
            am.getHistoricalProcessExitReasons(context.packageName, 0, max)
        } catch (e: RuntimeException) {
            Log.w(TAG, "exit reasons unavailable", e)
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
            Log.i(TAG, "earlier exit ${java.time.Instant.ofEpochMilli(it.atMs)}: ${it.label} (reason ${it.reason}${it.description?.let { d -> ", \"$d\"" } ?: ""}), pss ${it.pssKb} kB, rss ${it.rssKb} kB, ${it.processName}")
        }
    }

    private const val TAG = "DttDiag"
}
