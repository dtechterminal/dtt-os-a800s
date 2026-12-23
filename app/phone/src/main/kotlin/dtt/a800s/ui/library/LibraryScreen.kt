package dtt.a800s.ui.library

import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.width
import androidx.compose.material3.LocalContentColor
import dtt.a800s.ui.common.DttIcons
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.ConnectingNote
import dtt.a800s.transfer.Destination
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.OfflineRow
import dtt.a800s.ui.common.SavedFiles
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId

/**
 * Library board: filter chips, clips grouped by drive in a three-column grid of thumbnails, Select /
 * Done, and the floating selection bar (save, save to gallery, share, delete behind the S9 check, clear). The board's
 * search button is left out: the app has no clip search. The button beside Select shows the same
 * clips on a time axis instead ([TimelineView]); the pin picks a place on the map and leaves the clips
 * recorded near it ([PlacePickScreen]).
 */
@Composable
fun LibraryScreen(vm: LibraryViewModel, files: DeviceFiles, onBack: () -> Unit, onPlace: () -> Unit = {}, onOpen: (id: String, atS: Double?) -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val context = LocalContext.current
    // S9: deleting from the camera needs the phone's biometric or screen lock.
    val gate = rememberUserGate()
    val haptics = rememberHaptics()
    LifecycleStartEffect(vm) {
        vm.setOnScreen(true)
        onStopOrDispose { vm.setOnScreen(false) }
    }
    // A35: offline, say why, then what still works: clips saved on the phone, the last listing.
    val above = remember(ui.offline != null, ui.saved) { if (ui.offline == null) emptyList() else LibraryRows.offline(ui.saved.map { it.name }) }
    // Made once per list and not on every frame that changes something else.
    val rows = remember(ui.groups, above) { LibraryRows(ui.groups, above) }
    val list = rememberLazyListState()
    val drawn = remember { arrayOf(rows) }
    // After composing and before the new rows are laid out: [list] still says what is on screen.
    SideEffect {
        val old = drawn[0]
        if (old === rows) return@SideEffect
        drawn[0] = rows
        val visible = list.layoutInfo.visibleItemsInfo.map { LibraryRows.Visible(it.key, it.offset) }
        rows.place(old, visible)?.let { list.requestScrollToItem(it.item, it.offset) }
    }
    LaunchedEffect(vm) { vm.share.collect { context.startActivity(files.share(it, "video/mp4")) } }
    HapticOutcomes(vm.outcomes)
    SubScreen(
        title = tr("Library"),
        onBack = if (ui.selecting) vm::clearSelection else onBack,
        scroll = false,
        actions = {
            if (!ui.selecting) IconButton(onClick = onPlace, modifier = Modifier.size(48.dp)) {
                Icon(
                    DttIcons.Gps, contentDescription = tr("Find clips near a place"), modifier = Modifier.size(22.dp),
                    tint = if (ui.near != null) MaterialTheme.colorScheme.primary else LocalContentColor.current,
                )
            }
            if (!ui.selecting) IconButton(onClick = { haptics.perform(HapticEvent.Tick); vm.setTimeline(!ui.asTimeline) }, modifier = Modifier.size(48.dp)) {
                Icon(
                    if (ui.asTimeline) BoardIcons.Tiles else BoardIcons.Timeline,
                    contentDescription = if (ui.asTimeline) tr("Show as grid") else tr("Show as timeline"), modifier = Modifier.size(22.dp),
                )
            }
            // Saving, sharing and deleting need the camera.
            if (ui.offline == null && !ui.asTimeline) Box(
                Modifier.padding(end = 4.dp).height(44.dp).clip(RoundedCornerShape(22.dp))
                    .clickable(role = Role.Button) { haptics.perform(HapticEvent.Tick); vm.setSelecting(!ui.selecting) }
                    .padding(horizontal = 14.dp),
                contentAlignment = Alignment.Center,
            ) { Txt(if (ui.selecting) tr("Done") else tr("Select"), style = Dt.style(14f, 600), color = MaterialTheme.colorScheme.primary) }
        },
    ) {
        LazyRow(contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            ui.near?.let { n -> item(key = "near") { PlacePill(n, onPlace) { haptics.perform(HapticEvent.Tick); vm.clearPlace() } } }
            items(LibraryFilter.entries) { f -> FilterPill(f.label, ui.filter == f) { vm.setFilter(f) } }
        }
        ui.busy?.let { b ->
            Column(Modifier.padding(horizontal = 20.dp, vertical = 8.dp)) {
                Txt(b, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant)
                LinearWavyProgressIndicator(progress = { ui.progress ?: 0f }, modifier = Modifier.fillMaxWidth().padding(top = 8.dp))
            }
        }
        ui.error?.let { Txt(it, style = BoardText.rowSub, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp)) }
        Box(Modifier.fillMaxWidth().weight(1f)) {
            val offline = ui.offline
            if (ui.reading && ui.groups.isEmpty()) {
                // The kept list is there in a moment.
            } else if (ui.connecting && ui.groups.isEmpty()) {
                ConnectingNote()
            } else if (ui.loading && ui.groups.isEmpty()) {
                Box(Modifier.fillMaxWidth().padding(48.dp), contentAlignment = Alignment.Center) { CircularWavyProgressIndicator() }
            } else if (ui.groups.isEmpty() && (offline == null || ui.near != null)) {
                Txt(
                    emptyText(ui), style = BoardText.body, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center,
                    modifier = Modifier.fillMaxWidth().padding(top = 48.dp),
                )
            }
            if (ui.asTimeline) {
                Column {
                    if (offline != null) OfflineRow(offline, Modifier.padding(start = 16.dp, end = 16.dp, bottom = 8.dp))
                    if (ui.timeline.isNotEmpty()) TimelineView(ui.timeline, ui.filter, ui.near, vm.thumbs, onOpen)
                }
            } else LazyColumn(Modifier.fillMaxSize(), state = list, contentPadding = PaddingValues(start = 16.dp, end = 16.dp, bottom = 96.dp)) {
                if (offline != null) {
                    item(key = LibraryRows.OFFLINE) { OfflineCard(offline, Modifier.padding(top = 4.dp, bottom = 8.dp), extra = offlineExtra(ui)) }
                    if (ui.saved.isNotEmpty()) {
                        item(key = LibraryRows.SAVED) { GroupHeader(tr("Saved on this phone"), trn(ui.saved.size, "{0} file", "{0} files")) }
                        items(ui.saved, key = { LibraryRows.savedKey(it.name) }) { f ->
                            SavedRow(f) { haptics.perform(HapticEvent.Press); runCatching { context.startActivity(files.open(f.file)) } }
                        }
                    }
                }
                rows.sections.forEach { (g, header, tiles) ->
                    item(key = header, contentType = "header") { GroupHeader(g.title, g.meta) }
                    itemsIndexed(tiles, key = { _, row -> LibraryRows.rowKey(row) }, contentType = { _, _ -> "row" }) { r, row ->
                        Row(Modifier.fillMaxWidth().padding(top = if (r == 0) 0.dp else 3.dp), horizontalArrangement = Arrangement.spacedBy(3.dp)) {
                            for (col in 0 until 3) {
                                val c = row.getOrNull(col)
                                if (c == null) {
                                    Spacer(Modifier.weight(1f))
                                    continue
                                }
                                Tile(
                                    c, tileShape(r, col, tiles.size), selected = c.id in ui.selected, selecting = ui.selecting,
                                    picture = rememberThumb(vm.thumbs, c),
                                    onClick = { if (ui.selecting) { haptics.perform(HapticEvent.Tick); vm.toggle(c.id) } else onOpen(c.id, null) },
                                    onLongClick = { haptics.perform(HapticEvent.LongPress); vm.toggle(c.id) },
                                    modifier = Modifier.weight(1f),
                                )
                            }
                        }
                    }
                }
            }
            // The kept list shows; the camera's is on its way.
            if (ui.loading && ui.groups.isNotEmpty()) {
                LinearProgressIndicator(Modifier.align(Alignment.TopCenter).fillMaxWidth().padding(horizontal = 20.dp).height(2.dp))
            }
            if (ui.selected.isNotEmpty()) {
                SelectionBar(
                    trn(ui.selected.size, "{0} selected", "{0} selected"),
                    Modifier.align(Alignment.BottomCenter).padding(bottom = 8.dp),
                    onSave = { vm.download(false) },
                    onGallery = { vm.download(false, Destination.GALLERY) },
                    onShare = { vm.download(true) },
                    onDelete = { gate.check(trn(ui.selected.size, "Delete {0} from the camera", "Delete {0} from the camera")) { vm.delete() } },
                    onClear = vm::clearSelection,
                )
            }
        }
    }
}

