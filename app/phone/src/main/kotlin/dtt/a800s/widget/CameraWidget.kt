package dtt.a800s.widget

import android.content.Context
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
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
import androidx.glance.LocalSize
import androidx.glance.appwidget.LinearProgressIndicator
import androidx.glance.appwidget.SizeMode
import androidx.glance.color.ColorProvider
import androidx.glance.layout.Alignment
import androidx.glance.layout.Box
import androidx.glance.layout.fillMaxWidth
import androidx.glance.layout.height
import androidx.glance.layout.size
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
import dtt.a800s.connection.WifiOffWords
import dtt.a800s.i18n.heatWord
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.Format

/**
 * Home-screen widget (UI-6, System board). Connected: "● REC · A800S", storage as a big percentage
 * over a bar, heat with its step badge. Not connected: "A800S · not connected", last seen and a
 * Connect button. Glance draws with the launcher's font and a straight bar (no wavy indicator).
 * Smaller than the board's 2 × 2: the title and one summary line.
 */
class CameraWidget : GlanceAppWidget() {
    override val sizeMode: SizeMode = SizeMode.Exact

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
        val roomy = LocalSize.current.height >= 140.dp
        val colors = GlanceTheme.colors
        Column(
            GlanceModifier.fillMaxSize().background(colors.widgetBackground).cornerRadius(28.dp).padding(16.dp)
                .clickable(actionStartActivity<MainActivity>()),
            verticalAlignment = if (roomy) Alignment.Top else Alignment.CenterVertically,
        ) {
            val recording = connected && s?.recording?.state == RecordingState.RECORDING
            Row(verticalAlignment = Alignment.CenterVertically) {
                if (recording) {
                    Box(GlanceModifier.size(9.dp).cornerRadius(5.dp).background(ColorProvider(RED, RED))) {}
                    Spacer(GlanceModifier.width(6.dp))
                }
                Text(
                    if (recording) tr("REC") + " · A800S" else if (connected) "A800S" else tr("{0} · not connected", "A800S"),
                    style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 13.sp, color = if (connected) colors.onSurface else colors.onSurfaceVariant),
                    maxLines = 1,
                )
            }
            if (!roomy) {
                Text(summary(context, c, s, lastSeenMs), style = TextStyle(fontSize = 13.sp, color = colors.onSurfaceVariant), maxLines = 2)
            } else if (connected) {
                Spacer(GlanceModifier.defaultWeight())
                s?.sd?.let { sd ->
                    val used = 100 - (sd.freeBytes * 100 / sd.totalBytes.coerceAtLeast(1)).toInt()
                    Text(tr("Storage"), style = TextStyle(fontSize = 12.sp, color = colors.onSurfaceVariant))
                    Text("$used%", style = TextStyle(fontSize = 28.sp, fontWeight = FontWeight.Bold, color = colors.onSurface))
                    Spacer(GlanceModifier.height(4.dp))
                    LinearProgressIndicator(
                        progress = used / 100f, modifier = GlanceModifier.fillMaxWidth().height(4.dp),
                        color = colors.primary, backgroundColor = colors.secondaryContainer,
                    )
                }
                Spacer(GlanceModifier.defaultWeight())
                s?.thermal?.let { t ->
                    t.shownC?.let { c ->
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Text(tr("Heat"), style = TextStyle(fontSize = 12.sp, color = colors.onSurfaceVariant))
                            Spacer(GlanceModifier.width(8.dp))
                            Text(Format.degrees(c), style = TextStyle(fontSize = 20.sp, fontWeight = FontWeight.Bold, color = colors.onSurface))
                            val step = t.step
                            if (step != null) {
                                Spacer(GlanceModifier.width(8.dp))
                                val good = step == 0
                                Text(
                                    heatWord(t.stepName ?: if (good) "normal" else "hot"),
                                    style = TextStyle(fontSize = 11.5.sp, fontWeight = FontWeight.Bold, color = if (good) ColorProvider(GOOD_FG, GOOD_FG_DARK) else ColorProvider(HEAT_FG, HEAT_FG)),
                                    modifier = GlanceModifier.background(if (good) ColorProvider(GOOD_BG, GOOD_BG_DARK) else ColorProvider(HEAT_BG, HEAT_BG)).cornerRadius(8.dp).padding(horizontal = 8.dp, vertical = 2.dp),
                                )
                            }
                        }
                    }
                }
            } else {
                Spacer(GlanceModifier.defaultWeight())
                Text(summary(context, c, s, lastSeenMs), style = TextStyle(fontSize = 12.5.sp, color = colors.onSurfaceVariant), maxLines = 2)
                if (c !is ConnectionState.NotPaired) {
                    Spacer(GlanceModifier.height(8.dp))
                    Box(
                        GlanceModifier.fillMaxWidth().height(44.dp).cornerRadius(22.dp).background(colors.primary)
                            .clickable(actionStartService(CameraConnectionService.intent(context, CameraConnectionService.ACTION_CONNECT, "widget"), isForegroundService = true)),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            if (c is ConnectionState.Connecting) tr("Connecting…") else tr("Connect"),
                            style = TextStyle(fontSize = 14.sp, fontWeight = FontWeight.Medium, color = colors.onPrimary),
                        )
                    }
                }
            }
        }
    }

    companion object {
        fun summary(context: Context, c: ConnectionState, s: CameraState?, lastSeenMs: Long? = null): String = when (c) {
            is ConnectionState.Connected -> buildString {
                s?.sd?.let { append(tr("Storage {0}%", 100 - (it.freeBytes * 100 / it.totalBytes.coerceAtLeast(1)).toInt())) }
                s?.thermal?.let { t -> t.shownC?.let { append("  ·  " + tr("Heat {0}", Format.degrees(it) + (t.stepName?.let { n -> " " + heatWord(n) } ?: ""))) } }
            }
            is ConnectionState.Connecting -> tr("Connecting…")
            ConnectionState.NotPaired -> tr("Open the app to pair")
            is ConnectionState.Disconnected -> if (c.wifiOff) WifiOffWords.SHORT
            else if (c.joinFailure != null) dtt.a800s.connection.JoinFailureWords.short(c.joinFailure, c.retrying)
            else (c.lastSeen?.toEpochMilli() ?: lastSeenMs)?.let { tr("Last seen {0}", Format.time(java.time.Instant.ofEpochMilli(it))) } ?: tr("Tap Connect")
        }.ifEmpty { context.getString(dtt.a800s.R.string.camera_model) }

        suspend fun refresh(context: Context) {
            runCatching { CameraWidget().updateAll(context) }
        }
    }
}

// Fixed colours (UI-1): recording red, the "Normal" badge (light and dark) and the heat badge.
private val RED = androidx.compose.ui.graphics.Color(0xFFE5484D)
private val GOOD_BG = androidx.compose.ui.graphics.Color(0xFFC9F2DC)
private val GOOD_FG = androidx.compose.ui.graphics.Color(0xFF0A3D25)
private val GOOD_BG_DARK = androidx.compose.ui.graphics.Color(0xFF173F2B)
private val GOOD_FG_DARK = androidx.compose.ui.graphics.Color(0xFFB4F1CF)
private val HEAT_BG = androidx.compose.ui.graphics.Color(0xFFFFDCBD)
private val HEAT_FG = androidx.compose.ui.graphics.Color(0xFF4A2800)

class CameraWidgetReceiver : GlanceAppWidgetReceiver() {
    override val glanceAppWidget: GlanceAppWidget = CameraWidget()
}
