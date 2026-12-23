package dtt.a800s.ui.health

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentWidth
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.R
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.PowerSource
import dtt.a800s.camera.SdState
import dtt.a800s.camera.Thermal
import dtt.a800s.camera.TimeSource
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.TempSample
import dtt.a800s.i18n.heatWord
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.ConnectingNote
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.GoodBadge
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt
import java.util.Locale
import kotlinx.coroutines.delay

/**
 * Health board ("Device health"): heat now as one big number with its step badge, the last hour's
 * chip and battery temperatures against the 85 °C shutdown line, then rows for the card, its
 * writes, power and system. Read-only; reads the session directly; only what the camera reports.
 *
 * Differences from the board: no "heat steps from 70°" band (the thresholds belong to powerd and the
 * camera doesn't report them), no write speed in MB/s (the camera reports write latency), no RAM or
 * slot, no Export logs (not built). Kept from before: GPS and the two cameras' feeds, as rows.
 */
@Composable
fun HealthScreen(session: CameraSession, onBack: () -> Unit) {
    val s by session.state.collectAsStateWithLifecycle()
    val temps by session.temperatures.collectAsStateWithLifecycle()
    val connection by session.connection.collectAsStateWithLifecycle()
    // The camera sends `device` (with `uptime_s`) only in a snapshot or when it changes (API §5.1),
    // so "Up" counts on from when it arrived, while the link is up.
    val receivedAt by session.deviceReceivedAt.collectAsStateWithLifecycle()
    val nowMs by produceState(System.currentTimeMillis()) {
        while (true) {
            delay(HealthUptime.TICK_MS)
            value = System.currentTimeMillis()
        }
    }
    val uptimeS = s?.device?.let { d ->
        receivedAt?.let { HealthUptime.now(d.uptimeS, it.toEpochMilli(), nowMs, connection is ConnectionState.Connected) }
    }
    SubScreen(tr("Device health"), onBack) {
        val st = s ?: CameraState()
        Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 20.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
            // A35: without a link these are the camera's last report (or dashes): say so.
            Offline.note(connection)?.let { OfflineCard(it, extra = if (s != null) tr("Below is what the camera last reported.") else tr("Health shows once the camera reports it.")) }
            if (Offline.connecting(connection) && s == null) ConnectingNote()
            HeatNow(st.thermal)
            Chart(temps)
            Rows(st, uptimeS)
        }
    }
}

@Composable
private fun HeatNow(t: Thermal?) {
    val s = MaterialTheme.colorScheme
    val head = HealthHeat.headline(t)
    val fixed = LocalFixedColors.current
    Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Icon(BoardIcons.Heat, contentDescription = null, tint = s.onSurfaceVariant, modifier = Modifier.size(16.dp))
                Txt(head.label, style = Dt.style(13f), color = s.onSurfaceVariant)
            }
            // CSS lets this line overflow into the gap rather than squeeze the number or the badge.
            Row(
                Modifier.wrapContentWidth(Alignment.Start, unbounded = true),
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Txt(head.valueC?.let(Format::degrees) ?: "–", style = Dt.style(84f, 750, width = 122, lineHeight = 1f, tracking = -0.01f, tabular = true), maxLines = 1)
                val step = t?.step
                val name = t?.stepName?.let(::heatWord).orEmpty()
                val badge = Dt.style(13f, 700)
                when {
                    step == 0 -> Badge(name.ifEmpty { tr("Normal") }, fixed.goodContainer, fixed.onGoodContainer, style = badge)
                    step != null -> Badge(name.ifEmpty { tr("Hot") }, fixed.heatContainer, fixed.onHeatContainer, style = badge)
                }
            }
            head.detail?.let { Txt(it, style = BoardText.rowSub, color = s.onSurfaceVariant) }
            t?.actions?.takeIf { it.isNotEmpty() }?.let { a ->
                Txt(a.joinToString(" · ") { heatAction(it) }, style = BoardText.rowSub, color = s.onSurface)
            }
        }
        Image(painterResource(R.drawable.art_dashcam), contentDescription = tr("The A800S dash cam"), modifier = Modifier.width(118.dp))
    }
}

