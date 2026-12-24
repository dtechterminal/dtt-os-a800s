package dtt.a800s.ui.library

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.runtime.saveable.rememberSaveable
import dtt.a800s.ui.common.ImmersiveWhile
import dtt.a800s.ui.common.LandscapeWhile
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.camera.logic.Trips
import dtt.a800s.i18n.I18n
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
import dtt.a800s.transfer.Destination
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.OfflineRow
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.GroupButton
import dtt.a800s.ui.common.JpegImage
import dtt.a800s.ui.common.PictureIconButton
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.common.fromStart
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticChanges
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.map.MapContent
import dtt.a800s.ui.map.MapMarker
import dtt.a800s.ui.map.TrackMap
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Viewer board: the clip's pictures with the rear inset and peak g, its timeline with the impact
 * marked, the title with its lock badge, speed and g, the route map (else the files), Save front + rear
 * (split: front only, rear only), Share and Unlock (Not an event, UI-8) or Lock.
 *
 * Play (over the front picture, or a tap on the rear inset) fetches that camera's file to the
 * phone and plays it, a full-size file while it still downloads, in place of the pictures
 * ([ClipVideo]: play/pause, seek bar, time); Switch camera plays the other one. Differences from the board, all for "real values or nothing": the
 * timeline below shows the clip's length and the impact when the GPS log places one (the player
 * has its own seek bar); figures the clip doesn't have are left out; Trim is left out (no
 * trimming yet). Incident pack (UI-8) and the clip's files are in the More menu.
 */
