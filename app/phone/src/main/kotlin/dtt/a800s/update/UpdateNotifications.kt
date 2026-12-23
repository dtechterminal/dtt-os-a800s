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

/** The words of the update notifications (pure, unit-tested). */
object UpdateWords {
    const val RESTART_NOTE = "Installing restarts the camera: about a minute without recording."
    const val SERVICE_NOTE = "Installing restarts the camera's services: a few seconds without recording."

    fun installNote(scope: String) = if (scope == "service") SERVICE_NOTE else RESTART_NOTE

    fun cameraReadyTitle(version: String) = "Camera update ready: DTT Dashcam $version"

    /** Title and text for a finished camera install. */
    fun cameraResult(job: CameraJob): Pair<String, String> = when (job.stage) {
        CameraJob.Stage.DONE -> "Camera updated" to "The camera runs DTT Dashcam ${job.release.version}."
        CameraJob.Stage.ROLLED_BACK -> "Camera update rolled back" to
            "DTT Dashcam ${job.release.version} didn't start properly, so the camera went back to ${job.fromVersion?.let { "DTT Dashcam $it" } ?: "the version it had"}. It keeps recording."
        else -> "Camera update failed" to (cameraFailure(job.code) + " (${job.code ?: "unknown"})")
    }

    fun cameraFailure(code: String?): String = when (code) {
        "bad_signature" -> "The package isn't signed with the DTT release key"
        "bad_hash" -> "The package arrived damaged"
        "rollback" -> "The camera already runs this version or a newer one"
        "wrong_product" -> "The package is for a different camera"
        "no_space" -> "The camera has no room for it"
        "busy" -> "The camera is still confirming an earlier update"
        "updater_unavailable" -> "The camera's updater didn't answer"
        "unhealthy" -> "The new version didn't come up; the camera kept the old one"
        "not_installed" -> "The camera came back on its old version"
        else -> "The camera couldn't install it"
    }

    fun tooOld(current: Int, min: Int) =
        "This camera's software (counter $current) is too old for this update, which needs counter $min or later. Update the camera another way first: the SD-card update set from the DTT site."
}

/**
 * The update notifications, on their own channel ("Software updates"). "Install now" on the
 * camera's is the user's tap: it installs ([UpdateActionReceiver]), never anything else.
 */
class UpdateNotifications(private val context: Context) : UpdateNotifier {
    private val nm = NotificationManagerCompat.from(context)

    fun createChannel() {
        context.getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, context.getString(R.string.channel_updates), NotificationManager.IMPORTANCE_DEFAULT).apply {
                description = context.getString(R.string.channel_updates_desc)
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
        val installNow = NotificationCompat.Action.Builder(R.drawable.ic_stat_camera, context.getString(R.string.install_now), install)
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
        val text = "Allow \"Install unknown apps\" for this app so it can install its own updates."
        post(ID_APP, builder().setContentTitle("App update downloaded").setContentText(text).setStyle(NotificationCompat.BigTextStyle().bigText(text)).setContentIntent(settings).build())
    }

    override fun appNeedsUser(label: String, versionName: String, confirm: Any?) {
        val target = (confirm as? Intent)?.let {
            PendingIntent.getActivity(context, ID_APP, it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        } ?: openUpdate(ID_APP)
        post(ID_APP, builder().setContentTitle("Update $label to $versionName").setContentText("Tap to finish installing.").setContentIntent(target).build())
    }

    override fun appFailed(label: String, detail: String) {
        post(ID_APP, builder().setContentTitle("$label update not installed").setContentText(detail).setStyle(NotificationCompat.BigTextStyle().bigText(detail)).setContentIntent(openUpdate(ID_APP)).build())
    }

    override fun cancelApp() = nm.cancel(ID_APP)

    /** "App updated to x" (this app, after `MY_PACKAGE_REPLACED`; the live package, after its session). */
    fun appUpdated(packageName: String, versionName: String?) {
        val label = if (packageName == context.packageName) "App" else "A800S live"
        nm.cancel(ID_APP)
        post(ID_APP_DONE, builder().setContentTitle("$label updated to ${versionName ?: "the new version"}").setContentIntent(openUpdate(ID_APP_DONE)).build())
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
