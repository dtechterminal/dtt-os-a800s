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
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.mapLatest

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
        CarNearby.here.projection(type == CarConnection.CONNECTION_TYPE_PROJECTION)
        val container = (context.applicationContext as DttApp).container
        if (type == CarConnection.CONNECTION_TYPE_PROJECTION && container.prefs.connectWithCar.value && container.connectionManager.pairedNow() != null) {
            startFromCarTrigger(context, "android_auto")
        }
    }

    fun start() {
        CarConnection(context).type.observeForever(observer)
    }
}

/**
 * Whether the car that started the link is gone, so the service it started can end after the drive
 * ([awaitDriveOver]). Two things tell: Android Auto's projection ending ([AndroidAutoTrigger]) and
 * the chosen car's Bluetooth going away ([CarPresenceService]). The car is gone when one of them
 * ends while the other is not there, and is back only when one of them says so.
 *
 * The Bluetooth broadcast of a car that was not chosen says nothing here, because no signal would
 * ever take it back: a head unit that reconnects once after the drive would keep the service for
 * good. Its start only begins the wait of [awaitDriveOver] again. With neither sign since the
 * process began (no Android Auto, no car chosen) nothing says a drive is over: [left] stays false
 * and the service runs until Disconnect.
 */
class CarNearby {
    private val _left = MutableStateFlow(false)
    val left: StateFlow<Boolean> = _left.asStateFlow()

    private var projecting = false
    private var present = false

    /** Android Auto shows this phone, or does not (also reported once at the start of the process). */
    @Synchronized
    fun projection(on: Boolean) {
        val ended = projecting && !on
        projecting = on
        update(ended)
    }

    /** The chosen car is connected, or was reported gone. */
    @Synchronized
    fun presence(on: Boolean) {
        present = on
        update(ended = !on)
    }

    /** The chosen car is no longer watched: it can't be waited for, and this is not its end. */
    @Synchronized
    fun unwatched() {
        present = false
    }

    private fun update(ended: Boolean) {
        if (projecting || present) _left.value = false else if (ended) _left.value = true
    }

    companion object {
        /** The one car of this process. */
        val here = CarNearby()
    }
}

/**
 * Returns when the service has nothing left to do after a drive: only car triggers started it
 * ([byUser] false), the car is gone ([carLeft]) and the camera has not been connected for
 * [graceMs] in one piece. A short stop, a phone still in reach of the parked camera, the car
 * coming back, or another start of the service ([lastStart], its id) begin the wait again.
 */
@OptIn(ExperimentalCoroutinesApi::class)
internal suspend fun awaitDriveOver(
    byUser: Flow<Boolean>,
    carLeft: Flow<Boolean>,
    connection: Flow<ConnectionState>,
    lastStart: Flow<Int>,
    graceMs: Long = DRIVE_OVER_MS,
) {
    combine(byUser, carLeft, connection, lastStart) { user, left, c, start -> (!user && left && c !is ConnectionState.Connected) to start }
        .distinctUntilChanged()
        .mapLatest { (over, _) ->
            if (over) delay(graceMs)
            over
        }
        .first { it }
}

/** How long the camera must be out of reach, with the car gone, before the service ends. */
internal const val DRIVE_OVER_MS = 5 * 60_000L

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
