package dtt.a800s.connection

import android.Manifest
import android.annotation.SuppressLint
import android.app.NotificationManager
import android.bluetooth.BluetoothDevice
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.car.app.connection.CarConnection
import androidx.core.content.ContextCompat
import androidx.lifecycle.Observer
import dtt.a800s.DttApp
import dtt.a800s.diag.AppLog

/**
 * Car Bluetooth trigger (UI-6, on by default). Not yet run in a car.
 *
 * With no car chosen in Settings this is the car trigger: any car kit, by its Bluetooth class.
 * With a car chosen ([CarPresence], Android 13+) Android's presence event for that car starts the
 * link ([CarPresenceService]), and this receiver reacts only to that car's address, as a backup
 * ([CarTriggerRules.startsOnAcl]).
 *
 * `ACTION_ACL_CONNECTED` is exempt from the implicit-broadcast limits, so a manifest receiver gets
 * it. On Android 12+ reading the device class needs `BLUETOOTH_CONNECT` (Nearby devices), which
 * the Settings screen asks for when the user keeps this trigger on. Without it, nothing happens.
 *
 * A broadcast receiver is not an exemption from Android 12+'s background foreground-service start
 * limit, so this has the same exposure as [AndroidAutoTrigger]: it relies on the CDM association,
 * and falls back to "Tap to connect" ([startFromCarTrigger]).
 */
class CarBluetoothReceiver : BroadcastReceiver() {
    // Checked at run time below and declared in the full app's manifest. Lint of the live
    // package (which shares this code but never registers the receiver) can't see that.
    @SuppressLint("MissingPermission")
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != BluetoothDevice.ACTION_ACL_CONNECTED) return
        val container = (context.applicationContext as DttApp).container
        if (!container.prefs.connectWithCar.value || container.connectionManager.pairedNow() == null) return
        if (Build.VERSION.SDK_INT >= 31 &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.BLUETOOTH_CONNECT) != PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        val device: BluetoothDevice? = if (Build.VERSION.SDK_INT >= 33) {
            intent.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)
        } else {
            @Suppress("DEPRECATION") intent.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE)
        }
        val chosen = container.prefs.carDevice.value
        val (address, cls) = try {
            device?.address to (if (chosen == null) device?.bluetoothClass?.deviceClass else null)
        } catch (_: SecurityException) {
            null to null
        }
        if (CarTriggerRules.startsOnAcl(enabled = true, paired = true, chosen, address, cls)) startFromCarTrigger(context, "car_bluetooth")
    }
}

/**
 * Android Auto trigger (UI-6, on by default). It watches `CarConnection` while the app's process
 * is alive (also a cached one, which Android wakes for the change). The car surfaces also ask for
 * the link while open: "A800S rear" ([dtt.a800s.media.RearMediaService], `Want.MEDIA`) and
 * "A800S live" ([dtt.a800s.car.LiveBridgeProvider], `Want.CAR`). A cold start on car connection
 * needs the Bluetooth trigger.
 *
 * Run in a real car (Galaxy S23 Ultra, Android 16, wired Android Auto, release build, process
 * cached): the trigger fired ~200 ms after `ACTION_CAR_CONNECTION_UPDATED`, and Android refused
 * the start:
 * `Background started FGS: Disallowed [callingPackage: dtt.a800s; uidState: CAC; … BFGS denied: true;
 * intent: act=dtt.a800s.action.CONNECT …]; code:DENIED; targetSdkVersion:37`, then
 * `startForegroundService() not allowed`. Nothing showed, because the `false` from
 * [CameraConnectionService.start] was ignored. The CDM exemption cannot have applied: the phone
 * ran the simulated-camera build as far as we know, whose link never makes a real association.
 * Now: pairing keeps the association, Settings offers it when missing ("Let the car start the
 * connection"), and a refused start posts "Tap to connect" ([startFromCarTrigger]). The exempted
 * start itself is still to be seen in a car with a real association.
 */
class AndroidAutoTrigger(private val context: Context) {
    private val observer = Observer<Int> { type ->
        val container = (context.applicationContext as DttApp).container
        if (type == CarConnection.CONNECTION_TYPE_PROJECTION && container.prefs.connectWithCar.value && container.connectionManager.pairedNow() != null) {
            startFromCarTrigger(context, "android_auto")
        }
    }

    fun start() {
        CarConnection(context).type.observeForever(observer)
    }
}

/** What a car trigger does once it has asked for [CameraConnectionService] (UI-6). */
object TriggerFallback {
    enum class Action {
        /** The service started: drop an earlier "Tap to connect". */
        CLEAR,

        /** Android refused the background start: post "Tap to connect to …". */
        ASK,

        /** Refused, but notifications are off for the app: only the log says so. */
        LOG_ONLY,

        /** Refused, but the link is already up or coming up (the app or the car's media service holds it). */
        NOTHING,
    }

    fun decide(started: Boolean, linkUp: Boolean, canNotify: Boolean): Action = when {
        started -> Action.CLEAR
        linkUp -> Action.NOTHING
        !canNotify -> Action.LOG_ONLY
        else -> Action.ASK
    }
}

/**
 * Starts the link for a car trigger. If Android refuses the background start (no CDM association,
 * or a phone that ignores it), posts "Tap to connect to <camera>": a tap on a notification may
 * start a foreground service.
 */
internal fun startFromCarTrigger(context: Context, trigger: String) {
    val session = (context.applicationContext as DttApp).container.connection
    val started = CameraConnectionService.start(context, trigger)
    val c = session.connection.value
    val nm = context.getSystemService(NotificationManager::class.java)
    when (TriggerFallback.decide(started, c is ConnectionState.Connected || c is ConnectionState.Connecting, nm.areNotificationsEnabled())) {
        TriggerFallback.Action.CLEAR -> nm.cancel(Notifications.ID_TAP_TO_CONNECT)
        TriggerFallback.Action.ASK -> nm.notify(
            Notifications.ID_TAP_TO_CONNECT,
            Notifications.tapToConnect(context, session.paired.value?.name ?: "A800S"),
        )
        TriggerFallback.Action.LOG_ONLY -> AppLog.w(TAG, "$trigger: background start refused and notifications are off")
        TriggerFallback.Action.NOTHING -> Unit
    }
}

private const val TAG = "DttTrigger"
