package dtt.a800s.ui.home

import androidx.compose.animation.core.animateDpAsState
import androidx.compose.foundation.AndroidEmbeddedExternalSurface
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonGroup
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.Clip
import dtt.a800s.live.LivePlayer
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.Feature
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.PowerSource
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.connection.ConnectionState
import androidx.compose.ui.platform.LocalContext
import dtt.a800s.ui.common.BigNumber
import dtt.a800s.ui.common.LocalNetwork
import dtt.a800s.ui.common.rememberLocalNetworkGate
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.JpegImage
import dtt.a800s.ui.common.PicturePill
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.theme.LocalFixedColors
import java.time.LocalDate

class HomeNav(
    val live: () -> Unit,
    val library: (ClipCategory?) -> Unit,
    val viewer: (String) -> Unit,
    val trips: () -> Unit,
    val health: () -> Unit,
    val settings: () -> Unit,
    val update: () -> Unit,
    val pair: () -> Unit,
)

/** Home (UI-1): the picture on top, one sheet below with the controls and the numbers. */
@Composable
fun HomeScreen(vm: HomeViewModel, nav: HomeNav) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val picture by vm.picture.picture.collectAsStateWithLifecycle()
    var raised by rememberSaveable { mutableStateOf(false) }
    val snackbar = remember { SnackbarHostState() }

    // UI-10: the picture runs only while this screen is visible, in the foreground, sheet resting.
    LifecycleStartEffect(vm) {
        vm.setForeground(true)
        onStopOrDispose { vm.setForeground(false) }
    }
    DisposableEffect(vm) {
        vm.setOnScreen(true)
        onDispose { vm.setOnScreen(false) }
    }
    LaunchedEffect(raised) { vm.setSheetRaised(raised) }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }

    Surface(color = Color.Black, modifier = Modifier.fillMaxSize()) {
        BoxWithConstraints(Modifier.fillMaxSize()) {
            val full = maxHeight
            val density = LocalDensity.current
            // The bottom of the 16:9 picture: the resting sheet starts there (overlapping its rounded
            // corners), so no black band is left between the picture and the sheet.
            var pictureBottom by remember { mutableStateOf(0.dp) }
            Column(Modifier.fillMaxWidth().statusBarsPadding().onSizeChanged { pictureBottom = with(density) { it.height.toDp() } }) {
                TopRow(ui, nav.settings)
                Hero(ui, picture, onTap = { vm.picture.setLiveTapped(true) }, onFullScreen = nav.live, video = vm.picture)
            }
            val top = with(density) { WindowInsets.statusBars.getTop(this).toDp() }
            val restingHeight = if (pictureBottom > 0.dp) (full - top - pictureBottom + SheetOverlap).coerceAtLeast(full * 0.4f)
            else (full - (full * 0.42f)).coerceAtLeast(320.dp)
            val sheetHeight by animateDpAsState(if (raised) full * 0.9f else restingHeight, label = "sheet")
            Sheet(
                ui = ui,
                raised = raised,
                onRaise = { raised = it },
                vm = vm,
                nav = nav,
                modifier = Modifier.align(Alignment.BottomCenter).fillMaxWidth().height(sheetHeight),
            )
            SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).navigationBarsPadding().padding(bottom = 8.dp))
        }
    }
}

/** How far the resting sheet's rounded top overlaps the picture (the Home board: 28 dp). */
private val SheetOverlap = 28.dp

@Composable
private fun TopRow(ui: HomeUi, onSettings: () -> Unit) {
    Row(Modifier.fillMaxWidth().heightIn(min = 56.dp).padding(start = 20.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(ui.cameraName, style = MaterialTheme.typography.titleMedium, color = Color.White, fontWeight = FontWeight.SemiBold)
            Text(connectionLine(ui), style = MaterialTheme.typography.bodySmall, color = Color.White.copy(alpha = 0.75f))
        }
        IconButton(onClick = onSettings) { Icon(DttIcons.Settings, contentDescription = "Settings", tint = Color.White) }
    }
}