@Composable
fun ViewerScreen(vm: ViewerViewModel, files: DeviceFiles, onBack: () -> Unit, onTrip: (startS: Long) -> Unit = {}) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val context = LocalContext.current
    LaunchedEffect(vm) { vm.share.collect { (f, mime) -> context.startActivity(files.share(f, mime)) } }
    HapticOutcomes(vm.outcomes)
    HapticChanges(vm.ui) { before, now -> playbackHaptic(before.playback, now.playback) }
    val c = ui.clip
    val density = LocalDensity.current
    val statusTop = with(density) { WindowInsets.statusBars.getTop(this).toDp() }
    val navBottom = with(density) { WindowInsets.navigationBars.getBottom(this).toDp() }
    val impact = c?.let { impactOffset(it, ui.place) }
    // What the player shows, ms into the clip; only the map (outside composition) and the speed read it.
    val played = remember { mutableLongStateOf(0L) }
    val screen = LocalConfiguration.current
    // The whole picture at the screen's width; where that leaves too little below (landscape), lower.
    val pictureHeight = minOf(screen.screenWidthDp * 9f / 16f, screen.screenHeightDp * 0.42f).dp
    // The player's full-screen button; Back leaves full screen first.
    var wantsFull by rememberSaveable { mutableStateOf(false) }
    val full = wantsFull && ui.playback?.error == null && ui.playback != null
    LandscapeWhile(full)
    ImmersiveWhile(full)
    BackHandler(enabled = full) { wantsFull = false }
    Surface(color = MaterialTheme.colorScheme.surface, modifier = Modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize()) {
            Pictures(ui, c, pictureHeight, statusTop, full, { wantsFull = it }, if (full) ({ wantsFull = false }) else onBack, onPack = vm::incidentPack, onPlay = { side -> vm.play(side) }, onFullQuality = { side, ms -> vm.play(side, fullQuality = true, fromMs = ms) }, onPlayerError = { vm.stopPlayback(it) }, onPosition = { played.longValue = it }, onWaiting = vm::playerWaiting, onPlayed = vm::playerAt, onStep = vm::step, impactS = impact)
            if (full) return@Column
            // The player has its own seek bar in this place; it does not show the impact.
            if (ui.playback?.playing != true || impact != null) c?.durationS?.let { Timeline(it, impact) }
            Column(
                Modifier.fillMaxWidth().weight(1f).padding(start = 16.dp, end = 16.dp, top = 14.dp, bottom = maxOf(28.dp, navBottom + 12.dp)),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                if (c != null) {
                    Heading(c, ui)
                    Figures(c, ui, { played.longValue }, impact != null)
                } else {
                    val note = ui.offline
                    if (note != null) OfflineCard(note, extra = tr("The clip opens once the camera is back."))
                    else Txt(ui.message ?: if (ui.retrying) tr("The camera isn't answering. Trying again…") else tr("Loading the clip…"), style = BoardText.body, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                val place = ui.place
                if (c != null && place != null) ClipMap(c, ui, place, { played.longValue }, onTrip, Modifier.fillMaxWidth().weight(1f).heightIn(min = 120.dp))
                else if (c != null) ClipFacts(c, ui.noPlace, Modifier.weight(1f))
                else Spacer(Modifier.weight(1f))
                ui.busy?.let { b ->
                    Column {
                        Txt(b, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        val p = ui.progress
                        if (p != null) LinearWavyProgressIndicator(progress = { p }, Modifier.fillMaxWidth().padding(top = 8.dp))
                        else LinearWavyProgressIndicator(Modifier.fillMaxWidth().padding(top = 8.dp))
                    }
                }
                ui.pack?.let { p ->
                    Txt(
                        listOf(
                            if (p.allVerified) tr("Incident pack verified on this phone") else tr("Incident pack failed verification"),
                            trn(p.verifications.size, "{0} file", "{0} files"), Format.bytes(p.sizeBytes),
                        ).joinToString(" · "),
                        style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                ui.playback?.note?.let { Txt(it, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant) }
                ui.playback?.error?.let { e ->
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Txt(e, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
                        PressTextButton(onClick = { vm.stopPlayback() }) { Text(tr("OK")) }
                    }
                }
                if (c != null) ui.message?.let { m ->
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Txt(m, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
                        PressTextButton(onClick = vm::messageShown) { Text(tr("OK")) }
                    }
                }
                // Saving, sharing and locking need the camera.
                val offline = ui.offline
                if (c != null && offline != null) OfflineRow(offline) else if (c != null) Actions(c, ui, vm)
            }
        }
    }
}

/**
 * The picture block, under the status bar: front thumbnail full width, rear inset bottom right, peak
 * g bottom left, Play in the middle; while a camera plays, its video in the same place with the
 * controls under it, and Switch camera beside More. [height]: the picture's own; with [full] it
 * takes the whole screen, and the buttons come and go with the player's controls.
 */
@Composable
private fun Pictures(
    ui: ViewerUi,
    c: Clip?,
    height: androidx.compose.ui.unit.Dp,
    statusTop: androidx.compose.ui.unit.Dp,
    full: Boolean,
    onFull: (Boolean) -> Unit,
    onBack: () -> Unit,
    onPack: () -> Unit,
    onPlay: (CameraSide) -> Unit,
    onFullQuality: (CameraSide, fromMs: Long) -> Unit,
    onPlayerError: (String) -> Unit,
    onPosition: (Long) -> Unit,
    onWaiting: (Boolean) -> Unit,
    onPlayed: (Long) -> Unit,
    onStep: (later: Boolean) -> Unit,
    impactS: Long?,
) {
    val pb = ui.playback
    val controls = remember { mutableStateOf(true) }
    Box(if (full) Modifier.fillMaxSize().background(Color.Black) else Modifier.fillMaxWidth()) {
        Column {
            if (!full) Box(Modifier.fillMaxWidth().height(statusTop).background(Color.Black))
            if (pb != null && pb.playing) {
                val which = when {
                    pb.side == CameraSide.FRONT -> if (pb.lowRes) tr("Front camera video, preview quality") else tr("Front camera video")
                    else -> if (pb.lowRes) tr("Rear camera video, preview quality") else tr("Rear camera video")
                }
                // One player for the preview and the full quality, but never for both cameras or two clips.
                key(ui.startS, pb.side) {
                    ClipVideo(
                        pb.file, pb.startMs, height, which, onPlayerError,
                        full = full, onFull = onFull, controls = controls, onPosition = onPosition, onPlayed = onPlayed,
                        stream = pb.stream, picture = if (pb.side == CameraSide.FRONT) ui.front else ui.rear, downloaded = pb.downloaded, onWaiting = onWaiting,
                        marks = listOfNotNull(impactS?.times(1_000)),
                        onPrevious = { onStep(false) }.takeIf { ui.previous != null }, onNext = { onStep(true) }.takeIf { ui.next != null },
                    ) { ms ->
                        // The camera burns its stamp into the full files only; the preview copy is clean.
                        if (pb.lowRes && c != null) {
                            Stamp(c.localTime.plusNanos(ms * 1_000_000), ui.speedAt(ms), Modifier.align(Alignment.BottomStart).padding(8.dp))
                            if (!full || controls.value || pb.upgrading) PreviewPill(pb, onClick = { onFullQuality(pb.side, ms) }, Modifier.align(Alignment.BottomEnd).padding(end = 8.dp))
                        }
                        if (pb.stalled) FetchingNote(tr("Waiting for the camera…"))
                    }
                }
            } else {
                Box((if (full) Modifier.fillMaxSize() else Modifier.fillMaxWidth().height(height)).background(Color.Black)) { FirstFrames(ui, c, onPlay, onStep) }
            }
        }
        if (full && pb?.playing == true && !controls.value) return@Box
        // In full screen the bars are away, and the camera hole is at a side.
        val edge = if (full) Modifier.windowInsetsPadding(WindowInsets.safeDrawing).padding(top = 6.dp) else Modifier.padding(top = statusTop + 6.dp)
        PictureIconButton(BoardIcons.Back, if (full) tr("Leave full screen") else tr("Back to Library"), onBack, edge.padding(start = 8.dp))
        if (c != null) {
            Row(Modifier.align(Alignment.TopEnd).then(edge).padding(end = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (pb != null && ui.playable.size > 1) {
                    val other = if (pb.side == CameraSide.FRONT) CameraSide.REAR else CameraSide.FRONT
                    PictureIconButton(BoardIcons.Videocam, if (other == CameraSide.FRONT) tr("Switch camera: play the front") else tr("Switch camera: play the rear"), { onPlay(other) })
                }
                MoreMenu(c, ui, onPack, Modifier)
            }
        }
    }
}

/** Both cameras' first frames, with Play or how far the fetch is. */
@Composable
private fun BoxScope.FirstFrames(ui: ViewerUi, c: Clip?, onPlay: (CameraSide) -> Unit, onStep: (later: Boolean) -> Unit) {
    val fixed = LocalFixedColors.current
    val pb = ui.playback
    val haptics = rememberHaptics()
    JpegImage(ui.front, contentDescription = tr("Front camera, first frame"), modifier = Modifier.fillMaxSize())
    if (ui.rear != null) {
        val rearPlays = CameraSide.REAR in ui.playable
        JpegImage(
            ui.rear, contentDescription = if (rearPlays) tr("Rear camera, first frame. Play the rear camera") else tr("Rear camera, first frame"),
            modifier = Modifier.align(Alignment.BottomEnd).padding(12.dp).fillMaxWidth(0.3f).aspectRatio(16f / 9f)
                .border(2.dp, Color.White, RoundedCornerShape(12.dp)).padding(2.dp).clip(RoundedCornerShape(10.dp))
                .then(if (rearPlays) Modifier.clickable(role = Role.Button, onClickLabel = tr("Play the rear camera")) { haptics.perform(HapticEvent.Press); onPlay(CameraSide.REAR) } else Modifier),
        )
    }
    when {
        pb != null && pb.fetching -> {
            val pct = pb.fraction?.let { " ${(it * 100).roundToInt()} %" } ?: ""
            val what = when {
                pb.side != CameraSide.FRONT -> tr("Getting the rear from the camera…")
                pb.lowRes -> tr("Getting the front preview from the camera…")
                else -> tr("Getting the full-quality front from the camera…")
            }
            FetchingNote(what + pct, Modifier.padding(horizontal = 60.dp))
        }
        CameraSide.FRONT in ui.playable -> PictureIconButton(
            BoardIcons.Play, tr("Play the front camera"), { onPlay(CameraSide.FRONT) }, Modifier.align(Alignment.Center), iconSize = 28.dp,
        )
        CameraSide.REAR in ui.playable -> PictureIconButton(
            BoardIcons.Play, tr("Play the rear camera"), { onPlay(CameraSide.REAR) }, Modifier.align(Alignment.Center), iconSize = 28.dp,
        )
    }
    // Time runs to the right in every language, as in the player.
    val video = ui.playable.isNotEmpty()
    CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) {
        if (ui.previous != null) PictureIconButton(
            BoardIcons.SkipPrevious, if (video) tr("Previous clip") else tr("Previous photo"), { onStep(false) }, Modifier.align(Alignment.CenterStart).padding(start = 8.dp),
        )
        if (ui.next != null) PictureIconButton(
            BoardIcons.SkipNext, if (video) tr("Next clip") else tr("Next photo"), { onStep(true) }, Modifier.align(Alignment.CenterEnd).padding(end = 8.dp),
        )
    }
    c?.gPeak?.let { g ->
        Row(
            Modifier.align(Alignment.BottomStart).padding(12.dp).clip(RoundedCornerShape(8.dp)).background(fixed.scrim)
                .padding(start = 6.dp, end = 8.dp, top = 3.dp, bottom = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Icon(BoardIcons.Bolt, contentDescription = null, tint = fixed.eventIcon, modifier = Modifier.size(14.dp))
            Txt(Format.g(g), style = Dt.style(12f, 700), color = fixed.onScrim)
        }
    }
}

/** The camera's stamp drawn over the preview copy: the speed from the GPS log, when there is one, and the time. */
@Composable
private fun Stamp(at: LocalDateTime, speedKmh: Double?, modifier: Modifier) {
    val fixed = LocalFixedColors.current
    Row(
        modifier.clip(RoundedCornerShape(8.dp)).background(fixed.pictureButton).padding(horizontal = 10.dp, vertical = 5.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (speedKmh != null) Row(horizontalArrangement = Arrangement.spacedBy(3.dp)) {
            Txt("${speedKmh.roundToInt()}", style = Dt.style(20f, 800, tabular = true), color = fixed.onScrim, modifier = Modifier.alignByBaseline())
            Txt("km/h", style = Dt.style(11f, 500), color = fixed.onScrim, modifier = Modifier.alignByBaseline())
        }
        Column {
            Txt(at.format(STAMP_TIME), style = Dt.style(13f, 700, tabular = true), color = fixed.onScrim, maxLines = 1)
            Txt(at.format(STAMP_DATE), style = Dt.style(10f, 500), color = fixed.onScrim, maxLines = 1)
        }
    }
}

/** As the camera writes them. */
private val STAMP_TIME = DateTimeFormatter.ofPattern("HH:mm:ss", Locale.ENGLISH)
private val STAMP_DATE = DateTimeFormatter.ofPattern("EEE d MMM yyyy", Locale.ENGLISH)

/** Says that this is the preview copy; a tap plays the camera's own file from the same place, once enough of it is here. */
@Composable
private fun PreviewPill(pb: PlaybackUi, onClick: () -> Unit, modifier: Modifier) {
    val fixed = LocalFixedColors.current
    Box(modifier.height(48.dp).clickable(enabled = !pb.upgrading, role = Role.Button, onClick = rememberHaptics().onClick(action = onClick)), contentAlignment = Alignment.Center) {
        Txt(
            if (pb.upgrading) tr("Preview · Getting full quality…") + pb.fraction?.let { " ${(it * 100).roundToInt()} %" }.orEmpty() else tr("Preview · Play full quality"), style = Dt.style(12f, 600), color = fixed.onScrim, maxLines = 1,
            modifier = Modifier.clip(RoundedCornerShape(8.dp)).background(fixed.pictureButton).padding(horizontal = 10.dp, vertical = 6.dp),
        )
    }
}

@Composable
private fun MoreMenu(c: Clip, ui: ViewerUi, onPack: () -> Unit, modifier: Modifier) {
    var open by remember { mutableStateOf(false) }
    val haptics = rememberHaptics()
    Box(modifier) {
        PictureIconButton(BoardIcons.More, tr("More options"), { open = true })
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            if (ui.canPack) {
                DropdownMenuItem(
                    text = { Text(tr("Incident pack")) },
                    leadingIcon = { Icon(BoardIcons.Shield, contentDescription = null) },
                    onClick = haptics.onClick { open = false; onPack() },
                )
            }
            c.files.forEach { f ->
                DropdownMenuItem(
                    text = { Text("${if (f.camera == CameraSide.FRONT) tr("Front") else tr("Rear")} · ${f.name} · ${Format.bytes(f.sizeBytes)}") },
                    leadingIcon = { Icon(BoardIcons.Videocam, contentDescription = null) },
                    onClick = {}, enabled = false,
                )
            }
        }
    }
}

/** The clip's length with the impact marked (the player has its own seek bar). */
@Composable
private fun Timeline(durationS: Double, impactS: Long?) {
    val track = MaterialTheme.colorScheme.secondaryContainer
    val red = LocalFixedColors.current.recording
    val total = durationS.roundToInt().coerceAtLeast(1)
    // Time runs to the right in every language, as in the player.
    CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) { Column(
        Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 12.dp)
            .semantics { contentDescription = if (impactS == null) tr("Clip length {0}", Format.clipDuration(durationS)) else tr("Clip length {0}, impact at {1}", Format.clipDuration(durationS), mmss(impactS)) },
    ) {
        Canvas(Modifier.fillMaxWidth().height(16.dp)) {
            val y = size.height / 2
            val w = 4.dp.toPx()
            drawLine(track, Offset(w / 2, y), Offset(size.width - w / 2, y), strokeWidth = w, cap = StrokeCap.Round)
            if (impactS != null) {
                val x = (impactS.toFloat() / total).coerceIn(0f, 1f) * size.width
                val mw = 5.dp.toPx()
                val mh = 14.dp.toPx()
                drawRoundRect(red, Offset(x - mw / 2, (size.height - mh) / 2), Size(mw, mh), CornerRadius(mw / 2))
            }
        }
        Row(Modifier.fillMaxWidth().padding(top = 3.dp), horizontalArrangement = Arrangement.SpaceBetween) {
            val st = Dt.style(12f, tabular = true)
            val col = MaterialTheme.colorScheme.onSurfaceVariant
            Txt("0:00", style = st, color = col)
            if (impactS != null) Txt(tr("impact {0}", mmss(impactS)), style = st, color = col)
            Txt(Format.clipDuration(durationS), style = st, color = col)
        }
    } }
}

private fun mmss(s: Long) = "%d:%02d".format(Locale.getDefault(), s / 60, s % 60)

/** Seconds into the clip of the hard brake the GPS log places inside it (the Viewer's impact). */
private fun impactOffset(c: Clip, p: TrackGeo.ClipPlace?): Long? {
    if (p == null || p.parked || c.category != ClipCategory.EVENT) return null
    if (p.trip?.brakePoints?.any { it.t == p.point.t } != true) return null
    val start = c.localTime.atZone(java.time.ZoneId.systemDefault()).toEpochSecond()
    // The brake can begin a few seconds before an impact clip starts (TrackGeo.clipPlace): then it is at 0:00.
    val end = c.durationS?.toLong() ?: Long.MAX_VALUE
    return (p.point.t - start).coerceIn(0L, end)
}

@Composable
private fun Heading(c: Clip, ui: ViewerUi) {
    val s = MaterialTheme.colorScheme
    val locale = I18n.locale
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Txt(Format.dayTime(c.localTime, LocalDate.now()), style = Dt.style(28f, 500, width = 112, lineHeight = 1.2f), maxLines = 1)
            lockBadge(c)?.let { b ->
                Box(Modifier.semantics { stateDescription = tr("Locked") }) {
                    Badge(b, s.tertiaryContainer, s.onTertiaryContainer)
                }
            }
        }
        val parts = buildList {
            // The title says "Today": the date belongs beside it.
            val day = c.localTime.toLocalDate()
            if (day >= LocalDate.now().minusDays(1)) add(day.format(DateTimeFormatter.ofPattern("EEE d MMM", locale)))
            val trip = ui.place?.trip
            when {
                ui.place?.parked == true -> add(tr("Parked"))
                trip != null -> add(Format.way(trip.from, trip.to))
            }
            val front = c.files.any { it.camera == CameraSide.FRONT }
            val rear = c.files.any { it.camera == CameraSide.REAR }
            add(if (front && rear) tr("front + rear") else if (front) tr("front only") else tr("rear only"))
            c.durationS?.let { add(Format.clipDuration(it)) }
        }
        Txt(parts.joinToString(" · "), style = BoardText.rowSub, color = s.onSurfaceVariant)
    }
}

