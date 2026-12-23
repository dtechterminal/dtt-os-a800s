package dtt.a800s.connection

import android.annotation.SuppressLint
import android.app.ForegroundServiceStartNotAllowedException
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import dtt.a800s.DttApp
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Feature
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.AppLanguage
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * Holds the camera link while the app is not on screen: started by the Quick Settings tile, the
 * widget, car Bluetooth or Android Auto (UI-6). `WifiNetworkSpecifier` requests are only accepted
 * from a foreground app or foreground service (spikes/connect findings), hence `connectedDevice`.
 *
 * Starting it from the background (Bluetooth broadcast, Android Auto) on Android 12+ needs an
 * exemption. Ours: the app holds a CDM association with the camera and declares
 * `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND` (developer.android.com,
 * "Restrictions on starting a foreground service from the background" → "Exemptions from
 * background start restrictions": "Your app uses the Companion Device Manager and declares the
 * REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND permission or the
 * REQUEST_COMPANION_RUN_IN_BACKGROUND permission. Whenever possible, use
 * REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND."). Without the association the
 * start is refused (seen on a Galaxy S23 Ultra, Android 16, see [AndroidAutoTrigger]); [start]
 * then returns false and the trigger posts "Tap to connect" ([Notifications.tapToConnect]).
 */
class CameraConnectionService : LifecycleService() {
    private val container get() = (application as DttApp).container
    private var observing = false

    /** The user started it too (tile, widget, a tap), so the end of the drive does not stop it. */
    private val byUser = MutableStateFlow(false)
    private val lastStart = MutableStateFlow(0)

    // The type is in the full app's manifest. Lint of the live package (which shares this code
    // but never declares or starts the service) can't see that.
    @SuppressLint("ForegroundServiceType")
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        super.onStartCommand(intent, flags, startId)
        lastStart.value = startId
        if (startedByUser(intent?.action, intent?.getStringExtra(EXTRA_TRIGGER), running = observing)) byUser.value = true
        val session = container.connection
        when (intent?.action) {
            ACTION_DISCONNECT -> {
                container.connectionManager.disconnectNow()
                ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_MARK -> lifecycleScope.launch { runCatching { container.repository.markMoment() } }
        }
        val paired = container.connectionManager.pairedNow()
        val name = paired?.name ?: "A800S"
        val trigger = intent?.getStringExtra(EXTRA_TRIGGER)
        // Started (by a trigger, the tile or a tap on it): "Tap to connect" has done its job.
        getSystemService(NotificationManager::class.java).cancel(Notifications.ID_TAP_TO_CONNECT)
        // A new start may be promoted again even if the last Live Update was swiped away.
        if (intent?.action == ACTION_CONNECT) Notifications.liveUpdateDismissed = false
        ServiceCompat.startForeground(
            this, Notifications.ID_LINK,
            notification(session.connection.value, session.state.value, name, session.features.value, container.linkProgress.segments.value),
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
        )
        if (paired == null) {
            stopSelf()
            return START_NOT_STICKY
        }
        session.want(Want.SERVICE)
        // After a join failure the loop may have stopped (A53): the tile, the widget or a tap
        // starts it again; a car trigger only after a cancelled dialog, not a refused passphrase.
        if (intent?.action == ACTION_CONNECT) container.connectionManager.resume(byUser = trigger !in CAR_TRIGGERS)
        if (!observing) {
            observing = true
            lifecycleScope.launch { stopAfterTheDrive() }
            val nm = getSystemService(NotificationManager::class.java)
            lifecycleScope.launch {
                combine(session.connection, session.state, session.features, container.linkProgress.segments, AppLanguage.shown) { c, s, f, p, _ -> Quad(c, s, f, p) }
                    .collect { (c, s, f, p) ->
                        if (c is ConnectionState.NotPaired) stopSelf()
                        nm.notify(Notifications.ID_LINK, notification(c, s, session.paired.value?.name ?: "A800S", f, p))
                    }
            }
        }
        return START_NOT_STICKY
    }

    /**
     * Ends a service that only the car started, some minutes after the car and the camera are gone
     * ([awaitDriveOver]). Without this it would try the parked camera's Wi-Fi about every 45 s
     * until Disconnect. Clip downloads hold the link themselves ([Want.DOWNLOAD]). A start that
     * Android has accepted but not delivered yet keeps the service, and the wait begins again.
     */
    private suspend fun stopAfterTheDrive() {
        do {
            awaitDriveOver(byUser, CarNearby.here.left, container.connection.connection, lastStart)
        } while (!stopSelfResult(lastStart.value))
        AppLog.i(TAG, "the car and the camera are gone: stopping until the next drive")
    }

    private data class Quad(val c: ConnectionState, val s: CameraState?, val f: Set<Feature>, val p: List<LinkProgress.Segment>)

    private fun notification(c: ConnectionState, s: CameraState?, name: String, f: Set<Feature>, p: List<LinkProgress.Segment>) =
        Notifications.link(this, c, s, name, f, p, container.link.keepsOtherWifi)

    override fun onDestroy() {
        container.connection.release(Want.SERVICE)
        super.onDestroy()
    }

    companion object {
        const val ACTION_CONNECT = "dtt.a800s.action.CONNECT"
        const val ACTION_DISCONNECT = "dtt.a800s.action.DISCONNECT"
        const val ACTION_MARK = "dtt.a800s.action.MARK"
        const val EXTRA_TRIGGER = "trigger"

        /**
         * Triggers that are not the user's own tap (UI-6): the car's Bluetooth (broadcast or CDM
         * presence), Android Auto, and the live app opening on the car's screen.
         */
        val CAR_TRIGGERS = setOf("car_bluetooth", "car_presence", "android_auto", "android_auto_session")

        /**
         * Whether a start is the user's: any connect that is not a car trigger, and a mark that
         * finds the service not [running]. A mark while it runs says nothing about the drive.
         */
        internal fun startedByUser(action: String?, trigger: String?, running: Boolean): Boolean = when (action) {
            ACTION_CONNECT -> trigger !in CAR_TRIGGERS
            else -> !running
        }
        private const val TAG = "DttService"

        fun intent(context: Context, action: String, trigger: String? = null): Intent =
            Intent(context, CameraConnectionService::class.java).setAction(action).apply {
                if (trigger != null) putExtra(EXTRA_TRIGGER, trigger)
            }

        /** Starts the service; false if Android refused a background start. */
        fun start(context: Context, trigger: String): Boolean = try {
            ContextCompat.startForegroundService(context, intent(context, ACTION_CONNECT, trigger))
            true
        } catch (e: IllegalStateException) {
            if (Build.VERSION.SDK_INT >= 31 && e is ForegroundServiceStartNotAllowedException) {
                AppLog.w(TAG, "background start refused for trigger $trigger")
                false
            } else {
                throw e
            }
        }

        fun pending(context: Context, action: String): PendingIntent = PendingIntent.getForegroundService(
            context, action.hashCode(), intent(context, action), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
    }
}