private fun connectionLine(ui: HomeUi): String = when (val c = ui.connection) {
    is ConnectionState.Connected -> when (ui.state?.recording?.state) {
        RecordingState.RECORDING -> "Recording · connected"
        RecordingState.STOPPED -> "Not recording · connected"
        else -> "Connected"
    }
    is ConnectionState.Connecting -> "Connecting…"
    is ConnectionState.Disconnected -> if (c.needsPairing) "Removed from the camera" else c.lastSeen?.let { "Not connected · last seen ${Format.time(it)}" } ?: "Not connected"
    ConnectionState.NotPaired -> "Not paired"
}

/**
 * Camera video on the Home picture: a [LivePlayer] on an embedded surface (as on the Live screen),
 * attached to the [PictureController] while the surface exists.
 */
@Composable
private fun HeroVideo(controller: PictureController, modifier: Modifier) {
    AndroidEmbeddedExternalSurface(modifier) {
        onSurface { surface, width, height ->
            val player = LivePlayer(object : LivePlayer.Listener {
                override fun onError(message: String) { heroHandler.post { controller.videoFailed(message) } }
            })
            controller.attachVideo(player)
            player.setSurface(surface, width, height)
            surface.onChanged { w, h -> player.setSurface(this, w, h) }
            surface.onDestroyed {
                controller.attachVideo(null)
                player.release()
            }
        }
    }
}

private val heroHandler = android.os.Handler(android.os.Looper.getMainLooper())

