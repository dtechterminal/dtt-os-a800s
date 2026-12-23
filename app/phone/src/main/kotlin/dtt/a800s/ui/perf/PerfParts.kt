package dtt.a800s.ui.perf

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfGps
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.camera.perf.PerfResult
import dtt.a800s.camera.perf.SpeedUnit
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/** Words and numbers for the Performance screens (pure; unit-tested). */
object PerfFormat {
    fun seconds(s: Double?): String = s?.let { String.format(Locale.ROOT, "%.2f s", it) } ?: "–"

    /** A lap time: 1:23.45, or 45.67 s under a minute. */
    fun lap(s: Double?): String {
        if (s == null) return "–"
        if (s < 60) return String.format(Locale.ROOT, "%.2f", s)
        val m = (s / 60).toInt()
        return String.format(Locale.ROOT, "%d:%05.2f", m, s - m * 60)
    }

    fun delta(s: Double?): String = s?.let { String.format(Locale.ROOT, "%+.2f", if (abs(it) < 0.005) 0.0 else it) } ?: "–"

    fun speed(mps: Double?, u: SpeedUnit): String = mps?.let { "${u.of(it).roundToInt()} ${u.label}" } ?: "–"

    fun speedNumber(mps: Double?, u: SpeedUnit): String = mps?.let { "${u.of(it).roundToInt()}" } ?: "–"

    fun distance(m: Double?, u: SpeedUnit): String = when {
        m == null -> "–"
        u == SpeedUnit.MPH -> if (m >= Perf.MILE / 4) String.format(Locale.ROOT, "%.2f mi", m / Perf.MILE) else "${(m / Perf.FOOT).roundToInt()} ft"
        m >= 1000 -> String.format(Locale.ROOT, "%.2f km", m / 1000)
        else -> String.format(Locale.ROOT, "%.1f m", m)
    }

    fun g(g: Double?): String = g?.let { String.format(Locale.ROOT, "%.2f g", it) } ?: "–"

    fun pct(p: Double?): String = p?.let { String.format(Locale.ROOT, "%+.1f %%", it) } ?: "–"

    fun power(w: Double?, u: dtt.a800s.camera.perf.PowerUnit): String = w?.let { "${(it / u.watts).roundToInt()} ${u.label}" } ?: "–"

    fun quality(q: String): String = when (q) {
        Perf.GOOD -> tr("Good GPS")
        Perf.FAIR -> tr("Fair GPS")
        Perf.POOR -> tr("Poor GPS")
        else -> "GPS"
    }

    fun gps(g: PerfGps?): String {
        if (g == null) return "GPS –"
        val fix = g.fix
        if (fix == null || fix == "none") return tr("No fix")
        val rate = g.rateHz?.let { if (it % 1.0 == 0.0) "${it.toInt()} Hz" else String.format(Locale.ROOT, "%.1f Hz", it) }
        return listOfNotNull(g.satellites?.let { trn(it, "{0} sats", "{0} sats") }, rate, fix.uppercase()).joinToString(" · ")
    }

    private val WHEN: DateTimeFormatter get() = DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT)

    fun whenStarted(r: PerfResult, zone: ZoneId = ZoneId.systemDefault()): String =
        r.startedAt?.let { WHEN.format(it.atZone(zone)) } ?: r.localTime?.replace('T', ' ') ?: r.id

    /** The result's title: its test label, or "Lap session". */
    fun title(r: PerfResult): String = when {
        r.kind == Perf.LAP -> tr("Lap session")
        r.test != null -> PerfMath.label(r.test!!)
        else -> r.kind
    }

    /** The headline figure: the time, or the best lap. */
    fun headline(r: PerfResult): String = if (r.kind == Perf.LAP) lap(r.timeS) else seconds(r.timeS)

    fun ago(t: Instant?, now: Instant): String {
        if (t == null) return ""
        val d = (now.epochSecond - t.epochSecond).coerceAtLeast(0)
        return when {
            d < 90 -> tr("just now")
            d < 3600 -> tr("{0} min ago", d / 60)
            d < 86_400 -> tr("{0} h ago", d / 3600)
            else -> tr("{0} d ago", d / 86_400)
        }
    }
}

