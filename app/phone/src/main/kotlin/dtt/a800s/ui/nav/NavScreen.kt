package dtt.a800s.ui.nav

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import dtt.a800s.camera.logic.GeoLink
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.NavPlace
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.camera.nav.NavGuidance
import dtt.a800s.i18n.tr
import dtt.a800s.nav.NavAddon
import dtt.a800s.nav.NavText
import dtt.a800s.ui.common.BigButton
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
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.map.MapContent
import dtt.a800s.ui.map.MapMarker
import dtt.a800s.ui.map.MapSheetScreen
import dtt.a800s.ui.map.TrackMap
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.flow.MutableStateFlow

private fun point(lat: Double, lon: Double) = GpsLines.Line.Point(0, lat, lon, null, null, emptyList(), null)

/**
 * Navigation: where to, the route on the app's map, and the camera guiding along it. [asked] is a
 * place another app handed over; it is taken once. [onSwitch] opens the settings page with the
 * switch for route guidance. [addon]: navigation on the camera, which it comes without.
 */
@Composable
fun NavScreen(vm: NavViewModel, addon: NavAddon, asked: MutableStateFlow<GeoLink?>, onBack: () -> Unit, onSwitch: () -> Unit, onMaps: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val installing by addon.state.collectAsStateWithLifecycle()
    val link by asked.collectAsStateWithLifecycle()
    LaunchedEffect(link) {
        link?.let {
            asked.value = null
            vm.open(it)
        }
    }
    val owner = LocalLifecycleOwner.current
    LaunchedEffect(vm, owner) { owner.repeatOnLifecycle(Lifecycle.State.STARTED) { vm.watch() } }
    val haptics = rememberHaptics()
    var naming by remember { mutableStateOf(false) }
    val s = MaterialTheme.colorScheme
    val muted = s.onSurfaceVariant
    val active = ui.status?.route != null
    val shown = if (active) ui.driving else ui.planned
    val dest = if (active) ui.driving?.to else ui.dest
    // Where the car was when the map was first drawn: the camera does not follow every answer.
    val car = ui.status?.position
    val firstCar = remember(car != null) { car }
    val map = remember(shown, dest, firstCar, ui.maps.firstOrNull()?.info?.id) {
        val line = shown?.route?.line.orEmpty().map { point(it.first, it.second) }
        val box = ui.maps.firstOrNull()?.info
        MapContent(
            tracks = if (line.size >= 2) listOf(line) else emptyList(),
            markers = listOfNotNull(dest?.let { MapMarker(it.lat, it.lon, MapMarker.Kind.END) }),
            focus = when {
                line.size >= 2 -> null
                dest != null && firstCar != null -> TrackGeo.bounds(listOf(listOf(point(dest.lat, dest.lon), point(firstCar.lat, firstCar.lon))))?.withMinSpan(1000.0)
                dest != null -> null
                firstCar != null -> TrackGeo.Bounds(firstCar.lat, firstCar.lon, firstCar.lat, firstCar.lon).withMinSpan(3000.0)
                box != null -> TrackGeo.Bounds(box.south, box.west, box.north, box.east)
                else -> null
            },
        )
    }
    val carNow by rememberUpdatedState(car)

    MapSheetScreen(
        title = tr("Navigation"),
        onBack = onBack,
        mapFraction = 0.5f,
        map = { modifier, fit, attribution ->
            TrackMap(
                map, tr("Map. Hold a finger on a place to drive there"), modifier, fitPadding = fit, attributionPadding = attribution,
                moving = { carNow?.let { it.lat to it.lon } },
                onLongPress = { lat, lon -> if (!active) { haptics.perform(HapticEvent.Tick); vm.pin(lat, lon) } },
            )
        },
    ) {
        Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            ui.offline?.let { OfflineCard(it, extra = tr("A route starts where the camera is, so the camera must be connected.")) }
            ui.message?.let { m ->
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Txt(m, style = BoardText.rowSub, color = s.error, modifier = Modifier.weight(1f))
                    PressTextButton(onClick = vm::messageShown) { Text(tr("OK")) }
                }
            }
            when {
                ui.unsupported && ui.offline == null -> Txt(tr("This camera's software has no navigation. Update the camera."), style = BoardText.body, color = muted)
                active -> Driving(ui, vm)
                ui.status?.addon == false || installing.step != null -> NavAddonPanel(addon, installing.copy(installed = ui.status?.addon))
                ui.status?.guidanceOn == false -> {
                    Txt(tr("Route guidance is off. Switch it on to send routes to the camera."), style = BoardText.body, color = muted)
                    BigButton(tr("Open settings"), onSwitch)
                }
                ui.mapsRead && ui.maps.isEmpty() -> {
                    Txt(tr("Navigation works without internet, from a map file on this phone and on the camera. There is no map on this phone yet."), style = BoardText.body, color = muted)
                    BigButton(tr("Get a map"), onMaps)
                }
                else -> {
                    OutlinedTextField(
                        ui.query, vm::setQuery, label = { Txt(tr("Where to?"), BoardText.rowSub) }, singleLine = true, modifier = Modifier.fillMaxWidth(),
                        trailingIcon = if (ui.query.isEmpty()) null else {
                            { RowIconButton(BoardIcons.Close, tr("Clear"), { vm.setQuery("") }) }
                        },
                    )
                    val results = ui.results
                    when {
                        results != null -> Results(ui, vm)
                        ui.dest != null -> Destination(ui, vm, onMaps) { naming = true }
                        else -> Places(ui, vm)
                    }
                    if (results == null) {
                        BoardGroup {
                            BoardRow(
                                tr("Avoid toll roads"), groupShape(0, 2), toggled = ui.avoidTolls, onToggle = vm::setAvoidTolls,
                                trailing = { BoardSwitch(ui.avoidTolls, null) },
                            )
                            BoardRow(
                                tr("Maps"), groupShape(1, 2),
                                subtitle = tr("{0} on this phone, {1} on the camera", ui.maps.size, ui.status?.packs?.size?.toString() ?: "–"),
                                leading = { BlobIcon(BoardIcons.Download, BlobShapes.Cookie, BlobTone.Primary) },
                                onClick = onMaps, trailing = { Chevron() },
                            )
                        }
                    }
                }
            }
        }
    }

    if (naming) {
        val place = ui.dest
        var name by rememberSaveable(place) { mutableStateOf(place?.name.orEmpty()) }
        AlertDialog(
            onDismissRequest = { naming = false },
            title = { Text(tr("Save this place")) },
            text = {
                Column {
                    OutlinedTextField(name, { name = it.take(60) }, label = { Text(tr("Name")) }, singleLine = true)
                    Text(tr("Saved places stay on this phone."), Modifier.padding(top = 8.dp), style = BoardText.rowSub)
                }
            },
            confirmButton = { PressTextButton(onClick = { naming = false; vm.save(name) }, enabled = name.isNotBlank()) { Text(tr("Save")) } },
            dismissButton = { PressTextButton(onClick = { naming = false }) { Text(tr("Cancel")) } },
        )
    }
}