private fun emptyText(ui: LibraryUi): String = when {
    ui.near == null -> tr("Nothing in this filter yet.")
    else -> tr("No clips here within {0} of the place you picked. Clips without a GPS position are left out.", Format.radius(ui.near.radiusM))
}

private fun offlineExtra(ui: LibraryUi): String? = when {
    ui.listedAt != null -> tr("Clips below are the list from {0}. They open once the camera is back.", listTime(ui.listedAt))
    ui.saved.isEmpty() -> tr("No clips are saved on this phone yet.")
    else -> null
}

/** When the list was made: the time, with the day unless that is today (the list outlives the app's process). */
internal fun listTime(at: Instant, zone: ZoneId = ZoneId.systemDefault(), today: LocalDate = LocalDate.now(zone)): String {
    val t = at.atZone(zone).toLocalDateTime()
    return if (t.toLocalDate() == today) Format.time(t) else Format.dayTime(t, today)
}

/** A clip or photo saved on the phone: opens in the phone's player without the camera. */
@Composable
private fun SavedRow(f: SavedFiles.Saved, onOpen: () -> Unit) {
    val s = MaterialTheme.colorScheme
    Row(
        Modifier.fillMaxWidth().padding(vertical = 2.dp).clip(RoundedCornerShape(12.dp)).background(s.surfaceContainer)
            .clickable(onClickLabel = tr("Open"), role = Role.Button, onClick = onOpen).padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(if (f.name.endsWith(".jpg", true) || f.name.endsWith(".jpeg", true)) BoardIcons.Photo else BoardIcons.Videocam, contentDescription = null, tint = s.onSurfaceVariant, modifier = Modifier.size(22.dp))
        Column(Modifier.weight(1f)) {
            Txt(f.name, style = BoardText.rowTitle, maxLines = 1, overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis)
            Txt(Format.bytes(f.bytes), style = BoardText.rowSub, color = s.onSurfaceVariant)
        }
    }
}