/**
 * The board's chart: 20–90 °C, the 85 °C shutdown line, chip solid and battery dotted, last hour.
 * The line is the battery's (powerd and stock shut down on the board NTC, `battery_c`); the chip
 * runs above it in normal use (88° on the bench), so the label names the battery (A39), and the
 * line is drawn only when there are battery readings to compare it with (A51).
 */
@Composable
private fun Chart(samples: List<TempSample>) {
    val s = MaterialTheme.colorScheme
    val red = LocalFixedColors.current.recording
    val last = samples.lastOrNull()
    // "now" is the latest report only: an older battery reading (another boot) is history, not now.
    val chipNow = last?.socC
    val batteryNow = last?.batteryC
    val shutdownLine = HealthHeat.showsShutdownLine(samples)
    Column(Modifier.padding(horizontal = 2.dp)) {
        Txt(tr("Temperature · last hour"), style = Dt.style(14f, 600), modifier = Modifier.padding(bottom = 8.dp).semantics { heading() })
        Box(
            Modifier.fillMaxWidth().aspectRatio(380f / 190f).semantics {
                val chip = chipNow?.let(Format::degrees) ?: tr("unknown")
                val battery = batteryNow?.let(Format::degrees) ?: tr("unknown")
                contentDescription = when {
                    last == null -> tr("No temperature history yet")
                    shutdownLine -> tr("Temperatures over the last hour: chip now {0}, battery now {1}; the camera shuts down when the battery reaches 85 degrees", chip, battery)
                    else -> tr("Temperatures over the last hour: chip now {0}, battery now {1}", chip, battery)
                }
            },
        ) {
            Canvas(Modifier.matchParentSize()) {
                val k = size.width / 380f
                fun y(c: Double) = ((14.0 + (85.0 - c) * 2.4).coerceIn(2.0, 170.0) * k).toFloat()
                if (shutdownLine) drawLine(red, Offset(0f, 14f * k), Offset(size.width, 14f * k), strokeWidth = 2.5f * k)
                drawLine(s.outlineVariant, Offset(0f, 170f * k), Offset(size.width, 170f * k), strokeWidth = 1.dp.toPx())
                if (samples.size < 2) return@Canvas
                val now = samples.last().at.toEpochMilli()
                val from = now - 3_600_000L
                fun x(ms: Long) = ((ms - from).toFloat() / 3_600_000f).coerceIn(0f, 1f) * size.width
                fun series(v: (TempSample) -> Double?, c: Color, dotted: Boolean) {
                    val p = Path()
                    var first = true
                    var end: Offset? = null
                    samples.forEach { t ->
                        val value = v(t) ?: return@forEach
                        val o = Offset(x(t.at.toEpochMilli()), y(value))
                        if (first) p.moveTo(o.x, o.y) else p.lineTo(o.x, o.y)
                        first = false
                        end = o
                    }
                    val w = 3f * k
                    drawPath(
                        p, c,
                        style = Stroke(
                            width = w, cap = StrokeCap.Round, join = StrokeJoin.Round,
                            pathEffect = if (dotted) PathEffect.dashPathEffect(floatArrayOf(1f * k, 6f * k)) else null,
                        ),
                    )
                    end?.let { drawCircle(c, 4.5f * k, it) }
                }
                series({ it.batteryC }, s.tertiary, dotted = true)
                series({ it.socC }, s.primary, dotted = false)
            }
            if (shutdownLine) Txt(tr("battery shutdown at 85°"), style = Dt.style(11f, 700), modifier = Modifier.align(Alignment.TopEnd).padding(end = 6.dp).offset(y = (-4).dp))
            Txt(tr("60 min ago"), style = Dt.style(11f), color = s.onSurfaceVariant, modifier = Modifier.align(Alignment.BottomStart))
            Txt(tr("now"), style = Dt.style(11f), color = s.onSurfaceVariant, modifier = Modifier.align(Alignment.BottomEnd))
        }
        Row(Modifier.padding(top = 4.dp), horizontalArrangement = Arrangement.spacedBy(18.dp)) {
            chipNow?.let { Legend(tr("chip"), Format.degrees(it), s.primary, dotted = false) }
            batteryNow?.let { Legend(tr("battery"), Format.degrees(it), s.tertiary, dotted = true) }
        }
    }
}