@Composable
private fun Hero(ui: HomeUi, p: PictureController.Picture, onTap: () -> Unit, onFullScreen: () -> Unit, video: PictureController) {
    val fixed = LocalFixedColors.current
    val connected = ui.connection is ConnectionState.Connected
    val description = when (p.mode) {
        PictureRules.Mode.LIVE -> "Front camera, live"
        PictureRules.Mode.STILL -> "Front camera, still picture" + (p.capturedAt?.let { " from ${Format.time(it)}" } ?: "")
        PictureRules.Mode.OFF -> "Front camera picture, paused"
    }
    Box(
        Modifier.fillMaxWidth().aspectRatio(16f / 9f).clickable(enabled = connected, onClickLabel = "Watch live", role = Role.Button, onClick = onTap)
            .semantics { contentDescription = description },
    ) {
        if (p.mode == PictureRules.Mode.LIVE && p.video) {
            HeroVideo(video, Modifier.fillMaxSize())
        } else {
            JpegImage(p.front, contentDescription = null, modifier = Modifier.fillMaxSize())
        }
        if (p.rearAvailable && p.rear != null) {
            JpegImage(
                p.rear, contentDescription = "Rear camera",
                modifier = Modifier.align(Alignment.TopEnd).padding(12.dp).width(112.dp).aspectRatio(16f / 9f).clip(RoundedCornerShape(12.dp)),
            )
        }
        Row(Modifier.align(Alignment.BottomStart).padding(start = 12.dp, end = 12.dp, bottom = SheetOverlap + 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            // Last-known values are not shown as current while the camera is away.
            if (connected && ui.state?.recording?.state == RecordingState.RECORDING) PicturePill("REC", dot = fixed.recording)
            when (p.mode) {
                PictureRules.Mode.LIVE -> PicturePill("LIVE")
                PictureRules.Mode.STILL -> PicturePill("Still · every ${p.refreshS} s")
                PictureRules.Mode.OFF -> Unit
            }
            if (connected) p.note?.let { PicturePill(it) }
        }
        if (connected) {
            IconButton(onClick = onFullScreen, modifier = Modifier.align(Alignment.BottomEnd).padding(end = 4.dp, bottom = SheetOverlap)) {
                Icon(DttIcons.Camera, contentDescription = "Open full-screen live view", tint = Color.White)
            }
        }
        if (!connected) {
            Column(Modifier.align(Alignment.Center).padding(16.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                if (ui.connection is ConnectionState.Connecting) {
                    CircularWavyProgressIndicator(Modifier.size(40.dp))
                    Spacer(Modifier.height(8.dp))
                }
                Text(connectionLine(ui), color = Color.White, style = MaterialTheme.typography.titleMedium)
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Sheet(ui: HomeUi, raised: Boolean, onRaise: (Boolean) -> Unit, vm: HomeViewModel, nav: HomeNav, modifier: Modifier) {
    val s = ui.state
    val connected = ui.connection is ConnectionState.Connected
    Surface(
        modifier = modifier,
        color = MaterialTheme.colorScheme.surface,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
    ) {
        Column(Modifier.fillMaxSize()) {
            // Drag handle: tap or drag to raise/lower. Raising stops the picture (UI-10).
            Box(
                Modifier.fillMaxWidth().height(32.dp)
                    .draggable(rememberDraggableState { d -> if (d < -8) onRaise(true) else if (d > 8) onRaise(false) }, Orientation.Vertical)
                    .clickable(onClickLabel = if (raised) "Lower details" else "Show details", role = Role.Button) { onRaise(!raised) }
                    .semantics { stateDescription = if (raised) "Details shown" else "Details hidden" },
                contentAlignment = Alignment.Center,
            ) {
                Box(Modifier.size(width = 32.dp, height = 4.dp).clip(RoundedCornerShape(2.dp)).background(MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.4f)))
            }
            Column(Modifier.fillMaxWidth().weight(1f).verticalScroll(rememberScrollState()).navigationBarsPadding()) {
                when (ui.connection) {
                    ConnectionState.NotPaired -> NotConnected("No camera paired yet.", "Pair camera", nav.pair)
                    is ConnectionState.Disconnected -> if (ui.connection.needsPairing) {
                        NotConnected("This phone was removed from the camera. Pair it again to use the camera.", "Pair again", nav.pair)
                    } else {
                        NotConnected("The camera isn't in range, or it is off.", "Connect", vm::reconnect)
                    }
                    else -> Unit
                }
                if (ui.connection != ConnectionState.NotPaired) LocalNetworkPrompt(vm::reconnect)
                if (connected) {
                    Actions(ui, vm)
                    FlowRow(
                        Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 8.dp)
                            .clickable(onClickLabel = "Open health", onClick = nav.health),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        val sd = s?.sd
                        BigNumber(sd?.let { Format.percent(100 - (it.freeBytes * 100 / it.totalBytes.coerceAtLeast(1)).toInt()) } ?: "–", "Storage")
                        val t = s?.thermal
                        BigNumber(
                            t?.shownC?.let { Format.degrees(it) } ?: "–",
                            t?.stepName?.replaceFirstChar(Char::uppercase) ?: if (t?.shownIsChip == true) "Chip" else "Heat",
                            color = if ((t?.step ?: 0) >= 2) MaterialTheme.colorScheme.tertiary else MaterialTheme.colorScheme.onSurface,
                        )
                        BigNumber(
                            when (s?.gps?.fix) { GpsFix.FIX_3D, GpsFix.FIX_2D -> "${s.gps?.satellites}"; null -> "–"; else -> "0" },
                            when (s?.gps?.fix) { GpsFix.FIX_3D, GpsFix.FIX_2D -> "GPS sats"; null -> "GPS"; else -> "No GPS fix" },
                        )
                        BigNumber(
                            when (s?.power?.source) { PowerSource.ACC -> "Car"; PowerSource.USB -> "USB"; PowerSource.BATTERY -> "Battery"; else -> "–" },
                            if (s?.power?.parking == true) "Parking mode" else "Power",
                        )
                    }
                }
                ui.update?.let { u ->
                    CardGroup(Modifier.padding(top = 8.dp)) {
                        InfoRow(DttIcons.Update, "Update ${u.version} available", "Recording continues while it copies", modifier = Modifier.clickable(onClick = nav.update)) {
                            Icon(DttIcons.ChevronRight, contentDescription = null)
                        }
                    }
                }
                SectionTitle("Your recordings")
                CardGroup {
                    InfoRow(DttIcons.Library, "Library", "Event, parking and normal clips", modifier = Modifier.clickable { nav.library(null) }) {
                        Icon(DttIcons.ChevronRight, contentDescription = null)
                    }
                    InfoRow(DttIcons.Route, "Trips", ui.weekDistanceM?.let { "${Format.km(it)} this week" } ?: "From the camera's GPS logs", modifier = Modifier.clickable(onClick = nav.trips)) {
                        Icon(DttIcons.ChevronRight, contentDescription = null)
                    }
                }
                if (raised || ui.recentEvents.isNotEmpty()) {
                    SectionTitle("Recent events")
                    if (ui.recentEvents.isEmpty()) {
                        Text("No events.", Modifier.padding(horizontal = 20.dp), color = MaterialTheme.colorScheme.onSurfaceVariant)
                    } else {
                        CardGroup { ui.recentEvents.forEach { EventRow(it) { nav.viewer(it.id) } } }
                    }
                }
                if (raised && s != null) {
                    SectionTitle("Camera")
                    CardGroup {
                        s.recording?.since?.let { InfoRow(null, "Recording since", Format.time(it)) }
                        s.wifi?.let { InfoRow(DttIcons.Wifi, "Wi-Fi", "${it.band} GHz · channel ${it.channel} · ${it.clients} connected") }
                        s.activity?.let { InfoRow(DttIcons.Info, "Activity", "${it.liveViewers} watching live · ${it.downloads} downloading") }
                        s.device?.let { InfoRow(DttIcons.Info, "Software", "${it.model} · ${it.osVersion}") }
                    }
                }
                Spacer(Modifier.height(24.dp))
            }
        }
    }
}

@Composable
private fun NotConnected(text: String, action: String, onAction: () -> Unit) {
    Column(Modifier.fillMaxWidth().padding(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(text, style = MaterialTheme.typography.bodyLarge)
        Button(onClick = onAction, modifier = Modifier.heightIn(min = 56.dp)) { Text(action) }
    }
}

/** Shown while a paired phone lacks Android 17's local network permission (nothing reaches the camera). */
@Composable
private fun LocalNetworkPrompt(onGranted: () -> Unit) {
    val context = LocalContext.current
    var granted by remember { mutableStateOf(LocalNetwork.granted(context)) }
    var denied by remember { mutableStateOf(false) }
    val lan = rememberLocalNetworkGate { denied = true }
    if (granted) return
    NotConnected(
        if (denied) "DTT can't reach the camera without the Nearby devices permission. Allow it in Android's settings for DTT."
        else "Android asks before DTT may reach the camera over its Wi-Fi.",
        "Allow",
    ) { lan { granted = true; onGranted() } }
}

@Composable
private fun Actions(ui: HomeUi, vm: HomeViewModel) {
    // Unknown until the camera reports it: the toggle is off-limits rather than guessing.
    val audio = ui.state?.recording?.audio
    val mic = audio == true
    // S9: the mic is a camera setting, so it needs the phone's lock (once per grace window).
    val gate = rememberUserGate()
    val canMark = Feature.MOMENTS in ui.features
    val canAct = Feature.ACTIONS in ui.features
    // Expressive button group (stable in Material 3 1.5): Photo · Lock clip · Mic.
    ButtonGroup(
        overflowIndicator = { state ->
            IconButton(onClick = { state.show() }) { Icon(DttIcons.More, contentDescription = "More actions") }
        },
        modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp),
    ) {
        clickableItem(onClick = vm::takePhoto, label = "Photo", icon = { Icon(DttIcons.Photo, contentDescription = null) }, weight = 1f, enabled = canAct)
        clickableItem(onClick = vm::lockClip, label = "Lock clip", icon = { Icon(DttIcons.Lock, contentDescription = null) }, weight = 1.3f, enabled = canMark)
        toggleableItem(
            checked = mic, label = when (audio) { true -> "Mic on"; false -> "Mic off"; null -> "Mic" }, enabled = audio != null, onCheckedChange = { on -> gate.check(if (on) "Turn the camera's mic on" else "Turn the camera's mic off") { vm.setMic(on) } },
            icon = { Icon(if (mic) DttIcons.Mic else DttIcons.MicOff, contentDescription = null) }, weight = 1f,
        )
    }
}

@Composable
private fun EventRow(c: Clip, onClick: () -> Unit) {
    val what = when {
        c.category == ClipCategory.PARKING -> "Parking event"
        c.reason == "marked" || c.type == "MK" -> "Locked by you"
        // Phase 1 cameras give no reason for EV clips (G-sensor or the camera's own lock button).
        c.reason == "gsensor" || c.gPeak != null -> "Impact" + (c.gPeak?.let { " · ${Format.g(it)}" } ?: "")
        else -> "Event"
    }
    InfoRow(
        if (c.category == ClipCategory.PARKING) DttIcons.Parking else DttIcons.Bolt,
        what, Format.dayTime(c.localTime, LocalDate.now()),
        modifier = Modifier.clickable(onClickLabel = "Open clip", onClick = onClick),
    ) { Icon(DttIcons.ChevronRight, contentDescription = null) }
}
