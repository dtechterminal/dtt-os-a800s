package dtt.a800s.ui.system

import android.Manifest
import android.app.StatusBarManager
import android.app.NotificationManager
import android.appwidget.AppWidgetManager
import android.content.ActivityNotFoundException
import android.content.Intent
import android.provider.Settings
import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.drawable.Icon
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.vector.ImageVector
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.R
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.connection.CameraConnectionService
import dtt.a800s.connection.ConnectTileService
import dtt.a800s.connection.JoinFailure
import dtt.a800s.connection.SimulatedCameraLink
import dtt.a800s.connection.WifiSharingWords
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.widget.CameraWidgetReceiver
import java.util.concurrent.Executor

/** System board: notification, Quick Settings tile, widget, Android Auto, diagnostics, background jobs; plus the simulated camera's controls. */
@Composable
fun SystemScreen(fake: FakeCameraRepository?, simulatedLink: SimulatedCameraLink?, keepsOtherWifi: Boolean, onBack: () -> Unit, diagnostics: @Composable () -> Unit = {}) {
    val context = LocalContext.current
    var note by remember { mutableStateOf<String?>(null) }
    // Re-read on return from Android's Live Update setting.
    var liveUpdates by remember { mutableStateOf(promotionAllowed(context)) }
    LifecycleResumeEffect(Unit) {
        liveUpdates = promotionAllowed(context)
        onPauseOrDispose {}
    }
    val notifications = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        note = if (granted) tr("Notifications on") else tr("Notifications stay off; the link notification is still shown in the drawer list")
    }
    SubScreen(tr("Notification, tile and widget"), onBack) {
        Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            note?.let { Txt(it, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(horizontal = 4.dp, vertical = 4.dp)) }
            BoardSection(tr("Stay connected"))
            BoardGroup {
                ActionRow(BoardIcons.Link, BlobShapes.Cookie, tr("Keep connected in the background"), tr("Shows a notification with Lock clip while connected"), tr("Start"), 0, 2) {
                    if (Build.VERSION.SDK_INT >= 33 &&
                        ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
                    ) {
                        notifications.launch(Manifest.permission.POST_NOTIFICATIONS)
                    }
                    CameraConnectionService.start(context, "settings")
                }
                ActionRow(BoardIcons.Close, BlobShapes.Clover, tr("Disconnect"), tr("Ends the background link now"), tr("Stop"), 1, 2) {
                    context.startService(CameraConnectionService.intent(context, CameraConnectionService.ACTION_DISCONNECT))
                }
            }
            BoardSection(tr("This phone"))
            BoardGroup {
                BoardRow(
                    WifiSharingWords.TITLE, groupShape(0, if (liveUpdates != null) 2 else 1), subtitle = WifiSharingWords.detail(keepsOtherWifi),
                    leading = { BlobIcon(BoardIcons.Wifi, BlobShapes.Sunny, BlobTone.Secondary) },
                )
                val allowed = liveUpdates
                if (allowed != null) {
                    // Android 16 QPR1+: the link notification asks to be a Live Update (status-bar chip).
                    ActionRow(
                        BoardIcons.Link, BlobShapes.Pent, tr("Live Update in the status bar"),
                        if (allowed) tr("On: the link shows as a chip, e.g. REC") else tr("Off for DTT Dashcam in Android's settings"),
                        tr("Settings"), 1, 2,
                    ) { note = openPromotionSettings(context) }
                }
            }
            BoardSection(tr("Shortcuts"))
            BoardGroup {
                ActionRow(BoardIcons.Tiles, BlobShapes.Pent, tr("Quick Settings tile"), tr("Connect or disconnect from the shade"), tr("Add"), 0, 3) { note = addTile(context) }
                ActionRow(BoardIcons.Storage, BlobShapes.Sunny, tr("Home screen widget"), tr("Recording, storage and heat at a glance"), tr("Add"), 1, 3) { note = pinWidget(context) }
                BoardRow(
                    tr("Android Auto"), groupShape(2, 3), subtitle = tr("Status, Lock clip and alerts on the car screen, and the rear view while driving"),
                    leading = { BlobIcon(BoardIcons.Car, BlobShapes.Burst, BlobTone.Secondary) },
                )
            }
            BackgroundJobsSection()
        }
        diagnostics()
        if (fake != null) SimulatedControls(fake, simulatedLink)
    }
}