@Composable
private fun Legend(name: String, value: String, color: Color, dotted: Boolean) {
    val s = MaterialTheme.colorScheme
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        if (dotted) {
            Canvas(Modifier.width(16.dp).height(4.dp)) {
                var x = size.height / 2
                while (x < size.width) { drawCircle(color, size.height / 2, Offset(x, size.height / 2)); x += size.height * 2 }
            }
        } else {
            Box(Modifier.width(16.dp).height(4.dp).clip(RoundedCornerShape(2.dp)).background(color))
        }
        Txt(name, style = BoardText.rowSub, color = s.onSurfaceVariant)
        Txt(value, style = Dt.style(12.5f, 700, width = 122), color = s.onSurface)
    }
}

private data class HealthRow(
    val title: String,
    val subtitle: String?,
    val icon: androidx.compose.ui.graphics.vector.ImageVector,
    val badge: (@Composable () -> Unit)? = null,
)

@Composable
private fun Rows(st: CameraState, uptimeS: Long?) {
    val fixed = LocalFixedColors.current
    val rows = buildList {
        val sd = st.sd
        if (sd == null) {
            add(HealthRow(tr("SD card"), tr("Unknown"), BoardIcons.Storage))
        } else {
            val parts = listOfNotNull(
                sd.label ?: "microSD · ${Format.bytes(sd.totalBytes)}",
                tr("{0} free", Format.bytes(sd.freeBytes)),
                sd.protectedBytes.takeIf { it > 0 }?.let { tr("{0} locked", Format.bytes(it)) },
            )
            val state = when (sd.state) {
                SdState.OK -> tr("Healthy"); SdState.SLOW -> tr("Slow card"); SdState.FULL -> tr("Full"); SdState.MISSING -> tr("No card")
                SdState.NEEDS_FORMAT -> tr("Needs formatting"); SdState.FORMATTING -> tr("Formatting"); SdState.ERROR -> tr("Card error"); SdState.UNKNOWN -> null
            }
            add(
                HealthRow(
                    tr("SD card"), parts.joinToString(" · "), BoardIcons.Storage,
                    badge = state?.let { b -> { if (sd.state == SdState.OK) GoodBadge(b) else Badge(b, fixed.heatContainer, fixed.onHeatContainer) } },
                ),
            )
            val writes = listOfNotNull(
                sd.writeLatencyMs?.let { tr("latency {0} ms", it) },
                when (sd.loopOk) { true -> tr("loop recording"); false -> tr("loop can't free space"); null -> null },
            )
            if (writes.isNotEmpty()) add(HealthRow(tr("Card writes"), writes.joinToString(" · "), BoardIcons.Gauge))
        }
        st.power?.let { p ->
            val parts = listOfNotNull(
                when (p.source) { PowerSource.ACC -> tr("Car"); PowerSource.USB -> "USB"; PowerSource.BATTERY -> tr("Backup battery"); PowerSource.UNKNOWN -> null }
                    ?.let { src -> p.supplyMv?.let { "$src ${volts(it)}" } ?: src },
                if (p.acc) tr("ignition on") else null,
                if (p.parking) tr("parking mode") else null,
                tr("battery {0}", volts(p.battery.mv)),
                p.battery.pct?.let { "$it%" },
                if (p.battery.charging) tr("charging") else null,
                p.shutdownInS?.let { tr("shutting down in {0} s", it) },
            )
            add(HealthRow(tr("Power"), parts.joinToString(" · "), BoardIcons.Battery))
        }
        st.device?.let { d ->
            val clock = when {
                !d.timeValid -> tr("clock not set")
                d.timeSource == TimeSource.GPS -> tr("clock from GPS")
                d.timeSource == TimeSource.PHONE -> tr("clock from this phone")
                d.timeSource == TimeSource.NTP -> tr("clock from the internet")
                else -> null
            }
            add(HealthRow(tr("System"), listOfNotNull(tr("Up {0}", Format.minutes(uptimeS ?: d.uptimeS)), "DTT Dashcam ${d.osVersion}", "API ${d.apiRevision}", clock).joinToString(" · "), BoardIcons.Chip))
        }
        st.gps?.let { g ->
            val fix = when (g.fix) { GpsFix.FIX_3D -> tr("3D fix"); GpsFix.FIX_2D -> tr("2D fix"); GpsFix.NONE -> tr("No fix"); GpsFix.UNKNOWN -> null }
            add(
                HealthRow(
                    "GPS",
                    listOfNotNull(fix, trn(g.satellites, "{0} satellites", "{0} satellites"), g.hdop?.let { "HDOP ${"%.1f".format(Locale.ROOT, it)}" }).joinToString(" · "),
                    BoardIcons.Target,
                ),
            )
        }
        if (st.cameras.isNotEmpty()) {
            val text = CameraSide.entries.joinToString(" · ") { side ->
                val f = st.cameras[side]
                val front = side == CameraSide.FRONT
                when (f?.state) {
                    FeedState.OK -> listOfNotNull(if (front) tr("Front") else tr("Rear"), Format.resolution(f.resolution), f.fps?.let { "$it fps" })
                        .let { if (it.size == 1) it + tr("OK") else it }.joinToString(" ")
                    FeedState.ABSENT -> if (front) tr("Front not connected") else tr("Rear not connected")
                    FeedState.NO_SIGNAL -> if (front) tr("Front no signal") else tr("Rear no signal")
                    FeedState.ERROR -> if (front) tr("Front error") else tr("Rear error")
                    else -> if (front) tr("Front unknown") else tr("Rear unknown")
                }
            }
            add(HealthRow(tr("Cameras"), text, BoardIcons.Videocam))
        }
    }
    val shapes = listOf(BlobShapes.Cookie, BlobShapes.Clover, BlobShapes.Pent, BlobShapes.Burst, BlobShapes.Sunny)
    BoardGroup {
        rows.forEachIndexed { i, r ->
            BoardRow(
                r.title, groupShape(i, rows.size), subtitle = r.subtitle,
                leading = { BlobIcon(r.icon, shapes[i % shapes.size], BlobTone.Primary) },
                trailing = r.badge?.let { b -> { b() } },
            )
        }
    }
}

