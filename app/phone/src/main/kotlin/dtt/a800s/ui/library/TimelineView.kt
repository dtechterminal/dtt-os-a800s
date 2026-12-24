package dtt.a800s.ui.library

import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.animateScrollBy
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.foundation.interaction.collectIsDraggedAsState
import androidx.compose.runtime.snapshotFlow
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.fromStart
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.LineDetent
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.launch
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

/**
 * Library's timeline ([Timeline]): the axis scrolls under a fixed line, and the picture above shows
 * the clip and the time under it. A tap on the picture plays the clip from that second; a tap on
 * the axis brings what was tapped to the line.
 */
@Composable
internal fun TimelineView(
    rows: List<Timeline.Row>, filter: LibraryFilter, near: PickedPlace?, thumbs: ThumbnailCache?,
    onOpen: (id: String, atS: Double?) -> Unit, modifier: Modifier = Modifier,
) {
    val list = rememberLazyListState()
    val scope = rememberCoroutineScope()
    val haptics = rememberHaptics()
    val density = LocalDensity.current.density
    val now by rememberUpdatedState(rows)
    // The first item below the list's top padding is the one at the line.
    val moment = remember(list, density) {
        derivedStateOf {
            val i = list.firstVisibleItemIndex
            val h = now.getOrNull(i)?.heightDp ?: 1f
            Timeline.at(now, i, list.firstVisibleItemScrollOffset / (h * density))
        }
    }
    val current = remember(moment) { derivedStateOf { moment.value?.piece?.clip?.id } }
    // A tick for each clip a finger brings to the line.
    val dragged = list.interactionSource.collectIsDraggedAsState()
    LaunchedEffect(current, haptics) {
        val detent = LineDetent<String>()
        snapshotFlow { current.value to dragged.value }.collect { (id, drag) -> if (detent.onItem(id, drag)) haptics.perform(HapticEvent.Tick) }
    }
    // Another filter is another list: from its newest clip.
    val which = "$filter $near"
    var shown by rememberSaveable { mutableStateOf(which) }
    LaunchedEffect(which) {
        if (shown != which) {
            shown = which
            list.scrollToItem(0)
        }
    }
    Column(modifier.fillMaxSize()) {
        Preview(moment, rows, thumbs, onOpen = { m ->
            onOpen(m.piece.clip.id, if (m.piece.seconds > 0) minOf(m.atS, m.piece.seconds - 1).coerceAtLeast(0.0) else null)
        }, onDay = { item -> scope.launch { list.scrollToItem(item) } })
        BoxWithConstraints(Modifier.fillMaxWidth().weight(1f)) {
            val below = (maxHeight - LINE - 24.dp).coerceAtLeast(0.dp)
            LazyColumn(Modifier.fillMaxSize(), state = list, contentPadding = PaddingValues(top = LINE, bottom = below)) {
                items(rows, key = { it.key }, contentType = { it::class }) { row ->
                    when (row) {
                        is Timeline.Day -> DayRow(row)
                        is Timeline.Run -> RunRow(row)
                        is Timeline.Gap -> GapRow(row, wholeList = filter == LibraryFilter.ALL && near == null)
                        is Timeline.Piece -> PieceRow(row, current, thumbs) {
                            haptics.perform(HapticEvent.Tick)
                            // From where the item is now to its start at the line (its bottom; a photo has only a top).
                            val item = list.layoutInfo.visibleItemsInfo.firstOrNull { it.key == row.key }
                            if (item != null) scope.launch {
                                val to = item.offset + if (row.seconds > 0) item.size - 1 else 0
                                list.animateScrollBy(to.toFloat(), tween(250))
                            }
                        }
                    }
                }
            }
            val line = LocalFixedColors.current.recording
            Box(Modifier.fillMaxWidth().padding(top = LINE).height(1.dp).drawBehind {
                val w = size.width - LABEL.toPx() - 16.dp.toPx()
                drawRect(line, Offset(if (layoutDirection == LayoutDirection.Rtl) 16.dp.toPx() else LABEL.toPx(), 0f), Size(w, 1.5.dp.toPx()))
                drawCircle(line, 5.dp.toPx(), Offset(fromStart((LABEL + BAR / 2).toPx()), 0.75.dp.toPx()))
            })
        }
    }
}

