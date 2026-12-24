package dtt.a800s.diagnostics

import android.annotation.SuppressLint
import android.app.job.JobInfo
import android.app.job.JobScheduler
import android.content.Context
import android.os.Build
import androidx.annotation.RequiresApi
import androidx.work.WorkInfo
import androidx.work.WorkManager
import dtt.a800s.i18n.tr
import dtt.a800s.speedcam.NetbusWorker
import dtt.a800s.ui.common.Format
import java.time.Duration
import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId

/**
 * Why a background job is waiting, from JobScheduler's own answers (System screen, read-only).
 * Which calls a phone has: `getPendingJobReason` (one reason) from Android 14 (API 34),
 * `getPendingJobReasons` and `getPendingJobReasonsHistory` from Android 16 (API 36),
 * `getPendingJobReasonStats` (time per reason) from Android 17 (API 37). Below 34 only
 * WorkManager's state and next run time are shown.
 */
enum class ReasonApi(val fromSdk: Int) {
    NONE(0), SINGLE(34), LIST_AND_HISTORY(36), STATS(37);

    companion object {
        fun of(sdkInt: Int): ReasonApi = entries.last { sdkInt >= it.fromSdk }
    }
}

// The PENDING_JOB_REASON_* constants are compile-time ints copied into this code; reading them
// on Android 10–13 is safe (no field is looked up there).
@SuppressLint("InlinedApi")
object PendingReasons {
    /**
     * Plain words for `JobScheduler.PENDING_JOB_REASON_*`. The constants are compile-time ints,
     * so this runs on any Android version; codes a newer Android adds read as "Other reason (n)".
     */
    fun label(code: Int): String = when (code) {
        JobScheduler.PENDING_JOB_REASON_EXECUTING -> tr("Running now")
        JobScheduler.PENDING_JOB_REASON_INVALID_JOB_ID -> tr("Not scheduled")
        JobScheduler.PENDING_JOB_REASON_UNDEFINED -> tr("Ready, no known reason to wait")
        JobScheduler.PENDING_JOB_REASON_APP -> tr("The app's job service is off")
        JobScheduler.PENDING_JOB_REASON_APP_STANDBY -> tr("App standby bucket (the app is rarely used)")
        JobScheduler.PENDING_JOB_REASON_BACKGROUND_RESTRICTION -> tr("Background use is restricted for this app")
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_BATTERY_NOT_LOW -> tr("Waiting for the battery to be above low")
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CHARGING -> tr("Waiting for charging")
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY -> tr("Waiting for internet")
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONTENT_TRIGGER -> tr("Waiting for a content change")
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_DEADLINE -> tr("Waiting for its deadline")
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_DEVICE_IDLE -> tr("Waiting for the phone to be idle")
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_MINIMUM_LATENCY -> tr("Waiting for its earliest start (backoff or schedule)")
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_PREFETCH -> tr("Held until the app is likely to be opened")
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_STORAGE_NOT_LOW -> tr("Waiting for free storage")
        JobScheduler.PENDING_JOB_REASON_DEVICE_STATE -> tr("Phone state (Doze, Battery Saver, heat or memory)")
        JobScheduler.PENDING_JOB_REASON_JOB_SCHEDULER_OPTIMIZATION -> tr("Android is waiting for a better time")
        JobScheduler.PENDING_JOB_REASON_QUOTA -> tr("The app's background quota is used up")
        JobScheduler.PENDING_JOB_REASON_USER -> tr("Held after a user action (force stop)")
        else -> tr("Other reason ({0})", code)
    }

    /** Most telling first: what the owner can change (restrictions, battery, network) before timing. */
    private val ORDER = listOf(
        JobScheduler.PENDING_JOB_REASON_EXECUTING,
        JobScheduler.PENDING_JOB_REASON_USER,
        JobScheduler.PENDING_JOB_REASON_BACKGROUND_RESTRICTION,
        JobScheduler.PENDING_JOB_REASON_APP,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_BATTERY_NOT_LOW,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CHARGING,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_STORAGE_NOT_LOW,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_DEVICE_IDLE,
        JobScheduler.PENDING_JOB_REASON_DEVICE_STATE,
        JobScheduler.PENDING_JOB_REASON_QUOTA,
        JobScheduler.PENDING_JOB_REASON_APP_STANDBY,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_MINIMUM_LATENCY,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_DEADLINE,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_PREFETCH,
        JobScheduler.PENDING_JOB_REASON_JOB_SCHEDULER_OPTIMIZATION,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONTENT_TRIGGER,
        JobScheduler.PENDING_JOB_REASON_INVALID_JOB_ID,
        JobScheduler.PENDING_JOB_REASON_UNDEFINED,
    )

    /** [reasons] without duplicates, most telling first; unknown codes after the known ones. */
    fun ranked(reasons: Collection<Int>): List<Int> =
        reasons.distinct().sortedBy { ORDER.indexOf(it).let { i -> if (i < 0) ORDER.size else i } }

    /** One history entry: when the job's unsatisfied constraints were recorded, and which. */
    data class Snapshot(val atMs: Long, val reasons: Set<Int>)

    /**
     * Since when [reason] has held without a break, from the history (newest entries decide; the
     * history is short, so this is "at least since"). Null when the newest entry does not have it.
     */
    fun since(history: List<Snapshot>, reason: Int): Long? {
        var since: Long? = null
        for (s in history.sortedByDescending { it.atMs }) {
            if (reason !in s.reasons) break
            since = s.atMs
        }
        return since
    }
}