private fun heatAction(a: String) = when (a) {
    "screen_dim" -> tr("Screen dimmed"); "live_off" -> tr("Live view off"); "downloads_paused" -> tr("Downloads paused")
    "fps_reduced" -> tr("Lower frame rate"); "shutdown_pending" -> tr("Shutting down soon"); else -> a
}

/**
 * Health's heat headline and shutdown line (A51). The 85 °C shutdown is judged on the battery
 * (board NTC, `battery_c`); the chip runs near 90 °C in normal use. In recorderd switch boots the
 * camera reports no battery reading, and the headline showed the chip's 90° as "Heat now" next to
 * "battery shutdown at 85°". The headline now names the sensor it shows, and the line needs
 * battery readings.
 */
object HealthHeat {
    data class Headline(val label: String, val valueC: Double?, val detail: String?)

    fun headline(t: Thermal?): Headline {
        val battery = t?.batteryC
        val chip = t?.socC
        return when {
            battery != null -> Headline(tr("Battery now"), battery, chip?.let { tr("chip {0}", Format.degrees(it)) })
            chip != null -> Headline(tr("Chip now"), chip, tr("No battery reading from the camera"))
            else -> Headline(tr("Heat now"), null, null)
        }
    }

    /** The battery's shutdown line belongs on the chart only next to battery readings. */
    fun showsShutdownLine(samples: List<TempSample>): Boolean = samples.any { it.batteryC != null }
}

/** Health's "Up": the camera's last `uptime_s` plus the time since it arrived. */
object HealthUptime {
    const val TICK_MS = 15_000L

    /** Counts on only while [connected]; offline it stays the camera's last report. */
    fun now(reportedS: Long, receivedMs: Long, nowMs: Long, connected: Boolean): Long =
        if (connected) reportedS + ((nowMs - receivedMs).coerceAtLeast(0) / 1000) else reportedS
}

private fun volts(mv: Int) = "%.1f V".format(Locale.getDefault(), mv / 1000.0)