/** The clip under the line: its first picture, the time at the line, Play, and the day to jump to another. */
@Composable
private fun Preview(
    moment: State<Timeline.Moment?>, rows: List<Timeline.Row>, thumbs: ThumbnailCache?,
    onOpen: (Timeline.Moment) -> Unit, onDay: (item: Int) -> Unit,
) {
    val fixed = LocalFixedColors.current
    val m = moment.value ?: return
    val clip = m.piece.clip
    val photo = m.piece.seconds <= 0
    val picture = rememberThumb(thumbs, clip)
    val time = remember { DateTimeFormatter.ofLocalizedTime(FormatStyle.MEDIUM) }
    val at = m.time.format(time)
    Box(
        Modifier.fillMaxWidth().padding(horizontal = 16.dp).aspectRatio(16f / 9f).clip(RoundedCornerShape(20.dp))
            .background(if (picture == null) MaterialTheme.colorScheme.surfaceContainerHigh else Color.Black)
            .clickable(onClickLabel = if (photo) tr("Open") else tr("Play from here"), role = Role.Button) { onOpen(m) }
            .semantics { contentDescription = "${clipLabel(clip)}, $at" },
    ) {
        if (picture != null) Image(picture, contentDescription = null, modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
        DayPill(m.time.toLocalDate(), rows, onDay, Modifier.align(Alignment.TopStart).padding(10.dp))
        if (!photo) Box(Modifier.align(Alignment.Center).size(56.dp).clip(CircleShape).background(fixed.pictureButton), contentAlignment = Alignment.Center) {
            Icon(BoardIcons.Play, contentDescription = null, tint = Color.White, modifier = Modifier.size(28.dp))
        }
        Row(
            Modifier.align(Alignment.BottomStart).padding(10.dp).clip(RoundedCornerShape(10.dp)).background(fixed.scrim).padding(horizontal = 10.dp, vertical = 5.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically,
        ) {
            Txt(at, style = Dt.style(16f, 700, tabular = true), color = fixed.onScrim, maxLines = 1)
            Txt(clipLabel(clip), style = Dt.style(12f, 600), color = if (m.piece.event) fixed.eventIcon else fixed.onScrim, maxLines = 1)
        }
    }
}

@Composable
private fun DayPill(day: LocalDate, rows: List<Timeline.Row>, onDay: (Int) -> Unit, modifier: Modifier) {
    val fixed = LocalFixedColors.current
    val days = remember(rows) { Timeline.days(rows) }
    var open by remember { mutableStateOf(false) }
    val haptics = rememberHaptics()
    Box(modifier) {
        Row(
            Modifier.clip(RoundedCornerShape(10.dp)).background(fixed.scrim).clickable(onClickLabel = tr("Choose a day"), role = Role.Button) { haptics.perform(HapticEvent.Press); open = true }
                .padding(start = 10.dp, end = 6.dp, top = 6.dp, bottom = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp), verticalAlignment = Alignment.CenterVertically,
        ) {
            Txt(Format.day(day), style = Dt.style(13f, 600), color = fixed.onScrim, maxLines = 1)
            Icon(BoardIcons.ChevronDown, contentDescription = null, tint = fixed.onScrim, modifier = Modifier.size(16.dp))
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            days.forEach { (d, item) -> DropdownMenuItem(text = { Text(Format.day(d)) }, onClick = haptics.onClick { open = false; onDay(item) }) }
        }
    }
}

@Composable
private fun DayRow(row: Timeline.Day) {
    Box(Modifier.fillMaxWidth().height(row.heightDp.dp).padding(horizontal = 18.dp), contentAlignment = Alignment.CenterStart) {
        Txt(Format.day(row.date), style = Dt.style(17f, 600), maxLines = 1, modifier = Modifier.semantics { heading() })
    }
}

@Composable
private fun RunRow(row: Timeline.Run) {
    val from = Format.time(row.from)
    val to = Format.time(row.to)
    val trip = row.trip?.let { Format.way(it.from, it.to) }
    Box(Modifier.fillMaxWidth().height(row.heightDp.dp).padding(start = SIDE, end = 16.dp), contentAlignment = Alignment.CenterStart) {
        Txt(
            (if (from == to) from else "$from – $to") + (trip?.let { " · $it" } ?: ""),
            style = Dt.style(13f, 600, tabular = true), color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis,
        )
    }
}

/** [wholeList]: no filter is on, so time without a clip is time without a recording. */
@Composable
private fun GapRow(row: Timeline.Gap, wholeList: Boolean) {
    val s = MaterialTheme.colorScheme
    val long = if (row.seconds < 60) "${row.seconds} s" else Format.minutes(row.seconds)
    Box(
        Modifier.fillMaxWidth().height(row.heightDp.dp).drawBehind {
            // A dotted axis: no clip here.
            val x = fromStart((LABEL + BAR / 2).toPx())
            var y = 5.dp.toPx()
            while (y < size.height) { drawCircle(s.outlineVariant, 1.5.dp.toPx(), Offset(x, y)); y += 8.dp.toPx() }
        }.padding(start = SIDE, end = 16.dp),
        contentAlignment = Alignment.CenterStart,
    ) { Txt(if (wholeList) tr("No recording · {0}", long) else long, style = BoardText.rowSub, color = s.outline, maxLines = 1) }
}

@Composable
private fun PieceRow(row: Timeline.Piece, current: State<String?>, thumbs: ThumbnailCache?, onClick: () -> Unit) {
    val s = MaterialTheme.colorScheme
    val c = row.clip
    val photo = row.seconds <= 0
    val color = when {
        c.category == ClipCategory.EVENT -> LocalFixedColors.current.recording
        c.category == ClipCategory.PARKING -> s.tertiary
        photo -> s.secondary
        else -> s.primary
    }
    val description = remember(c) { "${clipLabel(c)}, ${Format.time(c.localTime)}" }
    Box(
        Modifier.fillMaxWidth().height(row.heightDp.dp)
            .clickable(onClickLabel = tr("Show"), role = Role.Button, onClick = onClick)
            .semantics { contentDescription = description }
            .drawBehind {
                val w = BAR.toPx()
                val x = fromStart(LABEL.toPx() + w / 2) - w / 2
                if (photo) {
                    drawCircle(color, w / 2, Offset(x + w / 2, size.height / 2))
                } else {
                    // Read while drawing: the clip at the line changes without composing the rows again.
                    val on = row.event || current.value == c.id
                    drawRoundRect(color.copy(alpha = if (on) 1f else 0.45f), Offset(x, 0.5.dp.toPx()), Size(w, size.height - 1.dp.toPx()), CornerRadius(3.dp.toPx()))
                }
            },
    ) {
        row.ticks.forEach { (t, y) ->
            Txt(
                Format.time(t), style = Dt.style(11f, 500, tabular = true), color = s.onSurfaceVariant, maxLines = 1, textAlign = TextAlign.End,
                modifier = Modifier.width(LABEL - 8.dp).offset(y = (y * row.heightDp).dp - 7.dp),
            )
        }
        val picture = rememberThumb(thumbs, c)
        if (row.event || photo) Card(c, picture, color) else Frame(c, picture)
    }
}

/** A normal clip beside the axis: its first picture and when it began. */
@Composable
private fun Frame(c: Clip, picture: ImageBitmap?) {
    val s = MaterialTheme.colorScheme
    Row(
        Modifier.padding(start = SIDE, end = 16.dp).height(Timeline.PICTURE_DP.dp).padding(vertical = 1.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.fillMaxHeight().aspectRatio(16f / 9f).clip(RoundedCornerShape(8.dp)).background(s.surfaceContainerHigh)) {
            if (picture != null) Image(picture, contentDescription = null, modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
        }
        Txt(Format.time(c.localTime), style = BoardText.rowSub, color = s.onSurfaceVariant, maxLines = 1)
    }
}

/** An event or a photo beside the axis: picture, what it is, when. */
@Composable
private fun Card(c: Clip, picture: ImageBitmap?, color: Color) {
    val s = MaterialTheme.colorScheme
    Row(
        Modifier.padding(start = SIDE, end = 16.dp, top = 4.dp, bottom = 4.dp).fillMaxWidth().height((Timeline.CARD_DP - 8).dp)
            .clip(RoundedCornerShape(12.dp)).background(s.surfaceContainer),
        horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.fillMaxHeight().aspectRatio(16f / 9f).background(s.surfaceContainerHigh)) {
            if (picture != null) Image(picture, contentDescription = null, modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
        }
        Column(Modifier.weight(1f)) {
            Txt(clipLabel(c), style = Dt.style(14f, 600), maxLines = 1, overflow = TextOverflow.Ellipsis)
            Txt(Format.time(c.localTime), style = BoardText.rowSub, color = s.onSurfaceVariant, maxLines = 1)
        }
        Icon(if (c.category == ClipCategory.PHOTO) BoardIcons.Photo else BoardIcons.Bolt, contentDescription = null, tint = color, modifier = Modifier.padding(end = 14.dp).size(18.dp))
    }
}

/** Where the line is, from the top of the list. */
private val LINE = 44.dp
private val LABEL = 72.dp
private val BAR = 10.dp

/** Where what stands beside the axis begins. */
private val SIDE = LABEL + BAR + 14.dp
