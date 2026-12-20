package dtt.a800s.speedcam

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
import dtt.a800s.DttApp
import java.util.concurrent.TimeUnit

/**
 * The netbus check, once soon after the app starts and then daily: on any network (the files
 * are about 300 kB gzipped, and usually a 304), the daily one not on low battery. A failure is
 * retried with WorkManager's exponential backoff from 1 h; [NetbusPolicy] keeps its own schedule
 * too, so a retry never runs early.
 */
class NetbusWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val app = applicationContext as? DttApp ?: return Result.success()
        return when (app.container.speedcams.refresh(Trigger.SCHEDULED)) {
            is RefreshOutcome.Failed -> Result.retry()
            else -> Result.success()
        }
    }

    companion object {
        /** Unique work names; also read by the System screen's job diagnostics. */
        const val NAME = "netbus-speedcams"
        const val FIRST = "netbus-speedcams-first"

        /**
         * The daily check, and one check as soon as there is a network (A46: a periodic request's
         * first run comes at the end of its first period, about 18 h after install). The one-off
         * does nothing when the phone checked recently ([NetbusPolicy]), so every app start may
         * ask for it.
         */
        fun schedule(context: Context) {
            val wm = WorkManager.getInstance(context)
            val soon = OneTimeWorkRequestBuilder<NetbusWorker>()
                .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 1, TimeUnit.HOURS)
                .build()
            wm.enqueueUniqueWork(FIRST, ExistingWorkPolicy.KEEP, soon)
            schedulePeriodic(wm)
        }

        private fun schedulePeriodic(wm: WorkManager) {
            val request = PeriodicWorkRequestBuilder<NetbusWorker>(24, TimeUnit.HOURS, 6, TimeUnit.HOURS)
                .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).setRequiresBatteryNotLow(true).build())
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 1, TimeUnit.HOURS)
                .build()
            wm.enqueueUniquePeriodicWork(NAME, ExistingPeriodicWorkPolicy.UPDATE, request)
        }
    }
}
