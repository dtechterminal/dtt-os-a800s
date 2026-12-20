package dtt.a800s.update

import android.content.Context
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.workDataOf
import dtt.a800s.DttApp
import java.util.concurrent.TimeUnit

/**
 * The update check and downloads in the background: daily (any network, not on low battery),
 * once after the app starts when the last check is 6 h old, and a download run when a download
 * waits for Wi-Fi (or any network, with "Download updates on mobile data"). Interrupted
 * downloads resume on the next run.
 */
class UpdateWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val app = applicationContext as? DttApp ?: return Result.success()
        val updates = app.container.updates
        val kind = inputData.getString(KEY_KIND)
        val result = when (kind) {
            KIND_DOWNLOAD -> updates.download(userInitiated = false)
            KIND_START -> updates.run(CheckPolicy.Trigger.START)
            else -> updates.run(CheckPolicy.Trigger.SCHEDULED)
        }
        // A download run that still waits (the network changed under it) tries again later;
        // its own re-schedule was dropped while it ran (KEEP).
        val again = result == Updates.RunResult.RETRY || (kind == KIND_DOWNLOAD && result == Updates.RunResult.WAIT_NETWORK)
        return if (again) Result.retry() else Result.success()
    }

    companion object {
        /** Unique work names. */
        const val DAILY = "dtt-updates"
        const val START = "dtt-updates-start"
        const val DOWNLOAD = "dtt-updates-download"
        private const val KEY_KIND = "kind"
        private const val KIND_START = "start"
        private const val KIND_DOWNLOAD = "download"

        fun schedule(context: Context, lastCheckMs: Long?, nowMs: Long) {
            val wm = WorkManager.getInstance(context)
            val daily = PeriodicWorkRequestBuilder<UpdateWorker>(24, TimeUnit.HOURS, 6, TimeUnit.HOURS)
                .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).setRequiresBatteryNotLow(true).build())
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 1, TimeUnit.HOURS)
                .build()
            wm.enqueueUniquePeriodicWork(DAILY, ExistingPeriodicWorkPolicy.UPDATE, daily)
            if (CheckPolicy.skip(CheckPolicy.Trigger.START, lastCheckMs, null, nowMs) == null) {
                val soon = OneTimeWorkRequestBuilder<UpdateWorker>()
                    .setInputData(workDataOf(KEY_KIND to KIND_START))
                    .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
                    .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 1, TimeUnit.HOURS)
                    .build()
                wm.enqueueUniqueWork(START, ExistingWorkPolicy.KEEP, soon)
            }
        }

        /** A download run once a network the policy allows is there. */
        fun scheduleDownload(context: Context, net: NetInfo, allowMobile: Boolean) {
            val type = if (allowMobile && !net.dataSaverOn) NetworkType.CONNECTED else NetworkType.UNMETERED
            val req = OneTimeWorkRequestBuilder<UpdateWorker>()
                .setInputData(workDataOf(KEY_KIND to KIND_DOWNLOAD))
                .setConstraints(Constraints.Builder().setRequiredNetworkType(type).build())
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.MINUTES)
                .build()
            WorkManager.getInstance(context).enqueueUniqueWork(DOWNLOAD, ExistingWorkPolicy.KEEP, req)
        }
    }
}
