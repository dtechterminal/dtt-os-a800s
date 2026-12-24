package dtt.a800s.ui.perf

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfExport
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Chevron
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.GoodBadge
import dtt.a800s.ui.common.GroupButton
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * One result: the time, GPS quality and what lowered it, the road grade with a level-road
 * estimate, speed graphs, splits (and a timeslip for distance tests), a power estimate for the
 * garage car, laps, the clips that recorded it, and share, export and delete. [onDeleted]: the
 * result is gone, so the screen closes by itself.
 */
@Composable
fun PerfResultScreen(vm: PerfResultViewModel, files: DeviceFiles, onBack: () -> Unit, onDeleted: () -> Unit = onBack, onClip: (clipId: String, atS: Double) -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val gate = rememberUserGate()
    val scope = rememberCoroutineScope()
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(vm) { vm.share.collect { context.startActivity(files.share(listOf(it.file), it.mime)) } }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
    HapticOutcomes(vm.outcomes)
    LaunchedEffect(ui.deleted) { if (ui.deleted) onDeleted() }
    val s = MaterialTheme.colorScheme
    Box(Modifier.fillMaxSize()) {
        SubScreen(ui.detail?.result?.let(PerfFormat::title) ?: tr("Result"), onBack) {
            Column(Modifier.padding(horizontal = 16.dp).padding(bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
                ui.offline?.let { if (ui.detail == null) OfflineCard(it, extra = tr("The result loads once the camera is back.")) }
                if (ui.loading) Box(Modifier.fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) { CircularWavyProgressIndicator() }
                ui.error?.let { Txt(it, BoardText.body, color = s.error) }
                val d = ui.detail ?: return@Column
                Headline(ui)
                Charts(ui)
                Splits(ui)
                Power(ui)
                if (d.laps.isNotEmpty()) Laps(ui, vm)
                if (d.result.clips.isNotEmpty()) {
                    BoardSection(tr("Video"))
                    BoardGroup {
                        d.result.clips.forEachIndexed { i, c ->
                            BoardRow(
                                if (d.result.clips.size == 1) tr("Play the run") else tr("Play part {0} of {1}", i + 1, d.result.clips.size), groupShape(i, d.result.clips.size),
                                subtitle = tr("{0} · from {1} to {2} into the clip", c.clipId, PerfFormat.seconds(c.clipFromS), PerfFormat.seconds(c.clipToS)),
                                leading = { BlobIcon(BoardIcons.Videocam, BlobShapes.Burst, BlobTone.Secondary) },
                                onClick = { onClip(c.clipId, c.clipFromS) }, trailing = { Chevron() },
                            )
                        }
                    }
                }
                BoardSection(tr("Share and export"))
                Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
                    GroupButton(tr("Card"), BoardIcons.Share, {
                        scope.launch {
                            val f = withContext(Dispatchers.Default) { ShareCard.write(ShareCard.render(d, ui.unit, ui.vehicle), files.perf, d.result.id) }
                            context.startActivity(files.share(listOf(f), "image/png"))
                        }
                    }, 0, 3, primary = true, enabled = !ui.busy, contentDescription = tr("Share a result card"))
                    GroupButton("CSV", BoardIcons.Download, { vm.export(PerfExport.CSV) }, 1, 3, enabled = !ui.busy, contentDescription = tr("Export CSV"))
                    GroupButton("VBO", BoardIcons.Download, { vm.export(PerfExport.VBO) }, 2, 3, enabled = !ui.busy, contentDescription = tr("Export VBO"))
                }
                BoardRow(
                    tr("Delete from the camera"), groupShape(0, 1), titleStyle = BoardText.rowTitle.copy(color = s.error),
                    leading = { BlobIcon(BoardIcons.Delete, BlobShapes.Pent, BlobTone.Heat) },
                    onClick = { gate.check(tr("Delete this result from the camera")) { vm.delete() } }, enabled = !ui.busy,
                )
            }
        }
        SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).navigationBarsPadding().padding(bottom = 8.dp))
    }
}

