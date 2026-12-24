package dtt.a800s.ui.nav

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import dtt.a800s.camera.nav.NavPack
import dtt.a800s.i18n.tr
import dtt.a800s.nav.MapIndexError
import dtt.a800s.nav.NavAddon
import dtt.a800s.nav.PhoneMap
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Txt
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

/** What is asked before it is removed. */
private sealed interface Removing {
    data class FromPhone(val map: PhoneMap) : Removing
    data class FromCamera(val pack: NavPack) : Removing
}

private fun day(s: Long?): String? =
    s?.takeIf { it > 0 }?.let { Instant.ofEpochSecond(it).atZone(ZoneId.systemDefault()).toLocalDate().format(DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM)) }

private fun about(bytes: Long, dataS: Long?): String = day(dataS)?.let { tr("{0} · map data of {1}", Format.bytes(bytes), it) } ?: Format.bytes(bytes)

/** What Android says the picked file's size is, if it says. */
private fun sizeOf(resolver: ContentResolver, uri: Uri): Long? = runCatching {
    resolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { c -> if (c.moveToFirst() && !c.isNull(0)) c.getLong(0) else null }
}.getOrNull()

/** Maps: the pack files on this phone and on the camera. */
@Composable
fun MapPacksScreen(vm: MapPacksViewModel, addon: NavAddon, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val installing by addon.state.collectAsStateWithLifecycle()
    val owner = LocalLifecycleOwner.current
    LaunchedEffect(vm, owner) { owner.repeatOnLifecycle(Lifecycle.State.STARTED) { vm.watch() } }
    val resolver = LocalContext.current.contentResolver
    val haptics = rememberHaptics()
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) vm.import(sizeOf(resolver, uri)) { resolver.openInputStream(uri) }
    }
    var removing by remember { mutableStateOf<Removing?>(null) }
    val s = MaterialTheme.colorScheme
    val muted = s.onSurfaceVariant
    val side = Modifier.padding(horizontal = 16.dp)
    val note = Modifier.padding(horizontal = 20.dp, vertical = 6.dp)
    val status = ui.status
    val sending = ui.sender.sending
    val onCamera = status?.packs.orEmpty()
    val onPhone = ui.library.maps

    SubScreen(tr("Maps"), onBack) {
        Txt(
            tr("A map is one file with the roads and names of a country or region. Navigation needs the same file on this phone, to find places and routes, and on the camera, to guide without the phone."),
            style = BoardText.rowSub, color = muted, modifier = note,
        )
        (ui.message ?: ui.sender.message)?.let { m ->
            Row(Modifier.padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                Txt(m, style = BoardText.rowSub, color = s.onSurface, modifier = Modifier.weight(1f))
                PressTextButton(onClick = vm::messageShown) { Text(tr("OK")) }
            }
        }
        ui.offline?.let { OfflineCard(it, Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }

        val noNavigation = status?.addon == false
        if (noNavigation) NavAddonPanel(addon, installing.copy(installed = false), side.padding(vertical = 8.dp))

        if (sending != null) {
            BoardSection(tr("Sending to the camera"), side.padding(vertical = 8.dp))
            BoardGroup(side) {
                BoardRow(
                    sending.name, groupShape(0, 1),
                    subtitle = if (sending.checking) tr("The camera is checking the map…") else tr("{0} of {1}", Format.bytes(sending.bytes), Format.bytes(sending.total)),
                    trailing = { PressTextButton(onClick = vm::cancelSend) { Text(tr("Stop")) } },
                    below = {
                        if (sending.checking) LinearWavyProgressIndicator(Modifier.fillMaxWidth())
                        else LinearProgressIndicator(progress = { (sending.bytes.toFloat() / sending.total.coerceAtLeast(1)).coerceIn(0f, 1f) }, modifier = Modifier.fillMaxWidth())
                    },
                )
            }
            Txt(tr("Keep the car standing still until it is done. If it stops, it goes on from there the next time."), style = BoardText.rowSub, color = muted, modifier = note)
        }

        BoardSection(tr("On this phone"), side.padding(vertical = 8.dp))
        if (onPhone.isEmpty()) {
            Txt(tr("No map yet."), style = BoardText.rowSub, color = muted, modifier = note)
        } else {
            BoardGroup(side) {
                onPhone.forEachIndexed { i, m ->
                    val there = onCamera.any { it.id == m.info.id }
                    BoardRow(
                        m.info.name, groupShape(i, onPhone.size),
                        subtitle = about(m.info.bytes, m.info.dataS).let { if (there) tr("{0} · on the camera", it) else it },
                        trailing = {
                            if (!there && status != null) {
                                FilledTonalButton(onClick = { haptics.perform(HapticEvent.Press); vm.send(m) }, enabled = sending == null && ui.offline == null && !noNavigation) { Text(tr("Send")) }
                            }
                            RowIconButton(BoardIcons.Delete, tr("Remove {0} from this phone", m.info.name), { removing = Removing.FromPhone(m) }, enabled = sending?.id != m.info.id)
                        },
                    )
                }
            }
        }
        if (ui.importing) {
            Txt(tr("Copying the file…"), style = BoardText.rowSub, color = muted, modifier = note)
            LinearWavyProgressIndicator(Modifier.fillMaxWidth().padding(horizontal = 20.dp))
        }
        BigButton(tr("Import a map file"), { pick.launch(arrayOf("*/*")) }, side.padding(top = 10.dp), icon = BoardIcons.Upload, enabled = !ui.importing, tonal = true)

        if (status != null) {
            BoardSection(tr("On the camera"), side.padding(top = 16.dp, bottom = 8.dp))
            if (!status.card) {
                Txt(tr("The camera has no memory card. Maps are kept on the card."), style = BoardText.rowSub, color = s.error, modifier = note)
            } else if (onCamera.isEmpty()) {
                Txt(tr("No map yet."), style = BoardText.rowSub, color = muted, modifier = note)
            } else {
                BoardGroup(side) {
                    onCamera.forEachIndexed { i, p ->
                        BoardRow(
                            p.name, groupShape(i, onCamera.size), subtitle = about(p.bytes, p.dataS),
                            trailing = { RowIconButton(BoardIcons.Delete, tr("Remove {0} from the camera", p.name), { removing = Removing.FromCamera(p) }, enabled = !ui.busy && sending == null) },
                        )
                    }
                }
            }
            if (status.card) {
                Txt(
                    tr("Maps use {0} of the {1} the camera gives them. They are on the memory card, beside the clips.", Format.bytes(status.usedBytes), Format.bytes(status.maxBytes)),
                    style = BoardText.rowSub, color = muted, modifier = note,
                )
            }
            if (status.moving == true) Txt(tr("The car is moving: maps can be sent and removed when it stands still."), style = BoardText.rowSub, color = muted, modifier = note)
        }

        BoardSection(tr("Download"), side.padding(top = 16.dp, bottom = 8.dp))
        val offered = ui.library.index?.maps.orEmpty().filter { e -> onPhone.none { it.info.id == e.id } }
        val download = ui.library.download
        when {
            ui.library.index == null && ui.library.checking -> Txt(tr("Checking…"), style = BoardText.rowSub, color = muted, modifier = note)
            ui.library.index == null -> Txt(
                when (ui.library.indexError) {
                    MapIndexError.NONE_YET, null -> tr("No maps are published for download yet. Make a map file on a computer with the project's navpack tool, from OpenStreetMap data, and import it here.")
                    MapIndexError.OFFLINE -> tr("Couldn't download the list of maps. Check the phone's internet connection.")
                    MapIndexError.SERVER, MapIndexError.BAD_FILE -> tr("The list of maps could not be read.")
                },
                style = BoardText.rowSub, color = muted, modifier = note,
            )
            offered.isEmpty() -> Txt(tr("Every published map is on this phone."), style = BoardText.rowSub, color = muted, modifier = note)
            else -> BoardGroup(side) {
                offered.forEachIndexed { i, e ->
                    val mine = download?.id == e.id
                    BoardRow(
                        e.name, groupShape(i, offered.size),
                        subtitle = if (mine) tr("{0} of {1}", Format.bytes(download.bytes), Format.bytes(download.total)) else about(e.bytes, e.data),
                        trailing = if (download != null) null else {
                            { FilledTonalButton(onClick = { haptics.perform(HapticEvent.Press); vm.download(e) }) { Text(tr("Download")) } }
                        },
                        below = if (!mine) null else {
                            { LinearProgressIndicator(progress = { (download.bytes.toFloat() / download.total.coerceAtLeast(1)).coerceIn(0f, 1f) }, modifier = Modifier.fillMaxWidth()) }
                        },
                    )
                }
            }
        }

        val credits = (onPhone.map { it.info.credit } + onCamera.map { it.credit }).map { it.trim() }.filter { it.isNotEmpty() }.distinct()
        credits.forEach { Txt(it, style = BoardText.rowSub, color = muted, modifier = note) }
        Spacer(Modifier.height(20.dp))
    }

    removing?.let { r ->
        val name = when (r) {
            is Removing.FromPhone -> r.map.info.name
            is Removing.FromCamera -> r.pack.name
        }
        AlertDialog(
            onDismissRequest = { removing = null },
            title = { Text(if (r is Removing.FromPhone) tr("Remove {0} from this phone?", name) else tr("Remove {0} from the camera?", name)) },
            text = {
                Text(
                    if (r is Removing.FromPhone) tr("Places and routes on this map can't be found until you import or download it again.")
                    else tr("The camera can't guide on this map until you send it again. A route on it ends."),
                )
            },
            confirmButton = {
                PressTextButton(onClick = {
                    removing = null
                    when (r) {
                        is Removing.FromPhone -> vm.removeFromPhone(r.map.info.id)
                        is Removing.FromCamera -> vm.removeFromCamera(r.pack.id)
                    }
                }) { Text(tr("Remove")) }
            },
            dismissButton = { PressTextButton(onClick = { removing = null }) { Text(tr("Cancel")) } },
        )
    }
}
