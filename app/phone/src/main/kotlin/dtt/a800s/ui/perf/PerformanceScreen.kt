package dtt.a800s.ui.perf

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.SpeedUnit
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
import dtt.a800s.ui.common.BoardSwitch
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Chevron
import dtt.a800s.ui.common.GroupButton
import dtt.a800s.ui.common.Segmented
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt

class PerfNav(
    val back: () -> Unit,
    val tests: () -> Unit,
    val laps: () -> Unit,
    val history: () -> Unit,
    val garage: () -> Unit,
    val result: (String) -> Unit,
)

/**
 * Performance: the live dashboard (speed, the test state in the camera's words and §17.4
 * colours, GPS quality, a friction circle), Arm and Cancel, the newest result, and the way to
 * tests, laps, history and the garage. The camera does the timing; the phone only shows it.
 */
@Composable
fun PerformanceScreen(vm: PerformanceViewModel, nav: PerfNav) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
    HapticOutcomes(vm.outcomes)
    Box(Modifier.fillMaxSize()) {
        SubScreen(tr("Performance"), nav.back) {
            Column(Modifier.padding(horizontal = 16.dp).padding(bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
                Dashboard(ui)
                Controls(ui, vm, nav)
                ui.last?.let { LastResult(it, ui.unit, { nav.result(it.id) }, vm::dismissLast) }
                Sections(ui, nav)
                Settings(ui, vm)
            }
        }
        SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).navigationBarsPadding().padding(bottom = 8.dp))
    }
}

@Composable
private fun Dashboard(ui: DashboardUi) {
    val s = MaterialTheme.colorScheme
    val smp = ui.sample
    val mirror = if (ui.settings.hudMirror) Modifier.graphicsLayer(scaleX = -1f) else Modifier
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(28.dp)).background(s.surfaceContainerHigh).then(mirror).padding(18.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            StatePill(ui.word, ui.tone, Modifier.semantics { liveRegion = LiveRegionMode.Polite })
            Box(Modifier.weight(1f))
            Txt(PerfFormat.gps(ui.state?.gps), BoardText.rowSub, color = s.onSurfaceVariant, maxLines = 1)
        }
        val speed = PerfFormat.speedNumber(smp?.speedMps, ui.unit)
        Row(
            Modifier.fillMaxWidth().semantics(mergeDescendants = true) { contentDescription = tr("Speed {0}", PerfFormat.speed(smp?.speedMps, ui.unit)) },
            verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Txt(speed, style = Dt.style(92f, 700, width = 120, lineHeight = 1f, tabular = true), color = s.onSurface)
            Txt(ui.unit.label, style = Dt.style(18f, 600), color = s.onSurfaceVariant, modifier = Modifier.padding(bottom = 14.dp))
        }
        Txt(ui.hint, BoardText.body, color = s.onSurfaceVariant)
        smp?.run?.let { r ->
            Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
                Figure(PerfFormat.seconds(r.elapsedS), tr("Running"), color = toneColor(ui.tone))
                Figure(PerfFormat.distance(r.distanceM, ui.unit), tr("Distance"))
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp)) {
            GCircle(ui.gTrail, ui.peakG)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Figure(PerfFormat.speed(smp?.maxSpeedMps, ui.unit), tr("Max"))
                Figure(PerfFormat.speed(smp?.avgSpeedMps, ui.unit), tr("Average"))
                Figure(PerfFormat.g(ui.peakG.takeIf { it > 0 }), tr("Peak g"))
            }
        }
    }
}

@Composable
private fun Controls(ui: DashboardUi, vm: PerformanceViewModel, nav: PerfNav) {
    val can = ui.connected && ui.available && !ui.busy
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        BoardRow(
            ui.testLabel, groupShape(0, 1), subtitle = tr("Test · tap to change"),
            leading = { BlobIcon(BoardIcons.Timer, BlobShapes.Cookie, BlobTone.Primary) },
            onClick = nav.tests, onClickLabel = tr("Choose a test"), trailing = { Chevron() },
        )
        Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
            if (ui.armed) {
                GroupButton(tr("Cancel"), BoardIcons.Close, vm::cancel, 0, 2, weight = 1.4f, primary = true, enabled = can)
            } else {
                GroupButton(tr("Arm"), BoardIcons.Target, vm::arm, 0, 2, weight = 1.4f, primary = true, enabled = can)
            }
            GroupButton(tr("Reset"), BoardIcons.History, vm::speedReset, 1, 2, enabled = can, contentDescription = tr("Reset max, average and trip"))
        }
    }
}

