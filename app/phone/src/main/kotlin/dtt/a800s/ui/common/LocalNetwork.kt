package dtt.a800s.ui.common

import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import androidx.core.content.ContextCompat

/**
 * Android 17 (API 37) local network protection: an app's traffic to local addresses (the camera
 * is 192.168.1.1 on its own hotspot) is dropped unless it holds `ACCESS_LOCAL_NETWORK`, a runtime
 * permission in the Nearby devices group. Without it the Wi-Fi link comes up and every request
 * times out (found on a Galaxy S23, Android 17, docs/CAMERA-ISSUES.md A5).
 */
object LocalNetwork {
    const val PERMISSION = "android.permission.ACCESS_LOCAL_NETWORK"

    fun needed(): Boolean = Build.VERSION.SDK_INT >= 37

    fun granted(context: Context): Boolean =
        !needed() || ContextCompat.checkSelfPermission(context, PERMISSION) == PackageManager.PERMISSION_GRANTED
}

/**
 * Returns a function that runs its argument once the app may reach the local network, asking for
 * the permission first when needed. [onDenied] runs when the user refuses.
 */
@Composable
fun rememberLocalNetworkGate(onDenied: () -> Unit): (() -> Unit) -> Unit {
    val context = LocalContext.current
    var pending by remember { mutableStateOf<(() -> Unit)?>(null) }
    val launcher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { ok ->
        val action = pending
        pending = null
        if (ok) action?.invoke() else onDenied()
    }
    return remember(launcher, context) {
        { action: () -> Unit ->
            if (LocalNetwork.granted(context)) {
                action()
            } else {
                pending = action
                launcher.launch(LocalNetwork.PERMISSION)
            }
        }
    }
}
