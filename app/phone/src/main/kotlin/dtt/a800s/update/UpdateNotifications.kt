package dtt.a800s.update

import android.annotation.SuppressLint
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import dtt.a800s.DttApp
import dtt.a800s.MainActivity
import dtt.a800s.R
import dtt.a800s.connection.CameraConnectionService
import dtt.a800s.i18n.tr

/** The words of the update notifications (pure, unit-tested). */
object UpdateWords {
    val RESTART_NOTE: String get() = tr("Installing restarts the camera: about a minute without recording.")
    val SERVICE_NOTE: String get() = tr("Installing restarts the camera's services: a few seconds without recording.")

    fun installNote(scope: String) = if (scope == "service") SERVICE_NOTE else RESTART_NOTE

    fun cameraReadyTitle(version: String) = tr("Camera update ready: DTT Dashcam {0}", version)

    /** Title and text for a finished camera install. */
    fun cameraResult(job: CameraJob): Pair<String, String> = when (job.stage) {
        CameraJob.Stage.DONE -> tr("Camera updated") to tr("The camera runs DTT Dashcam {0}.", job.release.version)
        CameraJob.Stage.ROLLED_BACK -> tr("Camera update rolled back") to (
            job.fromVersion?.let { tr("DTT Dashcam {0} didn't start properly, so the camera went back to DTT Dashcam {1}. It keeps recording.", job.release.version, it) }
                ?: tr("DTT Dashcam {0} didn't start properly, so the camera went back to the version it had. It keeps recording.", job.release.version)
            )
        else -> tr("Camera update failed") to (cameraFailure(job.code) + " (${job.code ?: "unknown"})")
    }

    fun cameraFailure(code: String?): String = when (code) {
        "bad_signature" -> tr("The package isn't signed with the DTT release key")
        "bad_hash" -> tr("The package arrived damaged")
        "rollback" -> tr("The camera already runs this version or a newer one")
        "wrong_product" -> tr("The package is for a different camera")
        "no_space" -> tr("The camera has no room for it")
        "busy" -> tr("The camera is still confirming an earlier update")
        "updater_unavailable" -> tr("The camera's updater didn't answer")
        "unhealthy" -> tr("The new version didn't come up; the camera kept the old one")
        "not_installed" -> tr("The camera came back on its old version")
        else -> tr("The camera couldn't install it")
    }

    fun tooOld(current: Int, min: Int) =
        tr("This camera's software (counter {0}) is too old for this update, which needs counter {1} or later. Update the camera another way first: the SD-card update set from the DTT site.", current, min)
}

/**
 * The update notifications, on their own channel ("Software updates"). "Install now" on the
 * camera's is the user's tap: it installs ([UpdateActionReceiver]), never anything else.
 */
class UpdateNotifications(private val context: Context) : UpdateNotifier {
    private val nm = NotificationManagerCompat.from(context)

    fun createChannel() {
        context.getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, tr("Software updates"), NotificationManager.IMPORTANCE_DEFAULT).apply {
                description = tr("New versions of this app and of the camera's software, and when the camera's update is ready to install.")
            },
        )
    }

    private fun openUpdate(code: Int): PendingIntent = PendingIntent.getActivity(
        context, code, Intent(context, MainActivity::class.java).putExtra(MainActivity.EXTRA_OPEN, MainActivity.OPEN_UPDATE)
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun builder() = NotificationCompat.Builder(context, CHANNEL).setSmallIcon(R.drawable.ic_stat_camera).setAutoCancel(true)

    @SuppressLint("MissingPermission") // POST_NOTIFICATIONS: posting is skipped when not granted.
    private fun post(id: Int, n: android.app.Notification) {
        if (nm.areNotificationsEnabled()) runCatching { nm.notify(id, n) }
    }

    override fun cameraReady(version: String, scope: String) {
        val install = PendingIntent.getBroadcast(
            context, ID_CAMERA, Intent(context, UpdateActionReceiver::class.java).setAction(UpdateActionReceiver.ACTION_INSTALL_CAMERA),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        // It restarts the camera: from the lock screen Android asks for the unlock first (12+).
        val installNow = NotificationCompat.Action.Builder(R.drawable.ic_stat_camera, tr("Install now"), install)
            .setAuthenticationRequired(true).build()
        post(
            ID_CAMERA,
            builder().setContentTitle(UpdateWords.cameraReadyTitle(version))
                .setContentText(UpdateWords.installNote(scope))
                .setStyle(NotificationCompat.BigTextStyle().bigText(UpdateWords.installNote(scope)))
                .setContentIntent(openUpdate(ID_CAMERA))
                .setAutoCancel(false)
                .addAction(installNow)
                .build(),
        )
    }

    override fun cameraResult(job: CameraJob) {
        val (title, text) = UpdateWords.cameraResult(job)
        post(ID_CAMERA, builder().setContentTitle(title).setContentText(text).setStyle(NotificationCompat.BigTextStyle().bigText(text)).setContentIntent(openUpdate(ID_CAMERA)).build())
    }

    override fun cancelCamera() = nm.cancel(ID_CAMERA)

    override fun appNeedsPermission() {
        val settings = PendingIntent.getActivity(context, ID_APP, AndroidAppSide.unknownSourcesIntent(context), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val text = tr("Allow \"Install unknown apps\" for this app so it can install its own updates.")
        post(ID_APP, builder().setContentTitle(tr("App update downloaded")).setContentText(text).setStyle(NotificationCompat.BigTextStyle().bigText(text)).setContentIntent(settings).build())
    }

    override fun appNeedsUser(label: String, versionName: String, confirm: Any?) {
        val target = (confirm as? Intent)?.let {
            PendingIntent.getActivity(context, ID_APP, it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        } ?: openUpdate(ID_APP)
        post(ID_APP, builder().setContentTitle(tr("Update {0} to {1}", label, versionName)).setContentText(tr("Tap to finish installing.")).setContentIntent(target).build())
    }

    override fun appFailed(label: String, detail: String) {
        post(ID_APP, builder().setContentTitle(tr("{0} update not installed", label)).setContentText(detail).setStyle(NotificationCompat.BigTextStyle().bigText(detail)).setContentIntent(openUpdate(ID_APP)).build())
    }

    override fun cancelApp() = nm.cancel(ID_APP)

    /** "App updated to x" (this app, after `MY_PACKAGE_REPLACED`; the live package, after its session). */
    fun appUpdated(packageName: String, versionName: String?) {
        val own = packageName == context.packageName
        val title = when {
            versionName == null -> if (own) tr("App updated to the new version") else tr("A800S live updated to the new version")
            else -> if (own) tr("App updated to {0}", versionName) else tr("A800S live updated to {0}", versionName)
        }
        nm.cancel(ID_APP)
        post(ID_APP_DONE, builder().setContentTitle(title).setContentIntent(openUpdate(ID_APP_DONE)).build())
    }

    companion object {
        const val CHANNEL = "updates"
        const val ID_CAMERA = 20
        const val ID_APP = 21
        const val ID_APP_DONE = 22
    }
}

/** "Install now" on the camera's notification: installs once the link is up (starting it if needed). */
class UpdateActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != ACTION_INSTALL_CAMERA) return
        val app = context.applicationContext as? DttApp ?: return
        app.container.updates.installCameraWhenConnected(connect = { CameraConnectionService.start(context, "update") })
    }

    companion object {
        const val ACTION_INSTALL_CAMERA = "dtt.a800s.action.INSTALL_CAMERA_UPDATE"
    }
}
