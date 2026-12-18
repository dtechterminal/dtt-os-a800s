package dtt.a800s.ui.system

import android.Manifest
import android.app.StatusBarManager
import android.appwidget.AppWidgetManager
import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.drawable.Icon
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.R
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.connection.CameraConnectionService
import dtt.a800s.connection.ConnectTileService
import dtt.a800s.connection.SimulatedCameraLink
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.widget.CameraWidgetReceiver
import java.util.concurrent.Executor

/** System board: notification, Quick Settings tile, widget, Android Auto; plus the simulated camera's controls. */
@Composable
fun SystemScreen(fake: FakeCameraRepository?, simulatedLink: SimulatedCameraLink?, onBack: () -> Unit) {
    val context = LocalContext.current
    var note by remember { mutableStateOf<String?>(null) }
    val notifications = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        note = if (granted) "Notifications on" else "Notifications stay off; the link notification is still shown in the drawer list"
    }
    SubScreen("Notification, tile and widget", onBack) {
        note?.let { Text(it, Modifier.padding(horizontal = 20.dp, vertical = 8.dp), color = MaterialTheme.colorScheme.onSurfaceVariant) }
        SectionTitle("Stay connected")
        CardGroup {
            InfoRow(DttIcons.Bell, "Keep connected in the background", "Shows a notification with Lock clip while connected") {
                TextButton(onClick = {
                    if (Build.VERSION.SDK_INT >= 33 &&
                        ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
                    ) {
                        notifications.launch(Manifest.permission.POST_NOTIFICATIONS)
                    }
                    CameraConnectionService.start(context, "settings")
                }, modifier = Modifier.heightIn(min = 48.dp)) { Text("Start") }
            }
            InfoRow(DttIcons.Close, "Disconnect", "Ends the background link now") {
                TextButton(onClick = { context.startService(CameraConnectionService.intent(context, CameraConnectionService.ACTION_DISCONNECT)) }, modifier = Modifier.heightIn(min = 48.dp)) { Text("Stop") }
            }
        }
        SectionTitle("Shortcuts")
        CardGroup {
            InfoRow(DttIcons.Tile, "Quick Settings tile", "Connect or disconnect from the shade") {
                TextButton(onClick = { note = addTile(context) }, modifier = Modifier.heightIn(min = 48.dp)) { Text("Add") }
            }
            InfoRow(DttIcons.Widget, "Home screen widget", "Recording, storage and heat at a glance") {
                TextButton(onClick = { note = pinWidget(context) }, modifier = Modifier.heightIn(min = 48.dp)) { Text("Add") }
            }
            InfoRow(DttIcons.Car, "Android Auto", "Status, Lock clip and alerts on the car screen. The camera view opens only when parked.")
        }
        if (fake != null) SimulatedControls(fake, simulatedLink)
    }
}

private fun addTile(context: Context): String {
    if (Build.VERSION.SDK_INT < 33) return "Edit the Quick Settings panel and drag the A800S tile in"
    val sbm = context.getSystemService(StatusBarManager::class.java)
    val main: Executor = ContextCompat.getMainExecutor(context)
    sbm.requestAddTileService(
        ComponentName(context, ConnectTileService::class.java),
        context.getString(R.string.tile_label),
        Icon.createWithResource(context, R.drawable.ic_stat_camera),
        main,
    ) { }
    return "Confirm on the system prompt"
}

private fun pinWidget(context: Context): String {
    val awm = AppWidgetManager.getInstance(context)
    if (!awm.isRequestPinAppWidgetSupported) return "Long-press the home screen and pick the DTT widget"
    awm.requestPinAppWidget(ComponentName(context, CameraWidgetReceiver::class.java), null, null)
    return "Confirm on the system prompt"
}

/** Only in the simulated build: drive the fake camera the way a real one would behave. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SimulatedControls(fake: FakeCameraRepository, link: SimulatedCameraLink?) {
    val display by fake.display.collectAsStateWithLifecycle()
    SectionTitle("Simulated camera")
    CardGroup {
        InfoRow(
            DttIcons.Info, "Camera display",
            when {
                display.approval != null -> display.approval!!.let { "Pair ${it.clientName}? Check code ${it.checkCode} · ${it.state}" }
                display.pairingOpen -> "QR code and pairing code ${display.code} · ${display.attemptsLeft} tries"
                else -> "Recording"
            },
        )
        FlowRow(Modifier.fillMaxWidth().padding(12.dp), horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            FilledTonalButton(onClick = fake::openPairingWindow) { Text("Pair phone") }
            if (display.approval?.state == "pending") {
                FilledTonalButton(onClick = { fake.pressApprove() }) { Text("Approve") }
                OutlinedButton(onClick = { fake.pressDeny() }) { Text("Deny") }
            }
            FilledTonalButton(onClick = { fake.simulateImpact() }) { Text("Impact") }
            FilledTonalButton(onClick = { fake.simulateImpact(0.6, parking = true) }) { Text("Parking bump") }
            for (step in 0..3) OutlinedButton(onClick = { fake.setHeatStep(step) }) { Text("Heat $step") }
            OutlinedButton(onClick = { fake.setRearCamera(FeedState.ABSENT) }) { Text("Unplug rear") }
            OutlinedButton(onClick = { fake.setRearCamera(FeedState.OK) }) { Text("Plug rear") }
            if (link != null) OutlinedButton(onClick = link::dropAll) { Text("Out of range") }
        }
    }
}
