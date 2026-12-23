package dtt.a800s.connection

import android.bluetooth.BluetoothClass
import android.companion.DevicePresenceEvent
import dtt.a800s.camera.logic.PairingRules
import dtt.a800s.data.CarDevice
import dtt.a800s.data.Prefs
import dtt.a800s.i18n.tr
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow

/**
 * "Choose your car's Bluetooth" (UI-6): a Companion Device Manager association with the car's
 * Bluetooth, kept apart from the camera's Wi-Fi association, and Android's presence events for it
 * ([CarPresenceService]). Android 13+ (API 33): presence observation by MAC address and
 * `onDeviceAppeared(AssociationInfo)` (33–35), by association id with `onDevicePresenceEvent`
 * (36+). On Android 10–12 [supported] is false and the car trigger stays the Bluetooth broadcast
 * ([CarBluetoothReceiver]).
 */
interface CarPresence {
    val supported: Boolean

    /** The chosen car, or null (any car kit counts). Stored in [Prefs.carDevice]. */
    val car: StateFlow<CarDevice?>

    /**
     * Shows Android's chooser for a Bluetooth device, associates it, stores it and starts
     * observing it. A car chosen before is replaced (its association removed). Throws
     * [LinkException] on cancel or failure.
     */
    suspend fun choose(ui: AssociationUi): CarDevice

    /** Stops observing the chosen car and removes its association, and only that one. */
    fun remove()

    /**
     * At start and when Settings comes back: forgets the choice when its association was removed
     * in Android's settings, else (re)starts observing it.
     */
    fun refresh()
}

/** Pure rules for the car triggers (UI-6); the receivers and the presence service follow them. */
object CarTriggerRules {
    enum class Presence { CONNECTED, DISCONNECTED, OTHER }

    /** `DevicePresenceEvent.EVENT_*` (API 36) → what the car trigger cares about. */
    fun presence(event: Int): Presence = when (event) {
        DevicePresenceEvent.EVENT_BT_CONNECTED -> Presence.CONNECTED
        DevicePresenceEvent.EVENT_BT_DISCONNECTED -> Presence.DISCONNECTED
        else -> Presence.OTHER
    }

    /** A car kit by its Bluetooth class: car audio or hands-free. */
    fun isCarClass(deviceClass: Int?): Boolean =
        deviceClass == BluetoothClass.Device.AUDIO_VIDEO_CAR_AUDIO || deviceClass == BluetoothClass.Device.AUDIO_VIDEO_HANDSFREE

    /**
     * The Bluetooth broadcast (`ACL_CONNECTED`). With no car chosen: any car kit, by its class (the
     * fallback). With a car chosen: only that car, by address, so a headset of the hands-free
     * class no longer starts the link; it then backs up the presence event (both starting the
     * service is harmless: the second start finds the link held).
     */
    fun startsOnAcl(enabled: Boolean, paired: Boolean, chosen: CarDevice?, address: String?, deviceClass: Int?): Boolean {
        if (!enabled || !paired) return false
        return if (chosen == null) isCarClass(deviceClass)
        else PairingRules.normalizeBssid(address)?.let { it == PairingRules.normalizeBssid(chosen.address) } == true
    }

    /** CDM presence: the chosen car's association connected over Bluetooth. */
    fun startsOnPresence(enabled: Boolean, paired: Boolean, chosen: CarDevice?, associationId: Int, presence: Presence): Boolean =
        enabled && paired && chosen != null && chosen.associationId == associationId && presence == Presence.CONNECTED
}

/**
 * The camera link's view of this app's CDM associations leaves the car's out: the pairing tidy-up
 * (A31: "one camera at a time, every other association is stale") and unpairing must never take
 * the car's association with them.
 */
object CarAssociations {
    fun withoutCar(all: List<Association>, car: CarDevice?): List<Association> {
        if (car == null) return all
        val carMac = PairingRules.normalizeBssid(car.address)
        return all.filterNot { a -> if (a.id != null) a.id == car.associationId else carMac != null && PairingRules.normalizeBssid(a.bssid) == carMac }
    }
}

/** No car choice on this phone (the live package, tests that don't need one). */
class NoCarPresence(private val prefs: Prefs) : CarPresence {
    override val supported = false
    override val car: StateFlow<CarDevice?> = prefs.carDevice
    override suspend fun choose(ui: AssociationUi): CarDevice = throw LinkException(LinkException.Reason.NOT_SUPPORTED, tr("Needs Android 13 or newer."))
    override fun remove() = prefs.setCarDevice(null)
    override fun refresh() = Unit
}

/**
 * The emulator's and the tests' car: the in-app stand-in for Android's chooser, and a car named
 * [name]. [observing] tells whether presence would be watched.
 */
class SimulatedCarPresence(
    private val prefs: Prefs,
    private val name: String = "My car",
    private val address: String = "00:1A:7D:DA:71:13",
    private val delayMs: Long = 300,
) : CarPresence {
    override val supported = true
    override val car: StateFlow<CarDevice?> = prefs.carDevice
    private var nextId = 1000

    /** Association ids that exist; the user can remove one in Android's settings ([dropFromSettings]). */
    val held = mutableSetOf<Int>()

    var observing: Int? = null
        private set

    override suspend fun choose(ui: AssociationUi): CarDevice {
        delay(delayMs)
        if (!ui.confirmSimulated(name)) throw LinkException(LinkException.Reason.CANCELLED, "No car chosen.")
        remove()
        val c = CarDevice(nextId++, address, name)
        held += c.associationId
        prefs.setCarDevice(c)
        observing = c.associationId
        return c
    }

    override fun remove() {
        prefs.carDevice.value?.let { held -= it.associationId }
        observing = null
        prefs.setCarDevice(null)
    }

    override fun refresh() {
        val c = prefs.carDevice.value ?: return
        if (c.associationId !in held) {
            observing = null
            prefs.setCarDevice(null)
        } else {
            observing = c.associationId
        }
    }

    fun dropFromSettings() {
        held.clear()
    }
}
