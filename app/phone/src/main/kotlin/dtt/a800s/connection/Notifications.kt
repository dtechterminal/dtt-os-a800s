package dtt.a800s.connection

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.core.app.NotificationCompat
import dtt.a800s.MainActivity
import dtt.a800s.R
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Feature
import dtt.a800s.camera.RecordingState
import dtt.a800s.ui.common.Format

/** The ongoing notification (System board: "A800S · Recording · 41°", Lock clip, Disconnect). */
object Notifications {
    const val CHANNEL_LINK = "link"
    const val CHANNEL_EVENTS = "events"
    const val ID_LINK = 1

    /** "Tap to connect to …" after Android refused a car trigger's background start (UI-6). */
    const val ID_TAP_TO_CONNECT = 2

    fun createChannels(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL_LINK, context.getString(R.string.channel_link), NotificationManager.IMPORTANCE_LOW).apply {
                description = context.getString(R.string.channel_link_desc)
                setShowBadge(false)
            },
        )
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL_EVENTS, context.getString(R.string.channel_events), NotificationManager.IMPORTANCE_DEFAULT).apply {
                description = context.getString(R.string.channel_events_desc)
            },
        )
    }

    /**
     * Lock clip only while connected to a camera that can mark a moment (API §9.1, feature
     * `moments`). Phase 1 (stock cardv) has no `moments`: the button did nothing there (A44),
     * the same rule as Home, the viewer and the car screen.
     */
    fun showsLockClip(connection: ConnectionState, features: Set<Feature>): Boolean =
        connection is ConnectionState.Connected && Feature.MOMENTS in features

    fun link(context: Context, connection: ConnectionState, state: CameraState?, name: String, features: Set<Feature>): Notification {
        val open = PendingIntent.getActivity(
            context, 0, Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val title = when (connection) {
            is ConnectionState.Connected -> {
                val rec = if (state?.recording?.state == RecordingState.RECORDING) context.getString(R.string.recording) else context.getString(R.string.not_recording)
                val heat = state?.thermal?.shownC?.let { " · " + Format.degrees(it) } ?: ""
                // The board's "A800S · Recording · 41°": the model, not the hotspot name, so it fits.
                "${dtt.a800s.ui.home.homeTitle(name)} · $rec$heat"
            }
            is ConnectionState.Connecting -> context.getString(R.string.connecting_to, name)
            else -> context.getString(R.string.not_connected_to, name)
        }
        val b = NotificationCompat.Builder(context, CHANNEL_LINK)
            .setSmallIcon(R.drawable.ic_stat_camera)
            .setContentTitle(title)
            .setContentText(if (connection is ConnectionState.Disconnected && connection.wifiOff) WifiOffWords.TITLE else context.getString(R.string.link_explainer))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setContentIntent(open)
        if (showsLockClip(connection, features)) {
            b.addAction(R.drawable.ic_lock, context.getString(R.string.lock_clip), CameraConnectionService.pending(context, CameraConnectionService.ACTION_MARK))
        }
        b.addAction(R.drawable.ic_close, context.getString(R.string.disconnect), CameraConnectionService.pending(context, CameraConnectionService.ACTION_DISCONNECT))
        return b.build()
    }

    /**
     * UI-6 fallback when Android refuses the car trigger's background start: one tap starts the
     * service. A tap on a notification is a user action, which Android lets start a foreground
     * service from the background (developer.android.com, "Restrictions on starting a foreground
     * service from the background" → "Exemptions from background start restrictions": "The user
     * performs an action on a UI element related to your app … notification").
     * On the quiet link channel: no sound while driving.
     */
    fun tapToConnect(context: Context, name: String): Notification =
        NotificationCompat.Builder(context, CHANNEL_LINK)
            .setSmallIcon(R.drawable.ic_stat_camera)
            .setContentTitle(context.getString(R.string.tap_to_connect_to, name))
            .setContentText(context.getString(R.string.tap_to_connect_why))
            .setAutoCancel(true)
            .setContentIntent(
                PendingIntent.getForegroundService(
                    context, ID_TAP_TO_CONNECT,
                    CameraConnectionService.intent(context, CameraConnectionService.ACTION_CONNECT, "notification"),
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
                ),
            )
            .build()
}