/** The camera has a route. */
@Composable
private fun Driving(ui: NavUi, vm: NavViewModel) {
    val s = MaterialTheme.colorScheme
    val g = ui.status?.guidance
    ui.driving?.to?.let { Txt(tr("To {0}", it.name), style = BoardText.tileTitle, color = s.onSurface) }
    when (g?.state) {
        null -> Txt(tr("The camera has the route and starts guiding when it has a GPS fix."), style = BoardText.body, color = s.onSurfaceVariant)
        NavGuidance.State.ARRIVED -> Txt(tr("Arrived."), style = BoardText.body, color = s.onSurface)
        NavGuidance.State.LOST -> Txt(tr("The camera cannot read the map for this route, so it does not guide. Check the card, or send the map again."), style = BoardText.body, color = s.error)
        NavGuidance.State.OFF -> Txt(tr("Off the route. The camera is finding the way back."), style = BoardText.body, color = s.onSurface)
        NavGuidance.State.ON -> {
            NavText.turn(g.turn, g.exit)?.let { turn ->
                Txt(tr("{0} in {1}", turn, NavText.distance(g.distM)), style = BoardText.tileTitle, color = s.onSurface)
            }
            if (g.road.isNotBlank()) Txt(g.road, style = BoardText.body, color = s.onSurfaceVariant)
            Txt(tr("{0} · {1} left", NavText.distance(g.leftM), Format.minutes(g.leftS.toLong())), style = BoardText.body, color = s.onSurfaceVariant)
        }
    }
    if (g == null) {
        ui.status?.route?.let { Txt(tr("About {0} of driving.", Format.minutes(it.seconds.toLong())), style = BoardText.rowSub, color = s.onSurfaceVariant) }
    }
    BigButton(tr("Stop navigation"), vm::stop, enabled = !ui.busy && ui.offline == null, tonal = true)
}