private fun lockBadge(c: Clip): String? = when {
    c.type == "MK" || c.reason == "marked" -> tr("Locked by you")
    c.category == ClipCategory.PARKING -> tr("Parking event")
    c.category == ClipCategory.EVENT -> tr("Locked event")
    c.protected -> tr("Locked")
    else -> null
}

/**
 * Speed and peak g, with a hairline between; only what is known. While the clip plays the speed is
 * the one at [playedMs]; before, the one at the impact, else mid-clip.
 */
@Composable
private fun Figures(c: Clip, ui: ViewerUi, playedMs: () -> Long, atImpact: Boolean) {
    val locale = I18n.locale
    val p = ui.place
    val live = ui.playback?.playing == true
    // Composed again only when the shown number changes, not at each step of the player.
    val now by remember(ui, live) { derivedStateOf { if (live) ui.speedAt(playedMs())?.roundToInt() else null } }
    data class Fig(val value: String, val unit: String?, val label: String)
    val figs = buildList {
        p?.point?.speed?.takeIf { !p.parked }?.let { still ->
            // No fix at this moment of the video: a dash, so the figures below don't jump.
            val value = if (live) now?.toString() ?: "–" else "${still.roundToInt()}"
            add(Fig(value, "km/h", if (atImpact && !live) tr("speed at impact") else tr("speed")))
        }
        c.gPeak?.let { add(Fig(String.format(locale, "%.1f", it), "g", tr("peak force"))) }
    }
    if (figs.isEmpty()) return
    val line = MaterialTheme.colorScheme.outlineVariant
    // CSS flex: the 14 dp padding beside each hairline sits outside the equal shares.
    Row(Modifier.fillMaxWidth()) {
        figs.forEachIndexed { i, f ->
            if (i > 0) Spacer(Modifier.width(14.dp))
            Column(
                Modifier.weight(1f).then(
                    if (i > 0) Modifier.drawBehind { val x = fromStart(-14.dp.toPx() + 0.5f); drawLine(line, Offset(x, 0f), Offset(x, size.height), strokeWidth = 1.dp.toPx()) } else Modifier,
                ),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    Txt(f.value, style = Dt.style(32f, 750, width = 122, lineHeight = 1f, tracking = -0.01f, tabular = true), maxLines = 1, modifier = Modifier.alignByBaseline())
                    f.unit?.let { Txt(it, style = Dt.style(14f, 600), modifier = Modifier.alignByBaseline()) }
                }
                Txt(f.label, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
            }
        }
    }
}

