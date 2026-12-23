package dtt.a800s.car

import android.Manifest
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.car.app.model.CarIcon
import androidx.car.app.notification.CarAppExtender
import androidx.car.app.notification.CarNotificationManager
import androidx.car.app.notification.CarPendingIntent
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.graphics.drawable.IconCompat
import dtt.a800s.R
import dtt.a800s.i18n.tr

// The pieces that talk to the car host or the platform: alerts and icons.

/** Heads-up alerts on the car screen: notifications extended with [CarAppExtender] (AutoAlert board). */
class CarAlertPoster(private val context: Context) {
    private val manager = CarNotificationManager.from(context)

    init {
        createChannel()
    }

    /** Again after a change of language: Android takes over the new name and description. */
    fun createChannel() {
        manager.createNotificationChannel(
            NotificationChannelCompat.Builder(CHANNEL, NotificationManagerCompat.IMPORTANCE_HIGH)
                .setName(tr("Car screen alerts"))
                .setDescription(tr("Impacts, heat, storage and connection alerts on the Android Auto screen"))
                .build(),
        )
    }

    /** False when Android won't show notifications (permission off); the caller shows a toast instead. */
    fun post(a: CarAlert): Boolean {
        if (!allowed()) return false
        val open = CarPendingIntent.getCarApp(
            context, a.kind.id,
            Intent(Intent.ACTION_VIEW).setComponent(ComponentName(context, LiveCarAppService::class.java)), 0,
        )
        val ok = PendingIntent.getBroadcast(
            context, a.kind.id,
            Intent(context, CarAlertReceiver::class.java).setAction(CarAlertReceiver.ACTION_OK).putExtra(CarAlertReceiver.EXTRA_ID, a.kind.id),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val car = CarAppExtender.Builder()
            .setContentTitle(a.title)
            .setContentText(a.text)
            .setSmallIcon(R.drawable.ic_stat_camera)
            .setContentIntent(open)
            .addAction(R.drawable.ic_close, tr("OK"), ok)
            .setImportance(NotificationManagerCompat.IMPORTANCE_HIGH)
            .build()
        val n = NotificationCompat.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_camera)
            .setContentTitle(a.title)
            .setContentText(a.text)
            .setCategory(NotificationCompat.CATEGORY_EVENT)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setOnlyAlertOnce(!a.realert)
            .setAutoCancel(true)
            .extend(car)
        return try {
            manager.notify(a.kind.id, n)
            true
        } catch (_: SecurityException) {
            false
        }
    }

    fun cancel(kind: CarAlert.Kind) = manager.cancel(kind.id)

    private fun allowed(): Boolean =
        (Build.VERSION.SDK_INT < 33 ||
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) &&
            NotificationManagerCompat.from(context).areNotificationsEnabled()

    companion object {
        const val CHANNEL = "car_alerts"
    }
}

/** The alert's OK: dismisses it. Not exported; only our own PendingIntent reaches it. */
class CarAlertReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != ACTION_OK) return
        val id = intent.getIntExtra(EXTRA_ID, 0)
        if (id != 0) CarNotificationManager.from(context).cancel(id)
    }

    companion object {
        const val ACTION_OK = "dtt.a800s.car.action.ALERT_OK"
        const val EXTRA_ID = "id"
    }
}

object CarIcons {
    fun res(id: CarIconId): Int = when (id) {
        CarIconId.LOCK -> R.drawable.ic_lock
        CarIconId.PHOTO -> R.drawable.ic_photo
        CarIconId.MIC_ON -> R.drawable.ic_mic
        CarIconId.MIC_OFF -> R.drawable.ic_mic_off
        CarIconId.VIDEOCAM -> R.drawable.ic_videocam
        CarIconId.STORAGE -> R.drawable.ic_storage
        CarIconId.HEAT -> R.drawable.ic_heat
        CarIconId.GPS -> R.drawable.car_ic_gps
        CarIconId.POWER -> R.drawable.car_ic_power
        CarIconId.EVENT -> R.drawable.car_ic_event
        CarIconId.CAMERA -> R.drawable.ic_stat_camera
        CarIconId.SWITCH_CAMERA -> R.drawable.ic_switch_camera
        CarIconId.FULLSCREEN -> R.drawable.ic_fullscreen
        CarIconId.FULLSCREEN_EXIT -> R.drawable.ic_fullscreen_exit
    }

    fun provider(context: Context): (CarIconId) -> CarIcon = { id ->
        CarIcon.Builder(IconCompat.createWithResource(context, res(id))).build()
    }
}