@Composable
private fun LastResult(r: dtt.a800s.camera.perf.PerfResult, unit: SpeedUnit, open: () -> Unit, dismiss: () -> Unit) {
    val s = MaterialTheme.colorScheme
    val (qb, qf) = qualityColors(r.quality)
    Row(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(22.dp)).background(s.primaryContainer)
            .clickable(role = Role.Button, onClickLabel = tr("Open the result"), onClick = open).padding(16.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Txt(PerfFormat.title(r), BoardText.rowTitle, color = s.onPrimaryContainer)
            Txt(PerfFormat.headline(r), Dt.style(34f, 700, width = 118, lineHeight = 1f, tabular = true), color = s.onPrimaryContainer)
            val extra = listOfNotNull(
                r.trapSpeedMps?.let { tr("Trap {0}", PerfFormat.speed(it, unit)) },
                r.distanceM?.takeIf { r.kind == Perf.DECEL }?.let { PerfFormat.distance(it, unit) },
                slopeWords(r.slopePct),
            ).joinToString(" · ")
            if (extra.isNotEmpty()) Txt(extra, BoardText.rowSub, color = s.onPrimaryContainer)
        }
        Column(horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Badge(PerfFormat.quality(r.quality), qb, qf)
            Txt(tr("Dismiss"), BoardText.rowSub, color = s.onPrimaryContainer, modifier = Modifier.clickable(role = Role.Button, onClick = rememberHaptics().onClick(action = dismiss)).padding(4.dp))
        }
    }
}

@Composable
private fun Sections(ui: DashboardUi, nav: PerfNav) {
    BoardGroup {
        BoardRow(
            tr("Laps"), groupShape(0, 3), subtitle = ui.state?.lap?.let { l -> if (l.state == "off") tr("Start/finish line and lap times") else trn(l.laps, "{0} lap · best {1}", "{0} laps · best {1}", PerfFormat.lap(l.bestLapS)) },
            leading = { BlobIcon(BoardIcons.Route, BlobShapes.Clover, BlobTone.Tertiary) }, onClick = nav.laps, trailing = { Chevron() },
        )
        BoardRow(
            tr("History"), groupShape(1, 3), subtitle = tr("Results, graphs, sharing and export"),
            leading = { BlobIcon(BoardIcons.History, BlobShapes.Pent, BlobTone.Secondary) }, onClick = nav.history, trailing = { Chevron() },
        )
        BoardRow(
            tr("Garage"), groupShape(2, 3), subtitle = ui.vehicle?.let { "${it.name} · ${it.summary}" } ?: tr("Add your car for power estimates"),
            leading = { BlobIcon(BoardIcons.Car, BlobShapes.Sunny, BlobTone.Primary) }, onClick = nav.garage, trailing = { Chevron() },
        )
    }
}

@Composable
private fun Settings(ui: DashboardUi, vm: PerformanceViewModel) {
    val s = MaterialTheme.colorScheme
    BoardSection(tr("Settings"))
    Segmented(SpeedUnit.entries, ui.unit, { it.label }, vm::setUnit)
    BoardGroup {
        BoardRow(
            tr("Mirror for windscreen"), groupShape(0, 2), subtitle = tr("Flip the dashboard to read its reflection"),
            toggled = ui.settings.hudMirror, onToggle = vm::setMirror, trailing = { BoardSwitch(ui.settings.hudMirror, null) },
        )
        var open by remember { mutableStateOf(false) }
        val haptics = rememberHaptics()
        val mode = ui.state?.gps?.mode
        BoardRow(
            tr("Satellites"), groupShape(1, 2), subtitle = PerformanceViewModel.GPS_MODES[mode] ?: mode ?: "–",
            onClick = { open = true }, enabled = ui.connected && ui.available, onClickLabel = tr("Choose satellite systems"),
            trailing = {
                Box {
                    Chevron()
                    DropdownMenu(open, { open = false }) {
                        PerformanceViewModel.GPS_MODES.forEach { (k, label) ->
                            DropdownMenuItem(text = { Txt(label, BoardText.body, color = s.onSurface) }, onClick = haptics.onClick { open = false; vm.setGpsMode(k) })
                        }
                    }
                }
            },
        )
    }
}
