package dtt.a800s.ui.health

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.PowerSource
import dtt.a800s.camera.SdState
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.TempSample
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.theme.LocalFixedColors
import java.util.Locale

/** Health board: storage, heat, power, GPS and the cameras. Read-only; reads the session directly. */
@Composable
fun HealthScreen(session: CameraSession, onBack: () -> Unit) {
    val s by session.state.collectAsStateWithLifecycle()
    val temps by session.temperatures.collectAsStateWithLifecycle()
    SubScreen("Health", onBack) {
        val st = s ?: CameraState()
        Storage(st)
        Heat(st, temps)
        SectionTitle("Power")
        CardGroup {
            val p = st.power
            InfoRow(
                DttIcons.Bolt, when (p?.source) {
                    PowerSource.ACC -> "Car power"; PowerSource.USB -> "USB power"; PowerSource.BATTERY -> "Backup battery"; else -> "Power unknown"
                },
                p?.let { listOfNotNull(if (it.parking) "Parking mode" else null, it.supplyMv?.let { mv -> volts(mv) + " supply" }).joinToString(" · ").ifEmpty { null } },
            )
            p?.battery?.let { b -> InfoRow(null, "Backup battery", volts(b.mv) + (b.pct?.let { " · $it%" } ?: "") + if (b.charging) " · charging" else "") }
            p?.shutdownInS?.let { InfoRow(null, "Shutting down", "in $it s") }
        }
        SectionTitle("GPS")
        CardGroup {
            val g = st.gps
            InfoRow(
                DttIcons.Gps, when (g?.fix) { GpsFix.FIX_3D -> "3D fix"; GpsFix.FIX_2D -> "2D fix"; GpsFix.NONE -> "No fix"; else -> "Unknown" },
                g?.let { "${it.satellites} satellites" + (it.hdop?.let { h -> " · HDOP ${"%.1f".format(Locale.ROOT, h)}" } ?: "") + " · ${Format.speedKmh(it.speedMps)}" },
            )
            st.device?.let { d -> InfoRow(null, "Camera clock", "${Format.time(d.time)} · set by ${d.timeSource.name.lowercase()}" + if (!d.timeValid) " · not set" else "") }
        }
        SectionTitle("Cameras")
        CardGroup {
            for (side in CameraSide.entries) {
                val f = st.cameras[side]
                InfoRow(
                    DttIcons.Camera, if (side == CameraSide.FRONT) "Front" else "Rear",
                    when (f?.state) {
                        FeedState.OK -> listOfNotNull(f.resolution, f.fps?.let { "$it fps" }, f.codec?.uppercase()).joinToString(" · ")
                        FeedState.ABSENT -> "Not connected"
                        FeedState.NO_SIGNAL -> "No signal"
                        FeedState.ERROR -> "Error"
                        else -> "Unknown"
                    },
                )
            }
        }
        st.device?.let { d ->
            SectionTitle("Software")
            CardGroup {
                InfoRow(DttIcons.Info, d.model, "${d.osVersion} · API ${d.apiRevision} · up ${Format.minutes(d.uptimeS)}")
            }
        }
    }
}

@Composable
private fun Storage(st: CameraState) {
    SectionTitle("Storage")
    CardGroup {
        val sd = st.sd
        if (sd == null) {
            InfoRow(DttIcons.Storage, "Card", "Unknown")
            return@CardGroup
        }
        val used = (sd.totalBytes - sd.freeBytes).coerceAtLeast(0)
        val frac = if (sd.totalBytes > 0) used.toFloat() / sd.totalBytes else 0f
        InfoRow(
            DttIcons.Storage, sd.label ?: "microSD card",
            "${Format.bytes(used)} of ${Format.bytes(sd.totalBytes)} · ${Format.bytes(sd.protectedBytes)} locked" +
                when (sd.loopOk) { true -> " · loop recording"; false -> " · loop can't free space"; null -> "" },
        )
        LinearWavyProgressIndicator(progress = { frac }, Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp))
        val stateText = when (sd.state) {
            SdState.OK -> "Healthy"; SdState.SLOW -> "Slow card: replace it soon"; SdState.FULL -> "Full"; SdState.MISSING -> "No card"
            SdState.NEEDS_FORMAT -> "Needs formatting"; SdState.FORMATTING -> "Formatting"; SdState.ERROR -> "Card error"; SdState.UNKNOWN -> "Unknown"
        }
        InfoRow(null, stateText, sd.writeLatencyMs?.let { "Write latency $it ms" })
    }
}