/** In the map's place when there is none: the clip's files, and why there is no map once that is known. */
@Composable
private fun ClipFacts(c: Clip, noPlace: Boolean, modifier: Modifier) {
    val files = c.files.sortedBy { it.camera != CameraSide.FRONT }
    val count = files.size + if (noPlace) 1 else 0
    BoardGroup(modifier.verticalScroll(rememberScrollState())) {
        files.forEachIndexed { i, f ->
            BoardRow(
                when {
                    f.kind == FileKind.PHOTO -> if (f.camera == CameraSide.FRONT) tr("Front photo") else tr("Rear photo")
                    else -> if (f.camera == CameraSide.FRONT) tr("Front video") else tr("Rear video")
                },
                groupShape(i, count),
                subtitle = listOfNotNull(Format.bytes(f.sizeBytes), if (f.growing) tr("still recording") else null).joinToString(" · "),
                leading = { BlobIcon(if (f.kind == FileKind.PHOTO) BoardIcons.Photo else BoardIcons.Videocam, BlobShapes.Cookie, BlobTone.Primary) },
            )
        }
        if (noPlace) BoardRow(
            tr("No position"), groupShape(count - 1, count),
            subtitle = tr("The GPS logs have none for this time, so there is no map."),
            leading = { BlobIcon(BoardIcons.Navigate, BlobShapes.Clover, BlobTone.Secondary) },
        )
    }
}