/** The §17.4 state colours: waiting amber, armed green, running blue, done white, no fix red. */
@Composable
fun toneColor(t: PerfMath.Tone): Color = when (t) {
    PerfMath.Tone.WAITING -> Color(0xFFFFB547)
    PerfMath.Tone.ARMED -> Color(0xFF4CD787)
    PerfMath.Tone.RUNNING -> Color(0xFF5AA9FF)
    PerfMath.Tone.DONE -> Color.White
    PerfMath.Tone.POOR -> LocalFixedColors.current.recording
    PerfMath.Tone.IDLE -> MaterialTheme.colorScheme.outline
}

@Composable
fun qualityColors(q: String): Pair<Color, Color> {
    val f = LocalFixedColors.current
    val s = MaterialTheme.colorScheme
    return when (q) {
        Perf.GOOD -> f.goodContainer to f.onGoodContainer
        Perf.FAIR -> f.heatContainer to f.onHeatContainer
        else -> s.errorContainer to s.onErrorContainer
    }
}

/** A dot and a word: the test state as the camera shows it. */
@Composable
fun StatePill(word: String, tone: PerfMath.Tone, modifier: Modifier = Modifier) {
    val s = MaterialTheme.colorScheme
    Row(
        modifier.heightIn(min = 32.dp).clip(RoundedCornerShape(16.dp)).background(s.surfaceContainerHighest).padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Box(Modifier.size(10.dp).clip(CircleShape).background(toneColor(tone)))
        Txt(word, style = Dt.style(13f, 700, tracking = 0.04f), color = s.onSurface, maxLines = 1)
    }
}

/**
 * A friction circle: the live lateral/longitudinal g as a dot with a short trail, rings at
 * 0.5 g and 1 g, and the peak so far.
 */
@Composable
fun GCircle(trail: List<Pair<Double, Double>>, peakG: Double, modifier: Modifier = Modifier, size: Dp = 132.dp) {
    val s = MaterialTheme.colorScheme
    val now = trail.lastOrNull()
    val desc = now?.let { tr("Lateral {0}, longitudinal {1}, peak {2}", PerfFormat.g(it.first), PerfFormat.g(it.second), PerfFormat.g(peakG)) } ?: tr("No acceleration reading")
    Box(modifier.size(size).semantics { contentDescription = desc }, contentAlignment = Alignment.Center) {
        Canvas(Modifier.size(size)) {
            val r = this.size.minDimension / 2
            val c = center
            val full = 1.2 // g at the rim
            drawCircle(s.surfaceContainerHighest, r, c)
            drawCircle(s.outlineVariant, r * (0.5 / full).toFloat(), c, style = Stroke(1.dp.toPx()))
            drawCircle(s.outlineVariant, r * (1.0 / full).toFloat(), c, style = Stroke(1.dp.toPx()))
            drawLine(s.outlineVariant, Offset(c.x - r, c.y), Offset(c.x + r, c.y), 1.dp.toPx())
            drawLine(s.outlineVariant, Offset(c.x, c.y - r), Offset(c.x, c.y + r), 1.dp.toPx())
            if (peakG > 0) {
                drawCircle(s.tertiary, r * (min(peakG, full) / full).toFloat(), c, style = Stroke(1.5.dp.toPx(), pathEffect = PathEffect.dashPathEffect(floatArrayOf(6f, 6f))))
            }
            fun at(p: Pair<Double, Double>): Offset {
                val x = (p.first.coerceIn(-full, full) / full * r).toFloat()
                // Speeding up draws upward.
                val y = (-p.second.coerceIn(-full, full) / full * r).toFloat()
                return Offset(c.x + x, c.y + y)
            }
            trail.forEachIndexed { i, p ->
                val a = (i + 1f) / trail.size
                drawCircle(s.primary.copy(alpha = 0.15f + 0.35f * a), 3.dp.toPx(), at(p))
            }
            now?.let { drawCircle(s.primary, 7.dp.toPx(), at(it)) }
        }
    }
}

/** One line of a chart. */
data class Series(val points: List<Pair<Double, Double>>, val color: Color, val dashed: Boolean = false)