/** What the System screen shows for one job. */
data class JobWait(
    val title: String,
    /** WorkManager's view: ENQUEUED, RUNNING, SUCCEEDED, …; null when WorkManager has no such work. */
    val workState: String?,
    /** When WorkManager plans the next run (epoch ms), if it says. */
    val nextRunMs: Long?,
    /** JobScheduler's current reasons, most telling first; empty when the phone can't say. */
    val reasons: List<Int>,
    /** Since when the first reason has held (history, Android 16+). */
    val sinceMs: Long?,
    /** Total time pending per reason over the job's life (Android 17+), longest first. */
    val totals: List<Pair<Int, Duration>>,
    val api: ReasonApi,
)

/**
 * Reads the speed-camera sync's jobs. WorkManager schedules them in JobScheduler; on Android 14+
 * in its own namespace (`androidx.work.systemjobscheduler`), with the WorkSpec id in the job's
 * extras (`EXTRA_WORK_SPEC_ID`), which is how a WorkInfo is matched to its job. Read-only.
 */
class JobDiagnostics(private val context: Context) {

    /** The netbus check after start, and the daily one. Blocking: call off the main thread. */
    fun speedcamSync(): List<JobWait> = listOf(
        read(tr("Speed camera list: check after start"), NetbusWorker.FIRST),
        read(tr("Speed camera list: daily check"), NetbusWorker.NAME),
    )

    private fun read(title: String, uniqueName: String): JobWait {
        val api = ReasonApi.of(Build.VERSION.SDK_INT)
        val info = runCatching { WorkManager.getInstance(context).getWorkInfosForUniqueWork(uniqueName).get() }.getOrNull()
            ?.lastOrNull()
        val base = JobWait(title, info?.state?.name, info?.nextScheduleTimeMillis?.takeIf { it > 0 && it != Long.MAX_VALUE }, emptyList(), null, emptyList(), api)
        if (info == null || info.state.isFinished || Build.VERSION.SDK_INT < 34) return base
        return runCatching { withReasons(base, info) }.getOrDefault(base)
    }

    @RequiresApi(34)
    private fun withReasons(base: JobWait, info: WorkInfo): JobWait {
        val all = context.getSystemService(JobScheduler::class.java) ?: return base
        val js = all.forNamespace(WORK_NAMESPACE)
        val job = js.allPendingJobs.firstOrNull { it.workSpecId() == info.id.toString() } ?: return base
        if (Build.VERSION.SDK_INT < 36) {
            @Suppress("DEPRECATION")
            return base.copy(reasons = listOf(js.getPendingJobReason(job.id)))
        }
        val reasons = PendingReasons.ranked(js.getPendingJobReasons(job.id).toList())
        val history = runCatching {
            js.getPendingJobReasonsHistory(job.id).map { PendingReasons.Snapshot(it.timestampMillis, it.pendingJobReasons.toSet()) }
        }.getOrDefault(emptyList())
        val since = reasons.firstOrNull()?.let { PendingReasons.since(history, it) }
        val totals = if (Build.VERSION.SDK_INT >= 37) stats(js, job.id) else emptyList()
        return base.copy(reasons = reasons, sinceMs = since, totals = totals)
    }

    @RequiresApi(37)
    private fun stats(js: JobScheduler, id: Int): List<Pair<Int, Duration>> =
        runCatching { js.getPendingJobReasonStats(id).entries.map { it.key to it.value }.sortedByDescending { it.second } }.getOrDefault(emptyList())

    private fun JobInfo.workSpecId(): String? = extras.getString(EXTRA_WORK_SPEC_ID)

    companion object {
        /** WorkManager 2.10+'s JobScheduler namespace on Android 14+ (work-runtime `JobSchedulerExtKt`). */
        const val WORK_NAMESPACE = "androidx.work.systemjobscheduler"
        /** WorkManager's extra with the WorkSpec id (work-runtime `SystemJobInfoConverter`). */
        const val EXTRA_WORK_SPEC_ID = "EXTRA_WORK_SPEC_ID"
    }
}

/** The System screen's line for a [JobWait]. */
object JobWaitWords {
    fun describe(w: JobWait, zone: ZoneId = ZoneId.systemDefault(), today: LocalDate = LocalDate.now(zone)): String {
        val parts = mutableListOf<String>()
        val state = when (w.workState) {
            null -> tr("Not scheduled")
            "ENQUEUED" -> if (w.reasons.isEmpty()) tr("Waiting") else null
            "RUNNING" -> tr("Running now")
            "SUCCEEDED" -> tr("Done")
            "FAILED" -> tr("Failed")
            "BLOCKED" -> tr("Waiting for another job")
            "CANCELLED" -> tr("Cancelled")
            else -> w.workState.lowercase()
        }
        state?.let(parts::add)
        if (w.reasons.isNotEmpty()) {
            parts += w.reasons.joinToString("; ") { PendingReasons.label(it) }
            w.sinceMs?.let { parts += tr("since {0}", Format.dayTime(LocalDateTime.ofInstant(Instant.ofEpochMilli(it), zone), today)) }
        }
        if (w.workState == "ENQUEUED") w.nextRunMs?.let { parts += tr("next run after {0}", Format.dayTime(LocalDateTime.ofInstant(Instant.ofEpochMilli(it), zone), today)) }
        if (w.totals.isNotEmpty()) {
            parts += tr("waited in total: {0}", w.totals.take(3).joinToString(", ") { (r, d) -> "${PendingReasons.label(r).replaceFirstChar { it.lowercase() }} ${Format.hoursMinutes(d)}" })
        }
        if (w.api == ReasonApi.NONE && w.workState == "ENQUEUED") parts += tr("Android 14 or later says why")
        return parts.joinToString(" · ")
    }
}
