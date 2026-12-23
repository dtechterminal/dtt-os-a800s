package dtt.a800s.connection

import android.annotation.SuppressLint
import android.app.NotificationManager
import android.companion.AssociationInfo
import android.companion.AssociationRequest
import android.companion.BluetoothDeviceFilter
import android.companion.CompanionDeviceManager
import android.companion.CompanionDeviceService
import android.companion.DevicePresenceEvent
import android.companion.ObservingDevicePresenceRequest
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import androidx.annotation.RequiresApi
import dtt.a800s.DttApp
import dtt.a800s.data.CarDevice
import dtt.a800s.data.Prefs
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import kotlinx.coroutines.flow.StateFlow

/**
 * [CarPresence] on Companion Device Manager (UI-6). Not yet run in a car.
 *
 * - Choosing: an `AssociationRequest` with a `BluetoothDeviceFilter` that matches any classic
 *   Bluetooth device, so Android's chooser lists the phone's devices and the user picks the car.
 *   A separate association: the camera's Wi-Fi association is never touched here, and the camera
 *   link leaves this one alone ([CarAssociations], [AndroidCameraLink]).
 * - Observing: Android 16+ (API 36) `startObservingDevicePresence(ObservingDevicePresenceRequest)`
 *   by association id; Android 13–15 `startObservingDevicePresence(String)` by address. Android
 *   then binds [CarPresenceService] while the car is connected and reports it there.
 * - Needs `REQUEST_OBSERVE_COMPANION_DEVICE_PRESENCE` (full app's manifest). Any association plus
 *   `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND` is also the exemption that lets
 *   a trigger start [CameraConnectionService] from the background, so the car's association helps
 *   there too.
 */
class AndroidCarPresence(private val context: Context, private val prefs: Prefs) : CarPresence {
    private val cdm: CompanionDeviceManager? = context.getSystemService(CompanionDeviceManager::class.java)

    override val supported: Boolean =
        Build.VERSION.SDK_INT >= 33 && cdm != null &&
            context.packageManager.hasSystemFeature(PackageManager.FEATURE_COMPANION_DEVICE_SETUP)

    override val car: StateFlow<CarDevice?> = prefs.carDevice

    override suspend fun choose(ui: AssociationUi): CarDevice {
        val c = cdm
        if (!supported || c == null || Build.VERSION.SDK_INT < 33) {
            throw LinkException(LinkException.Reason.NOT_SUPPORTED, tr("Choosing the car needs Android 13 or newer."))
        }
        val request = AssociationRequest.Builder()
            .addDeviceFilter(BluetoothDeviceFilter.Builder().build())
            .setSingleDevice(false)
            .build()
        val info = c.associateWithChooser(context, request, ui, tr("No car chosen."))
        val mac = info.deviceMacAddress?.toString()
        if (mac == null) {
            runCatching { c.disassociate(info.id) }
            throw LinkException(LinkException.Reason.BAD_DEVICE, tr("Android returned no Bluetooth address."))
        }
        val chosen = CarDevice(info.id, mac, info.displayName?.toString()?.takeIf { it.isNotBlank() } ?: mac)
        // One car at a time: a car chosen before gives way (its association only).
        prefs.carDevice.value?.takeIf { it.associationId != chosen.associationId }?.let(::drop)
        prefs.setCarDevice(chosen)
        observe(chosen)
        AppLog.i(TAG, "car chosen: association ${chosen.associationId}")
        return chosen
    }

    override fun remove() {
        val chosen = prefs.carDevice.value ?: return
        drop(chosen)
        prefs.setCarDevice(null)
    }

    override fun refresh() {
        val chosen = prefs.carDevice.value ?: return
        val c = cdm ?: return
        if (!supported || Build.VERSION.SDK_INT < 33) return
        val ids = runCatching { c.myAssociations.map { it.id } }.getOrNull() ?: return
        if (chosen.associationId !in ids) {
            // Removed in Android's settings: the Bluetooth broadcast is the car trigger again.
            AppLog.i(TAG, "car association ${chosen.associationId} is gone")
            prefs.setCarDevice(null)
            CarNearby.here.unwatched()
        } else {
            observe(chosen)
        }
    }

