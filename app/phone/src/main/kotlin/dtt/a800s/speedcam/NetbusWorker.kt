package dtt.a800s.speedcam

import android.content.Context
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import dtt.a800s.DttApp
import java.util.concurrent.TimeUnit

/**
 * The daily netbus check: on any network (the files are about 300 kB gzipped, and usually a
 * 304), not on low battery. A failure is retried with WorkManager's exponential backoff from
 * 1 h; [NetbusPolicy] keeps its own schedule too, so a retry never runs early.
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
        private const val NAME = "netbus-speedcams"

        fun schedule(context: Context) {
            val request = PeriodicWorkRequestBuilder<NetbusWorker>(24, TimeUnit.HOURS, 6, TimeUnit.HOURS)
                .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).setRequiresBatteryNotLow(true).build())
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 1, TimeUnit.HOURS)
                .build()
            WorkManager.getInstance(context).enqueueUniquePeriodicWork(NAME, ExistingPeriodicWorkPolicy.UPDATE, request)
        }
    }
}