/**
 * The route map with the clip's place marked; its part of the trip drawn on top. While the clip
 * plays, the map follows the car: it moves under a mark that stays in the middle, where the car was
 * at [playedMs]; an impact keeps its own mark. Tap opens the trip.
 */
@Composable
private fun ClipMap(c: Clip, ui: ViewerUi, p: TrackGeo.ClipPlace, playedMs: () -> Long, onTrip: (Long) -> Unit, modifier: Modifier) {
    val moves = ui.playback?.playing == true && ui.placeAt(0) != null
    val impact = p.trip?.brakePoints?.any { it.t == p.point.t } == true
    val content = remember(p, moves) {
        MapContent(
            tracks = listOfNotNull(p.trip?.points?.takeIf { !p.parked }),
            highlight = p.segment,
            markers = when {
                !moves -> listOf(MapMarker(p.point.lat, p.point.lon, MapMarker.Kind.CLIP))
                impact -> listOf(MapMarker(p.point.lat, p.point.lon, MapMarker.Kind.BRAKE))
                else -> emptyList()
            },
            // A minute of driving is a few hundred metres: show the streets around it too.
            minSpanM = 1_500.0,
        )
    }
    val what = when {
        p.parked -> tr("Parked here")
        c.category == ClipCategory.EVENT && impact -> tr("Impact here")
        else -> tr("Recorded here")
    }
    val speed = p.point.speed?.takeIf { !p.parked }?.let { ", ${it.roundToInt()} km/h" } ?: ""
    val trip = p.trip
    TrackMap(
        content,
        "$what$speed: ${Trips.formatLatLon(p.point.lat, p.point.lon)}" + (trip?.let { ", " + tr("on the drive from {0} to {1}", it.from, it.to) } ?: ""),
        modifier.clip(RoundedCornerShape(28.dp))
            .then(if (trip != null && !p.parked) Modifier.clickable(onClickLabel = tr("Open trip")) { onTrip(trip.start.epochSecond) } else Modifier),
        interactive = false,
        fitPadding = PaddingValues(28.dp),
        moving = { if (moves) ui.placeAt(playedMs()) else null },
        follow = moves,
    )
}

