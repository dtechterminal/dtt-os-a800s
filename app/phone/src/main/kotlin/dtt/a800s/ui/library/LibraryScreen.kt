package dtt.a800s.ui.library

import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.haptics.HapticEvent
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.JpegImage
import dtt.a800s.ui.common.PicturePill
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.common.SubScreen

@Composable
fun LibraryScreen(vm: LibraryViewModel, files: DeviceFiles, onBack: () -> Unit, onOpen: (String) -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val context = LocalContext.current
    // S9: deleting from the camera needs the phone's biometric or screen lock.
    val gate = rememberUserGate()
    LaunchedEffect(vm) { vm.share.collect { context.startActivity(files.share(it, "video/mp4")) } }
    SubScreen(
        title = if (ui.selecting) "${ui.selected.size} selected" else "Library",
        onBack = if (ui.selecting) vm::clearSelection else onBack,
        scroll = false,
        actions = {
            if (ui.selecting) {
                IconButton(onClick = { vm.download(false) }) { Icon(DttIcons.Download, contentDescription = "Save to phone") }
                IconButton(onClick = { vm.download(true) }) { Icon(DttIcons.Share, contentDescription = "Share") }
                IconButton(onClick = { gate.check("Delete ${ui.selected.size} from the camera") { vm.delete() } }) { Icon(DttIcons.Delete, contentDescription = "Delete from camera") }
            }
        },
    ) {
        LazyRow(contentPadding = PaddingValues(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            items(LibraryFilter.entries) { f ->
                FilterChip(selected = ui.filter == f, onClick = { vm.setFilter(f) }, label = { Text(f.label) }, modifier = Modifier.heightIn(min = 48.dp))
            }
        }
        ui.busy?.let { b ->
            Column(Modifier.padding(horizontal = 20.dp, vertical = 8.dp)) {
                Text(b, style = MaterialTheme.typography.bodyMedium)
                LinearWavyProgressIndicator(progress = { ui.progress ?: 0f }, modifier = Modifier.fillMaxWidth().padding(top = 8.dp))
            }
        }
        ui.error?.let { Text(it, Modifier.padding(horizontal = 20.dp, vertical = 8.dp), color = MaterialTheme.colorScheme.error) }
        if (ui.loading && ui.groups.isEmpty()) {
            Box(Modifier.fillMaxWidth().padding(48.dp), contentAlignment = Alignment.Center) { CircularWavyProgressIndicator() }
        } else if (ui.groups.isEmpty()) {
            Text("No clips here.", Modifier.padding(20.dp), color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        val haptics = rememberHaptics()
        LazyColumn(Modifier.fillMaxWidth().weight(1f), contentPadding = PaddingValues(bottom = 24.dp)) {
            ui.groups.forEach { g ->
                item(key = "h:" + g.title) { SectionTitle(g.title) }
                items(g.clips, key = { it.id }) { c ->
                    ClipRow(
                        c, selected = c.id in ui.selected, thumbnail = { vm.thumbnail(c) },
                        onClick = {
                            if (ui.selecting) { haptics.perform(HapticEvent.Tick); vm.toggle(c.id) } else onOpen(c.id)
                        },
                        onLongClick = { haptics.perform(HapticEvent.LongPress); vm.toggle(c.id) },
                    )
                }
            }
        }
    }
}

@Composable
private fun ClipRow(c: Clip, selected: Boolean, thumbnail: suspend () -> ByteArray?, onClick: () -> Unit, onLongClick: () -> Unit) {
    val thumb by produceState<ByteArray?>(null, c.id) { value = thumbnail() }
    val label = clipLabel(c)
    Row(
        Modifier.fillMaxWidth().heightIn(min = 72.dp)
            .combinedClickable(onClickLabel = "Open", onLongClickLabel = "Select", role = Role.Button, onLongClick = onLongClick, onClick = onClick)
            .semantics { this.selected = selected }
            .padding(horizontal = 20.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Box(
            Modifier.width(112.dp).aspectRatio(16f / 9f).clip(RoundedCornerShape(12.dp))
                .background(MaterialTheme.colorScheme.surfaceContainerHigh),
        ) {
            // No thumbnail (a camera without the `thumbs` feature, or none for this file): a plain tile.
            if (thumb == null) {
                Icon(
                    if (c.category == ClipCategory.PHOTO) DttIcons.Photo else DttIcons.Camera, contentDescription = null,
                    tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.align(Alignment.Center),
                )
            }
            JpegImage(thumb, contentDescription = null)
            if (selected) Box(Modifier.align(Alignment.TopStart).padding(4.dp)) { Icon(DttIcons.Check, contentDescription = null, tint = MaterialTheme.colorScheme.primary) }
            if (c.protected) PicturePill("Locked", Modifier.align(Alignment.BottomStart).padding(4.dp))
        }
        Column(Modifier.weight(1f)) {
            Text(label, style = MaterialTheme.typography.bodyLarge)
            Text(
                "${Format.time(c.localTime)} · ${Format.clipDuration(c.durationS)} · ${c.files.size} camera${if (c.files.size == 1) "" else "s"}",
                style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

fun clipLabel(c: Clip): String = when (c.category) {
    ClipCategory.EVENT -> when {
        c.type == "MK" || c.reason == "marked" -> "Locked by you"
        // Phase 1 cameras give no reason for EV clips (G-sensor or the camera's own lock button).
        c.reason == "gsensor" || c.gPeak != null -> "Impact" + (c.gPeak?.let { " · ${Format.g(it)}" } ?: "")
        else -> "Event"
    }
    ClipCategory.PARKING -> "Parking event"
    ClipCategory.PHOTO -> "Photo"
    ClipCategory.LAPSE -> "Time-lapse"
    ClipCategory.NORMAL -> "Drive"
}