@Composable
private fun Heat(st: CameraState, temps: List<TempSample>) {
    SectionTitle("Heat")
    val fixed = LocalFixedColors.current
    val t = st.thermal
    if (t != null && (t.step ?: 0) >= 1) {
        Surface(color = fixed.heatContainer, shape = RoundedCornerShape(24.dp), modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp)) {
            Column(Modifier.padding(16.dp)) {
                Text((t.stepName ?: "Hot").replaceFirstChar(Char::uppercase), color = fixed.onHeatContainer, style = MaterialTheme.typography.titleMedium)
                Text(
                    t.actions.joinToString { heatAction(it) }.ifEmpty { "Recording normally" },
                    color = fixed.onHeatContainer, style = MaterialTheme.typography.bodyMedium,
                )
            }
        }
    }
    CardGroup {
        InfoRow(DttIcons.Heat, "Battery ${t?.batteryC?.let { Format.degrees(it) } ?: "–"} · chip ${t?.socC?.let { Format.degrees(it) } ?: "–"}", "Last hour")
        TempChart(temps, Modifier.fillMaxWidth().height(120.dp).padding(16.dp))
    }
}

private fun heatAction(a: String) = when (a) {
    "screen_dim" -> "Screen dimmed"; "live_off" -> "Live view off"; "downloads_paused" -> "Downloads paused"
    "fps_reduced" -> "Lower frame rate"; "shutdown_pending" -> "Shutting down soon"; else -> a
}

private fun volts(mv: Int) = "%.1f V".format(Locale.getDefault(), mv / 1000.0)

@Composable
private fun TempChart(samples: List<TempSample>, modifier: Modifier) {
    val bat = MaterialTheme.colorScheme.primary
    val soc = MaterialTheme.colorScheme.tertiary
    val grid = MaterialTheme.colorScheme.outlineVariant
    val last = samples.lastOrNull()
    Row(modifier.semantics { contentDescription = last?.let { "Temperature chart, battery now ${it.batteryC?.let(Format::degrees) ?: "unknown"}, chip ${it.socC?.let(Format::degrees) ?: "unknown"}" } ?: "No temperature history yet" }) {
        Canvas(Modifier.fillMaxWidth().height(88.dp)) {
            drawLine(grid, Offset(0f, size.height), Offset(size.width, size.height))
            val values = samples.flatMap { listOfNotNull(it.batteryC, it.socC) }
            if (samples.size < 2 || values.isEmpty()) return@Canvas
            val lo = values.min() - 2
            val hi = values.max() + 2
            val t0 = samples.first().at.toEpochMilli(); val t1 = samples.last().at.toEpochMilli().coerceAtLeast(t0 + 1)
            fun series(v: (TempSample) -> Double?, c: Color) {
                val p = Path()
                var first = true
                samples.forEach { s ->
                    val value = v(s) ?: return@forEach
                    val x = (s.at.toEpochMilli() - t0).toFloat() / (t1 - t0) * size.width
                    val y = size.height - ((value - lo) / (hi - lo)).toFloat() * size.height
                    if (first) p.moveTo(x, y) else p.lineTo(x, y)
                    first = false
                }
                drawPath(p, c, style = Stroke(width = 4f))
            }
            series({ it.socC }, soc)
            series({ it.batteryC }, bat)
        }
    }
}
