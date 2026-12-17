package dtt.a800s.ui.library

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.SplitButtonDefaults
import androidx.compose.material3.SplitButtonLayout
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.camera.logic.Trips
import dtt.a800s.ui.map.MapContent
import dtt.a800s.ui.map.MapMarker
import dtt.a800s.ui.map.TrackMap
import kotlin.math.roundToInt
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.JpegImage
import dtt.a800s.ui.common.PicturePill
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.common.SubScreen
import java.time.LocalDate

@Composable
fun ViewerScreen(vm: ViewerViewModel, files: DeviceFiles, onBack: () -> Unit, onTrip: (startS: Long) -> Unit = {}) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val context = LocalContext.current
    LaunchedEffect(vm) { vm.share.collect { (f, mime) -> context.startActivity(files.share(f, mime)) } }
    val c = ui.clip
    SubScreen(title = c?.let { clipLabel(it) } ?: "Clip", onBack = onBack) {
        Box(Modifier.fillMaxWidth().aspectRatio(16f / 9f)) {
            JpegImage(ui.front, contentDescription = "Front camera, first frame", modifier = Modifier.fillMaxSize())
            if (ui.rear != null) {
                JpegImage(
                    ui.rear, contentDescription = "Rear camera, first frame",
                    modifier = Modifier.align(Alignment.TopEnd).padding(12.dp).width(112.dp).aspectRatio(16f / 9f).clip(RoundedCornerShape(12.dp)),
                )
            }
            PicturePill("Playback not built yet", Modifier.align(Alignment.BottomStart).padding(12.dp))
        }
        if (c != null) {
            Text(
                "${Format.dayTime(c.localTime, LocalDate.now())} · ${Format.clipDuration(c.durationS)}" + if (ui.locked) " · Locked" else "",
                Modifier.padding(horizontal = 20.dp, vertical = 12.dp).semantics { stateDescription = if (ui.locked) "Locked" else "Not locked" },
                style = MaterialTheme.typography.bodyLarge,
            )
            ui.place?.let { p -> ClipMap(c, p, onTrip) }
            Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                SaveSplitButton(onSave = vm::save)
                OutlinedButton(onClick = { vm.save(null, thenShare = true) }, modifier = Modifier.heightIn(min = 48.dp)) {
                    Icon(DttIcons.Share, contentDescription = null)
                    Spacer(Modifier.width(8.dp))
                    Text("Share")
                }
            }
            ui.busy?.let { b ->
                Column(Modifier.padding(horizontal = 20.dp, vertical = 12.dp)) {
                    Text(b, style = MaterialTheme.typography.bodyMedium)
                    val p = ui.progress
                    if (p != null) LinearWavyProgressIndicator(progress = { p }, Modifier.fillMaxWidth().padding(top = 8.dp))
                    else LinearWavyProgressIndicator(Modifier.fillMaxWidth().padding(top = 8.dp))
                }
            }
            ui.message?.let { m ->
                Row(Modifier.padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(m, Modifier.weight(1f), color = MaterialTheme.colorScheme.onSurfaceVariant)
                    TextButton(onClick = vm::messageShown) { Text("OK") }
                }
            }
            SectionTitle("This clip")
            CardGroup {
                if (ui.canPack) {
                    InfoRow(DttIcons.Shield, "Incident pack", "The clip with the camera's signed proof, for insurers or police") {
                        TextButton(onClick = vm::incidentPack, modifier = Modifier.heightIn(min = 48.dp)) { Text("Create") }
                    }
                }
                ui.pack?.let { p ->
                    InfoRow(
                        DttIcons.Check, if (p.allVerified) "Verified on this phone" else "Verification failed",
                        "${p.verifications.size} files · ${Format.bytes(p.sizeBytes)}",
                    )
                }
                if (ui.canUnlock) {
                    InfoRow(DttIcons.Unlock, "Not an event", "Unlock and move back to normal clips") {
                        TextButton(onClick = vm::notAnEvent, modifier = Modifier.heightIn(min = 48.dp)) { Text("Unlock") }
                    }
                }
                if (ui.canLock) {
                    InfoRow(DttIcons.Lock, "Lock this clip", "Keep it from being overwritten") {
                        TextButton(onClick = vm::lock, modifier = Modifier.heightIn(min = 48.dp)) { Text("Lock") }
                    }
                }
                c.files.forEach { f ->
                    InfoRow(DttIcons.Camera, if (f.camera == CameraSide.FRONT) "Front" else "Rear", "${f.name} · ${Format.bytes(f.sizeBytes)}")
                }
            }
            Spacer(Modifier.height(24.dp))
        }
    }
}

