package dtt.a800s.widget

import android.content.Context
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.glance.Button
import androidx.glance.GlanceId
import androidx.glance.GlanceModifier
import androidx.glance.GlanceTheme
import androidx.glance.action.actionStartActivity
import androidx.glance.action.clickable
import androidx.glance.appwidget.GlanceAppWidget
import androidx.glance.appwidget.GlanceAppWidgetReceiver
import androidx.glance.appwidget.action.actionStartService
import androidx.glance.appwidget.cornerRadius
import androidx.glance.appwidget.provideContent
import androidx.glance.appwidget.updateAll
import androidx.glance.background
import androidx.glance.layout.Alignment
import androidx.glance.layout.Column
import androidx.glance.layout.Row
import androidx.glance.layout.Spacer
import androidx.glance.layout.fillMaxSize
import androidx.glance.layout.padding
import androidx.glance.layout.width
import androidx.glance.text.FontWeight
import androidx.glance.text.Text
import androidx.glance.text.TextStyle
import dtt.a800s.DttApp
import dtt.a800s.MainActivity
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.RecordingState
import dtt.a800s.connection.CameraConnectionService
import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.common.Format

/** Home-screen widget (UI-6, System board): "REC · A800S · Storage 62% · Heat 41°" or "not connected · Connect". */
class CameraWidget : GlanceAppWidget() {

    override suspend fun provideGlance(context: Context, id: GlanceId) {
        val container = (context.applicationContext as DttApp).container
        provideContent {
            val c by container.connection.connection.collectAsState()
            val s by container.connection.state.collectAsState()
            val seen by container.prefs.lastSeenMs.collectAsState()
            GlanceTheme { Content(context, c, s, seen) }
        }
    }

    @Composable
    private fun Content(context: Context, c: ConnectionState, s: CameraState?, lastSeenMs: Long?) {
        val connected = c is ConnectionState.Connected
        Column(
            GlanceModifier.fillMaxSize().background(GlanceTheme.colors.widgetBackground).cornerRadius(24.dp).padding(14.dp)
                .clickable(actionStartActivity<MainActivity>()),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            val title = if (connected) {
                val rec = if (s?.recording?.state == RecordingState.RECORDING) "REC · " else ""
                "${rec}A800S"
            } else {
                "A800S · not connected"
            }
            Text(title, style = TextStyle(fontWeight = FontWeight.Bold, fontSize = 15.sp, color = GlanceTheme.colors.onSurface))
            Text(summary(context, c, s, lastSeenMs), style = TextStyle(fontSize = 13.sp, color = GlanceTheme.colors.onSurfaceVariant))
            if (!connected && c !is ConnectionState.NotPaired) {
                Row(GlanceModifier.padding(top = 6.dp)) {
                    Button(
                        text = if (c is ConnectionState.Connecting) "Connecting…" else "Connect",
                        onClick = actionStartService(CameraConnectionService.intent(context, CameraConnectionService.ACTION_CONNECT, "widget"), isForegroundService = true),
                    )
                    Spacer(GlanceModifier.width(8.dp))
                }
            }
        }
    }

    companion object {
        fun summary(context: Context, c: ConnectionState, s: CameraState?, lastSeenMs: Long? = null): String = when (c) {
            is ConnectionState.Connected -> buildString {
                s?.sd?.let { append("Storage ${100 - (it.freeBytes * 100 / it.totalBytes.coerceAtLeast(1)).toInt()}%") }
                s?.thermal?.let { t -> t.shownC?.let { append("  ·  Heat ${Format.degrees(it)}${t.stepName?.let { n -> " " + n.replaceFirstChar(Char::uppercase) } ?: ""}") } }
            }
            is ConnectionState.Connecting -> "Connecting…"
            ConnectionState.NotPaired -> "Open the app to pair"
            is ConnectionState.Disconnected -> (c.lastSeen?.toEpochMilli() ?: lastSeenMs)?.let { "Last seen " + Format.time(java.time.Instant.ofEpochMilli(it)) } ?: "Tap Connect"
        }.ifEmpty { context.getString(dtt.a800s.R.string.camera_model) }

        suspend fun refresh(context: Context) {
            runCatching { CameraWidget().updateAll(context) }
        }
    }
}

class CameraWidgetReceiver : GlanceAppWidgetReceiver() {
    override val glanceAppWidget: GlanceAppWidget = CameraWidget()
}