/**
 * A plain line chart on the phone's surface colours: x and y from zero (or the data's minimum),
 * light grid lines, and the axis ends as labels.
 */
@Composable
fun LineChart(
    series: List<Series>,
    xLabel: (Double) -> String,
    yLabel: (Double) -> String,
    description: String,
    modifier: Modifier = Modifier,
    height: Dp = 180.dp,
    marks: List<Pair<Double, String>> = emptyList(),
    /** Start the x axis at zero (time, distance); off for run numbers. */
    fromZero: Boolean = true,
) {
    val s = MaterialTheme.colorScheme
    val all = series.flatMap { it.points }
    if (all.size < 2) {
        Box(modifier.fillMaxWidth().height(height), contentAlignment = Alignment.Center) {
            Txt(tr("Not enough points to draw"), BoardText.rowSub, color = s.onSurfaceVariant)
        }
        return
    }
    val x0 = if (fromZero) min(0.0, all.minOf { it.first }) else all.minOf { it.first }
    val x1 = max(x0 + 1e-6, all.maxOf { it.first })
    val y0 = min(0.0, all.minOf { it.second })
    val y1 = max(y0 + 1e-6, all.maxOf { it.second }) * 1.05
    Column(modifier.fillMaxWidth()) {
        Row(Modifier.fillMaxWidth()) {
            Txt(yLabel(y1 / 1.05), BoardText.figureLabel, color = s.onSurfaceVariant)
        }
        Canvas(Modifier.fillMaxWidth().height(height).semantics { contentDescription = description }) {
            val w = size.width
            val h = size.height
            fun px(x: Double) = ((x - x0) / (x1 - x0) * w).toFloat()
            fun py(y: Double) = (h - (y - y0) / (y1 - y0) * h).toFloat()
            for (i in 0..4) {
                val y = h * i / 4f
                drawLine(s.outlineVariant.copy(alpha = 0.6f), Offset(0f, y), Offset(w, y), 1f)
            }
            if (y0 < 0) drawLine(s.outline, Offset(0f, py(0.0)), Offset(w, py(0.0)), 1.dp.toPx())
            for ((x, _) in marks) {
                drawLine(s.tertiary.copy(alpha = 0.7f), Offset(px(x), 0f), Offset(px(x), h), 1.dp.toPx(), pathEffect = PathEffect.dashPathEffect(floatArrayOf(8f, 8f)))
            }
            for (ser in series) {
                if (ser.points.size < 2) continue
                val path = Path()
                ser.points.forEachIndexed { i, (x, y) -> if (i == 0) path.moveTo(px(x), py(y)) else path.lineTo(px(x), py(y)) }
                drawPath(
                    path, ser.color,
                    style = Stroke(2.5.dp.toPx(), pathEffect = if (ser.dashed) PathEffect.dashPathEffect(floatArrayOf(12f, 10f)) else null),
                )
            }
        }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            Txt(xLabel(x0), BoardText.figureLabel, color = s.onSurfaceVariant)
            if (marks.isNotEmpty()) Txt(marks.joinToString("  ") { it.second }, BoardText.figureLabel, color = s.tertiary, maxLines = 1)
            Txt(xLabel(x1), BoardText.figureLabel, color = s.onSurfaceVariant)
        }
    }
}

/** A labelled figure in a row of figures. */
@Composable
fun Figure(value: String, label: String, modifier: Modifier = Modifier, color: Color = MaterialTheme.colorScheme.onSurface) {
    Column(modifier) {
        Txt(value, style = Dt.style(22f, 650, width = 115, lineHeight = 1.1f, tabular = true), color = color, maxLines = 1)
        Txt(label, style = BoardText.figureLabel, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
    }
}

/** Grade words for a result: "Level", "Uphill 1.4 %", "Downhill 2.0 %". */
fun slopeWords(pct: Double?): String? = pct?.let {
    when {
        abs(it) < 0.3 -> tr("Level")
        it > 0 -> tr("Uphill {0} %", String.format(Locale.ROOT, "%.1f", it))
        else -> tr("Downhill {0} %", String.format(Locale.ROOT, "%.1f", -it))
    }
}