@Composable
private fun ActionRow(icon: ImageVector, shape: Shape, title: String, sub: String, action: String, index: Int, count: Int, onClick: () -> Unit) {
    BoardRow(
        title, groupShape(index, count), subtitle = sub, onClick = onClick, onClickLabel = action,
        leading = { BlobIcon(icon, shape, BlobTone.Secondary) },
        trailing = { Txt(action, style = Dt.style(14f, 600), color = MaterialTheme.colorScheme.primary) },
    )
}

/** Android 16 QPR1+ (36.1): whether DTT may post Live Updates; null before (no promotion there). */
private fun promotionAllowed(context: Context): Boolean? =
    if (Build.VERSION.SDK_INT >= 36 && Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.BAKLAVA_1) {
        context.getSystemService(NotificationManager::class.java).canPostPromotedNotifications()
    } else {
        null
    }

/** Android's per-app Live Update switch (developer.android.com, "Live Updates": not every phone has it). */
private fun openPromotionSettings(context: Context): String {
    if (Build.VERSION.SDK_INT < 36) return tr("Needs Android 16")
    return try {
        context.startActivity(
            Intent(Settings.ACTION_APP_NOTIFICATION_PROMOTION_SETTINGS)
                .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        )
        tr("Turn Live Updates on or off for DTT Dashcam")
    } catch (_: ActivityNotFoundException) {
        tr("This phone has no Live Update setting")
    }
}

private fun addTile(context: Context): String {
    if (Build.VERSION.SDK_INT < 33) return tr("Edit the Quick Settings panel and drag the A800S tile in")
    val sbm = context.getSystemService(StatusBarManager::class.java)
    val main: Executor = ContextCompat.getMainExecutor(context)
    sbm.requestAddTileService(
        ComponentName(context, ConnectTileService::class.java),
        "A800S",
        Icon.createWithResource(context, R.drawable.ic_stat_camera),
        main,
    ) { }
    return tr("Confirm on the system prompt")
}

private fun pinWidget(context: Context): String {
    val awm = AppWidgetManager.getInstance(context)
    if (!awm.isRequestPinAppWidgetSupported) return tr("Long-press the home screen and pick the DTT Dashcam widget")
    awm.requestPinAppWidget(ComponentName(context, CameraWidgetReceiver::class.java), null, null)
    return tr("Confirm on the system prompt")
}

/** Only in the simulated build: drive the fake camera the way a real one would behave. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SimulatedControls(fake: FakeCameraRepository, link: SimulatedCameraLink?) {
    val display by fake.display.collectAsStateWithLifecycle()
    BoardSection("Simulated camera", Modifier.padding(horizontal = 16.dp))
    Spacer(Modifier.height(12.dp))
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
            // A53: Android 14+'s join failure reasons, as the real link reports them.
            if (link != null) {
                var failing by remember { mutableStateOf(link.failJoinsWith) }
                for ((label, f) in listOf("Join: wrong password" to JoinFailure.AUTHENTICATION, "Join: not found" to JoinFailure.NOT_FOUND, "Join: cancelled" to JoinFailure.USER_REJECT)) {
                    OutlinedButton(onClick = { link.failJoinsWith = f; failing = f; link.dropAll() }, enabled = failing != f) { Text(label) }
                }
                if (failing != null) FilledTonalButton(onClick = { link.failJoinsWith = null; failing = null }) { Text("Join: OK") }
            }
        }
    }
}
