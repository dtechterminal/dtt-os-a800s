package dtt.a800s.connection

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothClass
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

/**
 * Car Bluetooth trigger (UI-6, on by default). STUB-LEVEL: written to the platform API but not
 * tested, because it needs a car (or a Bluetooth car kit) and a phone.
 *
 * `ACTION_ACL_CONNECTED` is exempt from the implicit-broadcast limits, so a manifest receiver gets
 * it. On Android 12+ reading the device class needs `BLUETOOTH_CONNECT` (Nearby devices), which
 * the Settings screen asks for when the user keeps this trigger on. Without it, nothing happens.
 */
class CarBluetoothReceiver : BroadcastReceiver() {
    // Checked at run time below and declared in the full app's manifest. Lint of the live
    // package (which shares this code but never registers the receiver) can't see that.
    @SuppressLint("MissingPermission")
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != BluetoothDevice.ACTION_ACL_CONNECTED) return
        val container = (context.applicationContext as DttApp).container
        if (!container.prefs.connectWithCar.value || container.connection.paired.value == null) return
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
        val cls = try {
            device?.bluetoothClass?.deviceClass
        } catch (_: SecurityException) {
            null
        }
        if (isCar(cls)) CameraConnectionService.start(context, "car_bluetooth")
    }

    companion object {
        fun isCar(deviceClass: Int?): Boolean =
            deviceClass == BluetoothClass.Device.AUDIO_VIDEO_CAR_AUDIO || deviceClass == BluetoothClass.Device.AUDIO_VIDEO_HANDSFREE
    }
}

/**
 * Android Auto trigger (UI-6, on by default). STUB-LEVEL: it watches `CarConnection` while the
 * app's process is alive, and the car app session itself also asks for the link (see
 * [dtt.a800s.car.DttCarSession]). A cold start on car connection needs the car or Bluetooth trigger.
 * Untested: needs Android Auto with a car or the Desktop Head Unit.
 */
class AndroidAutoTrigger(private val context: Context) {
    private val observer = Observer<Int> { type ->
        val container = (context.applicationContext as DttApp).container
        if (type == CarConnection.CONNECTION_TYPE_PROJECTION && container.prefs.connectWithCar.value && container.connection.paired.value != null) {
            CameraConnectionService.start(context, "android_auto")
        }
    }

    fun start() {
        CarConnection(context).type.observeForever(observer)
    }
}