/** Board filter chip: 36 dp, radius 10; selected is secondaryContainer with a check. */
@Composable
internal fun FilterPill(label: String, on: Boolean, onClick: () -> Unit) {
    val s = MaterialTheme.colorScheme
    val haptics = rememberHaptics()
    Box(Modifier.padding(vertical = 4.dp).clickable(role = Role.Tab) { if (!on) haptics.perform(HapticEvent.Tick); onClick() }.semantics { selected = on }) {
        Row(
            Modifier.height(36.dp).clip(RoundedCornerShape(10.dp))
                .then(if (on) Modifier.background(s.secondaryContainer) else Modifier.border(1.dp, s.outline, RoundedCornerShape(10.dp)))
                .padding(horizontal = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (on) Icon(BoardIcons.Check, contentDescription = null, tint = s.onSecondaryContainer, modifier = Modifier.size(16.dp))
            Txt(label, style = Dt.style(13.5f, if (on) 600 else 500), color = if (on) s.onSecondaryContainer else s.onSurfaceVariant, maxLines = 1)
        }
    }
}

/** The place the clips are near to: a tap opens the map again, the cross shows all clips. */
@Composable
private fun PlacePill(p: PickedPlace, onOpen: () -> Unit, onClear: () -> Unit) {
    val s = MaterialTheme.colorScheme
    Row(
        Modifier.padding(vertical = 4.dp).height(36.dp).clip(RoundedCornerShape(10.dp)).background(s.primary),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Row(
            Modifier.fillMaxHeight().clickable(role = Role.Button, onClickLabel = tr("Change the place"), onClick = onOpen).padding(start = 12.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(DttIcons.Gps, contentDescription = null, tint = s.onPrimary, modifier = Modifier.size(16.dp))
            Txt(tr("Within {0}", Format.radius(p.radiusM)), style = Dt.style(13.5f, 600), color = s.onPrimary, maxLines = 1)
        }
        Box(Modifier.fillMaxHeight().width(36.dp).clickable(role = Role.Button, onClick = onClear), contentAlignment = Alignment.Center) {
            Icon(BoardIcons.Close, contentDescription = tr("Show clips from everywhere"), tint = s.onPrimary, modifier = Modifier.size(16.dp))
        }
    }
}

@Composable
private fun GroupHeader(title: String, meta: String) {
    Row(
        Modifier.fillMaxWidth().padding(start = 2.dp, end = 2.dp, top = 12.dp, bottom = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Txt(title, style = Dt.style(15f, 600), maxLines = 1, overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis, modifier = Modifier.weight(1f).alignByBaseline())
        Txt(meta, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, modifier = Modifier.alignByBaseline())
    }
}

/** The grid is one rounded block (radius 20) of square tiles with radius 6 between them. */
private fun tileShape(row: Int, col: Int, rows: Int): RoundedCornerShape =
    TILE_SHAPES[(if (row == 0) 1 else 0) + (if (row == rows - 1) 2 else 0)][col]

/** By first and last row (bits 0 and 1), then column. */
private val TILE_SHAPES: List<List<RoundedCornerShape>> = List(4) { rows ->
    val outer = 20.dp
    val inner = 6.dp
    val first = rows and 1 != 0
    val last = rows and 2 != 0
    List(3) { col ->
        RoundedCornerShape(
            topStart = if (first && col == 0) outer else inner,
            topEnd = if (first && col == 2) outer else inner,
            bottomEnd = if (last && col == 2) outer else inner,
            bottomStart = if (last && col == 0) outer else inner,
        )
    }
}

@Composable
private fun Tile(
    c: Clip, shape: RoundedCornerShape, selected: Boolean, selecting: Boolean,
    picture: ImageBitmap?, onClick: () -> Unit, onLongClick: () -> Unit, modifier: Modifier,
) {
    val s = MaterialTheme.colorScheme
    val fixed = LocalFixedColors.current
    val event = c.category == ClipCategory.EVENT || c.category == ClipCategory.PARKING
    val description = remember(c) {
        buildString {
            append(clipLabel(c)).append(", ").append(Format.time(c.localTime))
            if (c.category != ClipCategory.PHOTO && c.durationS != null) append(", ").append(Format.clipDuration(c.durationS))
        }
    }
    Box(
        modifier.aspectRatio(1f).clip(shape).background(if (picture == null) s.surfaceContainerHigh else Color.Black)
            .combinedClickable(
                onClickLabel = if (selecting) tr("Select") else tr("Open"), onLongClickLabel = tr("Select"), role = Role.Button,
                // [onLongClick] gives its own.
                onLongClick = onLongClick, hapticFeedbackEnabled = false, onClick = onClick,
            )
            .semantics { this.selected = selected; contentDescription = description },
    ) {
        // No thumbnail (a camera without the `thumbs` feature, or none for this file, as for every
        // clip stock cardv records): a plain tile with an icon, not a black square (A38).
        if (picture == null) {
            Icon(
                if (c.category == ClipCategory.PHOTO) BoardIcons.Photo else BoardIcons.Videocam, contentDescription = null,
                tint = s.onSurfaceVariant, modifier = Modifier.align(Alignment.Center).size(24.dp),
            )
        } else {
            Image(picture, contentDescription = null, modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
        }
        KindBadge(c, Modifier.align(Alignment.BottomStart).padding(5.dp))
        if (selected) {
            Box(Modifier.fillMaxSize().border(4.dp, s.primary, shape))
            Box(Modifier.align(Alignment.TopEnd).padding(5.dp).size(24.dp).clip(CircleShape).background(s.primary), contentAlignment = Alignment.Center) {
                Icon(BoardIcons.Check, contentDescription = null, tint = s.onPrimary, modifier = Modifier.size(16.dp))
            }
        } else if (event) {
            Box(Modifier.align(Alignment.TopEnd).padding(5.dp).size(24.dp).clip(CircleShape).background(fixed.scrim), contentAlignment = Alignment.Center) {
                Icon(BoardIcons.Bolt, contentDescription = null, tint = fixed.eventIcon, modifier = Modifier.size(14.dp))
            }
        }
    }
}

/**
 * What a tile is: a dark badge with Play and the length on a video (Play alone while the length is
 * not known), a white one with a camera on a photo.
 */
@Composable
private fun KindBadge(c: Clip, modifier: Modifier) {
    val fixed = LocalFixedColors.current
    val photo = c.category == ClipCategory.PHOTO
    val ink = if (photo) fixed.scrim else fixed.onScrim
    val text = if (photo) tr("Photo") else c.durationS?.let(Format::clipDuration)
    Row(
        modifier.clip(RoundedCornerShape(8.dp)).background(if (photo) fixed.onScrim else fixed.scrim).padding(horizontal = 5.dp, vertical = 2.dp),
        horizontalArrangement = Arrangement.spacedBy(3.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(if (photo) BoardIcons.Photo else BoardIcons.Play, contentDescription = null, tint = ink, modifier = Modifier.size(12.dp))
        if (text != null) Txt(text, style = Dt.style(11f, 700, tabular = true), color = ink, maxLines = 1)
    }
}

/** The board's floating selection bar: primaryContainer, fully round. */
@Composable
private fun SelectionBar(label: String, modifier: Modifier, onSave: () -> Unit, onGallery: () -> Unit, onShare: () -> Unit, onDelete: () -> Unit, onClear: () -> Unit) {
    val s = MaterialTheme.colorScheme
    Row(
        modifier.clip(CircleShape).background(s.primaryContainer).padding(start = 20.dp, top = 4.dp, end = 4.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Txt(label, style = Dt.style(14f, 600), color = s.onPrimaryContainer, maxLines = 1, modifier = Modifier.padding(end = 6.dp))
        BarIcon(BoardIcons.Download, tr("Save to phone"), onSave)
        BarIcon(BoardIcons.Photo, tr("Save to gallery"), onGallery)
        BarIcon(BoardIcons.Share, tr("Share"), onShare)
        BarIcon(BoardIcons.Delete, tr("Delete from camera"), onDelete)
        BarIcon(BoardIcons.Close, tr("Clear selection"), onClear)
    }
}

@Composable
private fun BarIcon(icon: ImageVector, description: String, onClick: () -> Unit) {
    Box(
        Modifier.size(48.dp).clip(CircleShape).clickable(role = Role.Button, onClick = rememberHaptics().onClick(action = onClick)).semantics { contentDescription = description },
        contentAlignment = Alignment.Center,
    ) { Icon(icon, contentDescription = null, tint = MaterialTheme.colorScheme.onPrimaryContainer, modifier = Modifier.size(22.dp)) }
}

fun clipLabel(c: Clip): String = when (c.category) {
    ClipCategory.EVENT -> when {
        c.type == "MK" || c.reason == "marked" -> tr("Locked by you")
        // Phase 1 cameras give no reason for EV clips (G-sensor or the camera's own lock button).
        c.reason == "gsensor" || c.gPeak != null -> listOfNotNull(tr("Impact"), c.gPeak?.let(Format::g)).joinToString(" · ")
        else -> tr("Event")
    }
    ClipCategory.PARKING -> tr("Parking event")
    ClipCategory.PHOTO -> tr("Photo")
    ClipCategory.LAPSE -> tr("Time-lapse")
    ClipCategory.NORMAL -> tr("Drive")
}