@Composable
private fun Headline(ui: ResultUi) {
    val s = MaterialTheme.colorScheme
    val r = ui.detail!!.result
    val (qb, qf) = qualityColors(r.quality)
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(28.dp)).background(s.surfaceContainerHigh).padding(18.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Txt(PerfFormat.whenStarted(r), BoardText.rowSub, color = s.onSurfaceVariant, modifier = Modifier.weight(1f))
            Badge(PerfFormat.quality(r.quality), qb, qf)
        }
        Txt(PerfFormat.headline(r), Dt.style(64f, 700, width = 118, lineHeight = 1f, tabular = true), color = s.onSurface)
        if (r.kind == Perf.LAP) Txt(tr("Best lap"), BoardText.rowSub, color = s.onSurfaceVariant)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(22.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            r.distanceM?.let { Figure(PerfFormat.distance(it, ui.unit), if (r.kind == Perf.DECEL) tr("Stopping distance") else tr("Distance")) }
            r.startSpeedMps?.takeIf { r.kind != Perf.LAP && r.test?.isStanding != true }?.let { Figure(PerfFormat.speed(it, ui.unit), tr("Start speed")) }
            r.trapSpeedMps?.let { Figure(PerfFormat.speed(it, ui.unit), tr("Trap speed")) }
            r.mfddMps2?.let { Figure(String.format(java.util.Locale.ROOT, "%.1f m/s²", it), tr("Mean full decel.")) }
            r.peakG?.let { Figure(PerfFormat.g(it), tr("Peak")) }
            r.laps?.let { Figure("$it", tr("Laps")) }
        }
        val road = slopeWords(r.slopePct)
        if (road != null) {
            val flagged = !PerfMath.isLevel(r, ui.settings.slopeLimitPct)
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Txt(
                    road + (r.elevationChangeM?.let { String.format(java.util.Locale.ROOT, " (%+.1f m)", it) } ?: ""),
                    BoardText.rowTitle, color = if (flagged) s.tertiary else s.onSurface,
                )
                if (!flagged) GoodBadge(tr("Level enough"))
            }
            ui.levelTime?.let { Txt(tr("On a level road: about {0} (an estimate; the measured time stands)", PerfFormat.seconds(it)), BoardText.rowSub, color = s.onSurfaceVariant) }
        }
        val how = when (r.timing) { "fused" -> tr("Timed from GPS with the accelerometer"); "gps" -> tr("Timed from GPS"); else -> null }
        val notes = ui.qualityNotes
        Txt(
            listOfNotNull(how, String.format(java.util.Locale.ROOT, "%.0f Hz", r.rateHz).takeIf { r.rateHz > 0 }, r.minSatellites?.let { trn(it, "{0} satellites", "{0} satellites") })
                .joinToString(" · ") + if (notes.isNotEmpty()) "\n" + notes.joinToString(" · ") else "",
            BoardText.rowSub, color = s.onSurfaceVariant,
        )
    }
}

@Composable
private fun Charts(ui: ResultUi) {
    val s = MaterialTheme.colorScheme
    val d = ui.detail!!
    val run = d.trace.filter { it.tS >= 0 }
    if (run.size < 2) return
    BoardSection(tr("Graphs"))
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(22.dp)).background(s.surfaceContainerLow).padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Txt(tr("Speed over time"), BoardText.rowTitle)
        val marks = ui.speedSplits.map { it.timeS to "" }
        LineChart(
            listOf(Series(run.map { it.tS to ui.unit.of(it.speedMps) }, s.primary)),
            xLabel = { PerfFormat.seconds(it) }, yLabel = { "${it.toInt()} ${ui.unit.label}" },
            description = tr("Speed over {0}, up to {1}", PerfFormat.seconds(run.last().tS), PerfFormat.speed(run.maxOf { it.speedMps }, ui.unit)),
            marks = marks,
        )
        Txt(tr("Speed over distance"), BoardText.rowTitle)
        LineChart(
            listOf(Series(run.map { ui.unit.distance(it.distanceM) to ui.unit.of(it.speedMps) }, s.tertiary)),
            xLabel = { "${it.toInt()} ${ui.unit.distanceLabel}" }, yLabel = { "${it.toInt()} ${ui.unit.label}" },
            description = tr("Speed over {0}", PerfFormat.distance(run.last().distanceM, ui.unit)),
        )
        val g = run.mapNotNull { p -> p.gLong?.let { p.tS to it } }
        if (g.size > 1) {
            Txt(tr("Acceleration"), BoardText.rowTitle)
            LineChart(
                listOf(Series(g, s.secondary)), xLabel = { PerfFormat.seconds(it) }, yLabel = { PerfFormat.g(it) },
                description = tr("Longitudinal acceleration, peak {0}", PerfFormat.g(g.maxOf { kotlin.math.abs(it.second) })), height = 120.dp,
            )
        }
    }
}

@Composable
private fun Splits(ui: ResultUi) {
    val speed = ui.speedSplits
    val slip = ui.timeslip
    if (speed.isEmpty() && slip.isEmpty()) return
    if (slip.isNotEmpty()) {
        BoardSection(tr("Timeslip"))
        SplitTable(slip.map { Triple(it.label, PerfFormat.seconds(it.timeS), PerfFormat.speed(it.speedMps, ui.unit)) })
    }
    if (speed.isNotEmpty()) {
        BoardSection(tr("Splits"))
        SplitTable(speed.map { Triple(it.label, PerfFormat.seconds(it.timeS), PerfFormat.distance(it.distanceM, ui.unit)) })
    }
}