/** Viewer board: the route map with the clip's place marked; its part of the trip drawn on top. */
@Composable
private fun ClipMap(c: Clip, p: TrackGeo.ClipPlace, onTrip: (Long) -> Unit) {
    val content = remember(p) {
        MapContent(
            tracks = listOfNotNull(p.trip?.points?.takeIf { !p.parked }),
            highlight = p.segment,
            markers = listOf(MapMarker(p.point.lat, p.point.lon, MapMarker.Kind.CLIP)),
            // A minute of driving is a few hundred metres: show the streets around it too.
            minSpanM = 1_500.0,
        )
    }
    val what = when {
        p.parked -> "Parked here"
        c.category == ClipCategory.EVENT && p.trip?.brakePoints?.any { it.t == p.point.t } == true -> "Impact here"
        else -> "Recorded here"
    }
    val speed = p.point.speed?.takeIf { !p.parked }?.let { " · ${it.roundToInt()} km/h" } ?: ""
    val trip = p.trip
    Column(Modifier.padding(horizontal = 16.dp).padding(bottom = 12.dp)) {
        TrackMap(
            content,
            "$what: ${Trips.formatLatLon(p.point.lat, p.point.lon)}" + (trip?.let { ", on the drive from ${it.from} to ${it.to}" } ?: ""),
            Modifier.fillMaxWidth().height(200.dp).clip(RoundedCornerShape(28.dp))
                .then(if (trip != null && !p.parked) Modifier.clickable(onClickLabel = "Open trip") { onTrip(trip.start.epochSecond) } else Modifier),
            interactive = false,
            fitPadding = PaddingValues(28.dp),
        )
        Text(
            "$what$speed" + (trip?.takeIf { !p.parked }?.let { " · ${it.from} → ${it.to}" } ?: ""),
            Modifier.padding(start = 4.dp, top = 6.dp),
            style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** Expressive split button (SplitButtonLayout, stable in Material 3 1.5): Save | ▾ front only / rear only. */
@Composable
private fun SaveSplitButton(onSave: (CameraSide?) -> Unit) {
    var menu by remember { mutableStateOf(false) }
    Box {
        SplitButtonLayout(
            leadingButton = {
                SplitButtonDefaults.LeadingButton(onClick = { onSave(null) }, modifier = Modifier.heightIn(min = 48.dp)) {
                    Icon(DttIcons.Download, contentDescription = null)
                    Spacer(Modifier.width(8.dp))
                    Text("Save")
                }
            },
            trailingButton = {
                SplitButtonDefaults.TrailingButton(checked = menu, onCheckedChange = { menu = it }, modifier = Modifier.heightIn(min = 48.dp)) {
                    Icon(DttIcons.ChevronDown, contentDescription = "Save options")
                }
            },
        )
        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
            DropdownMenuItem(text = { Text("Front and rear") }, onClick = { menu = false; onSave(null) })
            DropdownMenuItem(text = { Text("Front only") }, onClick = { menu = false; onSave(CameraSide.FRONT) })
            DropdownMenuItem(text = { Text("Rear only") }, onClick = { menu = false; onSave(CameraSide.REAR) })
        }
    }
}
