package dtt.a800s.transfer

import android.annotation.SuppressLint
import android.app.ForegroundServiceStartNotAllowedException
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.SystemClock
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import dtt.a800s.DttApp
import dtt.a800s.connection.Want
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/**
 * Clip downloads that carry on after the user leaves the app (Android 14+, [TransferPolicy]).
 *
 * A foreground service of type `connectedDevice` (the camera is the connected device; the app
 * already holds that type for [dtt.a800s.connection.CameraConnectionService]). Started only from
 * a tap on Save while the app is on screen, which Android allows. It holds the camera link
 * ([Want.DOWNLOAD]) so the link outlives the screen's 10 s grace, works through the queued
 * requests in [ClipTransfers], shows progress with Cancel, and stops when the queue is empty.
 *
 * Why not a user-initiated data transfer job: see [TransferPolicy] and app/README.md "Clip downloads".
 */
class ClipDownloadService : LifecycleService() {
    private val container get() = (application as DttApp).container
    private var worker: Job? = null

    // The type is in the full app's manifest; the live package never declares or starts this service.
    @SuppressLint("ForegroundServiceType")
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        super.onStartCommand(intent, flags, startId)
        TransferNotifications.createChannel(this)
        if (intent?.action == ACTION_CANCEL) {
            container.transfers.dropQueued().forEach { container.transfers.report(TransferStatus.Cancelled(it.id)) }
            val w = worker
            if (w == null || !w.isActive) stop() else w.cancel()
            return START_NOT_STICKY
        }
        ServiceCompat.startForeground(
            this, TransferNotifications.ID_PROGRESS,
            TransferNotifications.progress(this, null, null),
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
        )
        if (worker?.isActive != true) worker = lifecycleScope.launch { work() }
        return START_NOT_STICKY
    }

    private suspend fun work() {
        val transfers = container.transfers
        val session = container.connection
        val nm = getSystemService(NotificationManager::class.java)
        session.want(Want.DOWNLOAD)
        try {
            while (true) {
                val request = transfers.next() ?: break
                var last: TransferStatus? = null
                var shownAt = 0L
                try {
                    transfers.runner.run(request).collect { s ->
                        transfers.report(s)
                        last = s
                        val now = SystemClock.elapsedRealtime()
                        // At most twice a second: Android rate-limits notification updates.
                        if (s is TransferStatus.Running && now - shownAt >= 500) {
                            shownAt = now
                            nm.notify(TransferNotifications.ID_PROGRESS, TransferNotifications.progress(this, request.destination, s))
                        }
                    }
                } catch (e: CancellationException) {
                    transfers.report(TransferStatus.Cancelled(request.id))
                    nm.notify(TransferNotifications.ID_RESULT, TransferNotifications.result(this, TransferWords.CANCELLED, null))
                    throw e
                }
                when (val s = last) {
                    is TransferStatus.Done ->
                        nm.notify(TransferNotifications.ID_RESULT, TransferNotifications.result(this, TransferWords.done(s), TransferNotifications.openSaved(this, s)))
                    is TransferStatus.Failed ->
                        nm.notify(TransferNotifications.ID_RESULT, TransferNotifications.result(this, TransferWords.failed(s.code), null))
                    else -> Unit
                }
            }
        } finally {
            session.release(Want.DOWNLOAD)
            stop()
        }
    }

    private fun stop() {
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    companion object {
        private const val ACTION_START = "dtt.a800s.action.DOWNLOAD"
        private const val ACTION_CANCEL = "dtt.a800s.action.CANCEL_DOWNLOAD"
        private const val TAG = "DttDownload"

        /** Starts the service from a user's tap in the app; false when Android refused. */
        fun start(context: Context): Boolean = try {
            ContextCompat.startForegroundService(context, Intent(context, ClipDownloadService::class.java).setAction(ACTION_START))
            true
        } catch (e: IllegalStateException) {
            if (Build.VERSION.SDK_INT >= 31 && e is ForegroundServiceStartNotAllowedException) {
                AppLog.w(TAG, "foreground start refused")
                false
            } else {
                throw e
            }
        }

        fun cancelIntent(context: Context): PendingIntent = PendingIntent.getService(
            context, ACTION_CANCEL.hashCode(),
            Intent(context, ClipDownloadService::class.java).setAction(ACTION_CANCEL),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
    }
}
