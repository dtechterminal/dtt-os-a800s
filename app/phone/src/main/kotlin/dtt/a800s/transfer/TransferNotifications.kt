package dtt.a800s.transfer

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.core.app.NotificationCompat
import androidx.core.content.FileProvider
import dtt.a800s.MainActivity
import dtt.a800s.R
import dtt.a800s.camera.CameraSide
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.SavedFiles

/** What the app says about a download (notification, Library and Viewer). */
object TransferWords {
    fun progressTitle(destination: Destination?): String = when (destination) {
        Destination.GALLERY -> tr("Saving to the gallery")
        Destination.PHONE -> tr("Saving to the phone")
        null -> tr("Saving clips")
    }

    fun progressText(s: TransferStatus.Running?): String = when {
        s == null -> tr("Starting…")
        s.waitingForLink -> tr("Waiting for the camera to come back")
        s.throttled -> tr("Paused while the camera records")
        s.count > 1 -> tr("{0} of {1}", s.index + 1, s.count) + " · " + side(s.side)
        else -> side(s.side)
    }

    /** The in-app busy line: "Saving front" as before, with the background states. */
    fun busy(s: TransferStatus.Running): String = when {
        s.waitingForLink -> tr("Waiting for the camera to come back")
        s.throttled -> tr("Paused while the camera records")
        else -> if (s.side == CameraSide.FRONT) tr("Saving front") else tr("Saving rear")
    }

    fun done(s: TransferStatus.Done): String {
        val n = s.saved.size
        return if (s.destination == Destination.GALLERY) trn(n, "Saved {0} file to the gallery", "Saved {0} files to the gallery")
        else trn(n, "Saved {0} file to the phone", "Saved {0} files to the phone")
    }

    fun failed(code: String): String =
        if (code == "not_connected") tr("Not saved: the connection to the camera dropped") else tr("Save failed ({0})", code)

    val CANCELLED: String get() = tr("Save cancelled")
    val IN_BACKGROUND: String get() = tr("Saving in the background. You can leave the app: the notification shows the progress.")

    private fun side(s: CameraSide) = if (s == CameraSide.FRONT) tr("Front") else tr("Rear")
}

/** The download notification: progress and Cancel while it runs, then one line with the result. */
object TransferNotifications {
    const val CHANNEL = "downloads"
    /** The foreground service's notification (connection notifications use 1 and 2). */
    const val ID_PROGRESS = 10
    const val ID_RESULT = 11

    fun createChannel(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, tr("Clip downloads"), NotificationManager.IMPORTANCE_LOW).apply {
                description = tr("Progress while clips are saved from the camera, and the result.")
                setShowBadge(false)
            },
        )
    }

    fun progress(context: Context, destination: Destination?, s: TransferStatus.Running?): Notification {
        val b = NotificationCompat.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_camera)
            .setContentTitle(TransferWords.progressTitle(destination))
            .setContentText(TransferWords.progressText(s))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setContentIntent(openApp(context))
            .addAction(R.drawable.ic_close, tr("Cancel"), ClipDownloadService.cancelIntent(context))
        if (s == null || s.waitingForLink) b.setProgress(0, 0, true)
        else b.setProgress(1000, (s.fraction * 1000).toInt(), false)
        return b.build()
    }

    fun result(context: Context, text: String, open: PendingIntent?): Notification =
        NotificationCompat.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_camera)
            .setContentTitle(text)
            .setAutoCancel(true)
            .setContentIntent(open ?: openApp(context))
            .build()

    /** A tap on "Saved 1 file …" opens it; several files open the app. */
    fun openSaved(context: Context, s: TransferStatus.Done): PendingIntent? {
        val one = s.saved.singleOrNull() ?: return null
        val uri: Uri = one.galleryUri?.let(Uri::parse)
            ?: one.file?.let { FileProvider.getUriForFile(context, "${context.packageName}.files", it) }
            ?: return null
        val view = Intent(Intent.ACTION_VIEW).setDataAndType(uri, SavedFiles.mime(one.name) ?: "video/mp4")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        return PendingIntent.getActivity(context, ID_RESULT, view, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    private fun openApp(context: Context): PendingIntent = PendingIntent.getActivity(
        context, 0, Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
}
