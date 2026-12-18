package dtt.a800s.connection

import android.annotation.SuppressLint
import android.app.ForegroundServiceStartNotAllowedException
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.util.Log
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import dtt.a800s.DttApp
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * Holds the camera link while the app is not on screen: started by the Quick Settings tile, the
 * widget, car Bluetooth or Android Auto (UI-6). `WifiNetworkSpecifier` requests are only accepted
 * from a foreground app or foreground service (spikes/connect findings), hence `connectedDevice`.
 *
 * Starting it from the background (Bluetooth broadcast, Android Auto) is allowed on Android 12+
 * because the app holds a CDM association and
 * `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND`. Untested on a phone.
 */
class CameraConnectionService : LifecycleService() {
    private val container get() = (application as DttApp).container
    private var observing = false

    // The type is in the full app's manifest. Lint of the live package (which shares this code
    // but never declares or starts the service) can't see that.
    @SuppressLint("ForegroundServiceType")
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        super.onStartCommand(intent, flags, startId)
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
        val name = session.paired.value?.name ?: "A800S"
        ServiceCompat.startForeground(
            this, Notifications.ID_LINK,
            Notifications.link(this, session.connection.value, session.state.value, name),
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
        )
        if (session.paired.value == null) {
            stopSelf()
            return START_NOT_STICKY
        }
        session.want(Want.SERVICE)
        if (!observing) {
            observing = true
            val nm = getSystemService(NotificationManager::class.java)
            lifecycleScope.launch {
                combine(session.connection, session.state) { c, s -> c to s }.collect { (c, s) ->
                    if (c is ConnectionState.NotPaired) stopSelf()
                    nm.notify(Notifications.ID_LINK, Notifications.link(this@CameraConnectionService, c, s, session.paired.value?.name ?: "A800S"))
                }
            }
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        container.connection.release(Want.SERVICE)
        super.onDestroy()
    }

    companion object {
        const val ACTION_CONNECT = "dtt.a800s.action.CONNECT"
        const val ACTION_DISCONNECT = "dtt.a800s.action.DISCONNECT"
        const val ACTION_MARK = "dtt.a800s.action.MARK"
        const val EXTRA_TRIGGER = "trigger"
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
                Log.w(TAG, "background start refused for trigger $trigger")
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