@Composable
private fun SplitTable(rows: List<Triple<String, String, String>>) {
    val s = MaterialTheme.colorScheme
    Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(22.dp)).background(s.surfaceContainerLow).padding(horizontal = 16.dp, vertical = 8.dp)) {
        rows.forEach { (a, b, c) ->
            Row(Modifier.fillMaxWidth().padding(vertical = 7.dp), verticalAlignment = Alignment.CenterVertically) {
                Txt(a, BoardText.body, color = s.onSurface, modifier = Modifier.weight(1f))
                Txt(b, Dt.style(15f, 650, tabular = true), color = s.onSurface, modifier = Modifier.width(96.dp))
                Txt(c, Dt.style(13f, tabular = true), color = s.onSurfaceVariant, modifier = Modifier.width(88.dp))
            }
        }
    }
}

@Composable
private fun Power(ui: ResultUi) {
    val s = MaterialTheme.colorScheme
    val d = ui.detail!!
    if (d.result.kind != Perf.ACCEL) return
    BoardSection(tr("Power estimate"))
    val p = ui.power
    val v = ui.vehicle
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(22.dp)).background(s.surfaceContainerLow).padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (v == null) {
            Txt(tr("Add your car in the garage (its weight) to estimate power from this run."), BoardText.body, color = s.onSurfaceVariant)
            return@Column
        }
        if (p == null) {
            Txt(tr("Not enough of the run to estimate power."), BoardText.body, color = s.onSurfaceVariant)
            return@Column
        }
        Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
            Figure(PerfFormat.power(p.peakEngineW, ui.settings.power), tr("Engine (est.)"))
            Figure(PerfFormat.power(p.peakWheelW, ui.settings.power), tr("At the wheels"))
            Figure(PerfFormat.speed(p.speedAtPeakMps, ui.unit), tr("Peak at"))
        }
        LineChart(
            listOf(Series(p.curve.map { ui.unit.of(it.speedMps) to it.wheelW / ui.settings.power.watts }, s.primary)),
            xLabel = { "${it.toInt()} ${ui.unit.label}" }, yLabel = { "${it.toInt()} ${ui.settings.power.label}" },
            description = tr("Wheel power against speed, peak {0}", PerfFormat.power(p.peakWheelW, ui.settings.power)), height = 140.dp,
        )
        Txt(
            p.gradePct?.let {
                tr(
                    "{0}, {1} kg with driver, {2} % drivetrain loss, corrected for a {3} % grade. From GPS speed: a guide, not a dyno.",
                    v.name, v.massKg.toInt(), v.lossPct.toInt(), String.format(java.util.Locale.ROOT, "%+.1f", it),
                )
            } ?: tr("{0}, {1} kg with driver, {2} % drivetrain loss. From GPS speed: a guide, not a dyno.", v.name, v.massKg.toInt(), v.lossPct.toInt()),
            BoardText.rowSub, color = s.onSurfaceVariant,
        )
    }
}

@Composable
private fun Laps(ui: ResultUi, vm: PerfResultViewModel) {
    val s = MaterialTheme.colorScheme
    val laps = ui.detail!!.laps
    val best = laps.minByOrNull { it.timeS }?.n
    BoardSection(tr("Laps"))
    LineChart(
        listOf(Series(laps.map { it.n.toDouble() to it.timeS }, s.primary)),
        xLabel = { tr("lap {0}", it.toInt()) }, yLabel = { PerfFormat.lap(it) }, fromZero = false,
        description = trn(laps.size, "{0} lap, best {1}", "{0} laps, best {1}", PerfFormat.lap(laps.minOfOrNull { it.timeS })), height = 120.dp,
    )
    BoardGroup {
        laps.forEachIndexed { i, l ->
            BoardRow(
                tr("Lap {0}", l.n) + "  " + PerfFormat.lap(l.timeS), groupShape(i, laps.size),
                subtitle = "${PerfFormat.speed(l.minSpeedMps, ui.unit)} – ${PerfFormat.speed(l.maxSpeedMps, ui.unit)} · ${PerfFormat.distance(l.distanceM, ui.unit)}",
                onClick = { vm.useAsReference(l.n) }, onClickLabel = tr("Use as the reference lap"),
                trailing = if (l.n == best) ({ GoodBadge(tr("Best")) }) else null,
            )
        }
    }
    Txt(tr("Tap a lap to race against it in the next session."), BoardText.rowSub, color = s.onSurfaceVariant)
}