    // REQUEST_OBSERVE_COMPANION_DEVICE_PRESENCE is in the full app's manifest; the live package
    // shares this code but never constructs it.
    @SuppressLint("MissingPermission")
    private fun observe(chosen: CarDevice) {
        val c = cdm ?: return
        runCatching {
            if (Build.VERSION.SDK_INT >= 36) {
                c.startObservingDevicePresence(ObservingDevicePresenceRequest.Builder().setAssociationId(chosen.associationId).build())
            } else if (Build.VERSION.SDK_INT >= 33) {
                @Suppress("DEPRECATION") c.startObservingDevicePresence(chosen.address)
            }
        }.onFailure { AppLog.w(TAG, "can't observe the car: ${it.message}") }
    }

    /** Stops observing [chosen] and removes its association; never any other. */
    @SuppressLint("MissingPermission")
    private fun drop(chosen: CarDevice) {
        CarNearby.here.unwatched()
        val c = cdm ?: return
        if (Build.VERSION.SDK_INT < 33) return
        runCatching {
            if (Build.VERSION.SDK_INT >= 36) {
                c.stopObservingDevicePresence(ObservingDevicePresenceRequest.Builder().setAssociationId(chosen.associationId).build())
            } else {
                @Suppress("DEPRECATION") c.stopObservingDevicePresence(chosen.address)
            }
        }
        runCatching { c.disassociate(chosen.associationId) }
        AppLog.i(TAG, "car association ${chosen.associationId} removed")
    }

    private companion object {
        const val TAG = "DttCar"
    }
}

/**
 * Bound by Android while the chosen car is connected (`CompanionDeviceService`, full app's
 * manifest, enabled on Android 13+ only). On "connected" it starts the link as the other car
 * triggers do ([startFromCarTrigger], "Tap to connect" if Android refuses); on "disconnected" it
 * clears a stale "Tap to connect" and lets the service the car started end ([CarNearby]). Android 16+ reports through [onDevicePresenceEvent], 13–15
 * through [onDeviceAppeared]/[onDeviceDisappeared]; both are handled on every version, since a
 * second start finds the link already held.
 */
@RequiresApi(33)
class CarPresenceService : CompanionDeviceService() {
    @RequiresApi(36)
    override fun onDevicePresenceEvent(event: DevicePresenceEvent) {
        onPresence(event.associationId, CarTriggerRules.presence(event.event))
    }

    @Deprecated("API 33–35 path; Android 16+ calls onDevicePresenceEvent")
    override fun onDeviceAppeared(associationInfo: AssociationInfo) {
        onPresence(associationInfo.id, CarTriggerRules.Presence.CONNECTED)
    }

    @Deprecated("API 33–35 path; Android 16+ calls onDevicePresenceEvent")
    override fun onDeviceDisappeared(associationInfo: AssociationInfo) {
        onPresence(associationInfo.id, CarTriggerRules.Presence.DISCONNECTED)
    }

    private fun onPresence(associationId: Int, presence: CarTriggerRules.Presence) {
        val container = (applicationContext as DttApp).container
        val chosen = container.prefs.carDevice.value
        AppLog.i(TAG, "presence $presence for association $associationId")
        if (chosen?.associationId == associationId) {
            when (presence) {
                CarTriggerRules.Presence.CONNECTED -> CarNearby.here.presence(true)
                CarTriggerRules.Presence.DISCONNECTED -> CarNearby.here.presence(false)
                else -> Unit
            }
        }
        if (CarTriggerRules.startsOnPresence(container.prefs.connectWithCar.value, container.connectionManager.pairedNow() != null, chosen, associationId, presence)) {
            startFromCarTrigger(this, "car_presence")
        } else if (presence == CarTriggerRules.Presence.DISCONNECTED && chosen?.associationId == associationId) {
            getSystemService(NotificationManager::class.java).cancel(Notifications.ID_TAP_TO_CONNECT)
        }
    }

    private companion object {
        const val TAG = "DttCar"
    }
}