@Composable
private fun Results(ui: NavUi, vm: NavViewModel) {
    val found = ui.results.orEmpty()
    if (found.isEmpty()) {
        Txt(tr("Nothing with that name on this phone's maps."), style = BoardText.body, color = MaterialTheme.colorScheme.onSurfaceVariant)
        return
    }
    BoardGroup {
        found.forEachIndexed { i, p ->
            BoardRow(p.name, groupShape(i, found.size), subtitle = p.place.ifBlank { null }, onClick = { vm.pick(p) })
        }
    }
}

/** A place is chosen: the route to it, and the start. */
@Composable
private fun Destination(ui: NavUi, vm: NavViewModel, onMaps: () -> Unit, onSave: () -> Unit) {
    val s = MaterialTheme.colorScheme
    val dest = ui.dest ?: return
    val planned = ui.planned
    Txt(dest.name, style = BoardText.tileTitle, color = s.onSurface)
    when {
        ui.planError != null -> Txt(ui.planError, style = BoardText.body, color = s.error)
        planned != null -> {
            Txt("${NavText.distance(planned.route.meters)} · ${Format.minutes(planned.route.seconds.toLong())}", style = BoardText.body, color = s.onSurface)
            if (planned.route.endOffM > 60) {
                Txt(tr("The nearest road on the map is {0} from that place. The route ends there.", NavText.distance(planned.route.endOffM)), style = BoardText.rowSub, color = s.onSurfaceVariant)
            }
        }
        ui.planning -> {
            Txt(tr("Working out the route…"), style = BoardText.body, color = s.onSurfaceVariant)
            LinearWavyProgressIndicator(Modifier.fillMaxWidth())
        }
        ui.offline != null -> Unit
        ui.status == null -> Txt(tr("Asking the camera where it is…"), style = BoardText.body, color = s.onSurfaceVariant)
        ui.status.position == null -> Txt(tr("The camera has no GPS position yet. A route starts where the camera is."), style = BoardText.body, color = s.onSurfaceVariant)
    }
    if (planned != null && ui.status != null && !ui.cameraHasMap) {
        Txt(tr("The camera does not have this map yet. Send it to the camera first."), style = BoardText.rowSub, color = s.onSurfaceVariant)
        BigButton(tr("Send the map"), onMaps)
    } else {
        BigButton(tr("Start"), vm::start, icon = BoardIcons.Navigate, enabled = planned != null && !ui.busy && ui.offline == null)
    }
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        PressTextButton(onClick = onSave) { Text(tr("Save place")) }
        PressTextButton(onClick = vm::clear) { Text(tr("Clear")) }
    }
}

/** Nothing chosen: the saved places and the last destinations. */
@Composable
private fun Places(ui: NavUi, vm: NavViewModel) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Txt(tr("Type a name, or hold a finger on the map."), style = BoardText.rowSub, color = muted)
    PlaceGroup(tr("Saved places"), ui.places.saved, vm)
    PlaceGroup(tr("Recent"), ui.places.recent, vm)
    if (ui.places.recent.isNotEmpty()) PressTextButton(onClick = vm::clearRecent) { Text(tr("Clear recent places")) }
}

@Composable
private fun PlaceGroup(title: String, places: List<NavPlace>, vm: NavViewModel) {
    if (places.isEmpty()) return
    BoardSection(title)
    BoardGroup {
        places.forEachIndexed { i, p ->
            BoardRow(
                p.name, groupShape(i, places.size), onClick = { vm.pick(p) },
                trailing = { RowIconButton(BoardIcons.Delete, tr("Remove {0}", p.name), { vm.forget(p) }) },
            )
        }
    }
}

/** A 48 dp icon button at the end of a row. */
@Composable
internal fun RowIconButton(icon: ImageVector, contentDescription: String, onClick: () -> Unit, enabled: Boolean = true) {
    IconButton(onClick = rememberHaptics().onClick(action = onClick), modifier = Modifier.size(48.dp), enabled = enabled) {
        Icon(icon, contentDescription = contentDescription, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(22.dp))
    }
}