/** Save front + rear (split: front only / rear only), then Share, Gallery and Unlock or Lock. */
@Composable
private fun Actions(c: Clip, ui: ViewerUi, vm: ViewerViewModel) {
    val s = MaterialTheme.colorScheme
    val front = c.files.any { it.camera == CameraSide.FRONT }
    val rear = c.files.any { it.camera == CameraSide.REAR }
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
            val label = if (front && rear) tr("Save front + rear") else if (front) tr("Save front") else tr("Save rear")
            val both = front && rear
            GroupButton(
                label, BoardIcons.Download, { vm.save(null) }, index = 0, count = if (both) 2 else 1, primary = true,
                height = 52.dp, outer = 26.dp, inner = 6.dp, style = BoardText.button,
            )
            if (both) {
                var menu by remember { mutableStateOf(false) }
                val haptics = rememberHaptics()
                Box {
                    Box(
                        Modifier.size(52.dp).clip(RoundedCornerShape(topStart = 6.dp, bottomStart = 6.dp, topEnd = 26.dp, bottomEnd = 26.dp))
                            .background(s.primary).clickable(role = Role.Button) { haptics.perform(HapticEvent.Press); menu = true }
                            .semantics { contentDescription = tr("More save options") },
                        contentAlignment = Alignment.Center,
                    ) { Icon(BoardIcons.ChevronDown, contentDescription = null, tint = s.onPrimary, modifier = Modifier.size(22.dp)) }
                    DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                        DropdownMenuItem(text = { Text(tr("Front only")) }, onClick = haptics.onClick { menu = false; vm.save(CameraSide.FRONT) })
                        DropdownMenuItem(text = { Text(tr("Rear only")) }, onClick = haptics.onClick { menu = false; vm.save(CameraSide.REAR) })
                    }
                }
            }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
            val lockAction: Pair<String, () -> Unit>? = when {
                ui.canUnlock -> tr("Unlock") to vm::notAnEvent
                ui.canLock -> tr("Lock") to vm::lock
                else -> null
            }
            val count = if (lockAction != null) 3 else 2
            GroupButton(
                tr("Share"), BoardIcons.Share, { vm.save(null, thenShare = true) }, index = 0, count = count,
                height = 48.dp, outer = 24.dp, inner = 6.dp, style = Dt.style(14f, 600), iconSize = 18.dp,
            )
            // A26: into the phone's gallery (Movies/DTT, photos in Pictures/DTT), no storage permission.
            GroupButton(
                tr("Gallery"), BoardIcons.Photo, { vm.save(null, destination = Destination.GALLERY) }, index = 1, count = count,
                height = 48.dp, outer = 24.dp, inner = 6.dp, style = Dt.style(14f, 600), iconSize = 18.dp,
                contentDescription = tr("Save to gallery"),
            )
            lockAction?.let { (text, act) ->
                val unlock = ui.canUnlock
                GroupButton(
                    text, if (unlock) BoardIcons.Unlock else BoardIcons.Lock, act, index = 2, count = 3,
                    height = 48.dp, outer = 24.dp, inner = 6.dp, style = Dt.style(14f, 600), iconSize = 18.dp,
                    contentDescription = if (unlock) tr("Not an event: unlock and move back to normal clips") else tr("Lock this clip"),
                )
            }
        }
    }
}
