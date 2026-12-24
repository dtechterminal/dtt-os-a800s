package dtt.a800s.ui.home

import android.content.Intent
import android.provider.Settings
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.AndroidEmbeddedExternalSurface
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsBottomHeight
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.BiasAlignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.PowerSource
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.JoinFailureWords
import dtt.a800s.connection.WifiOffWords
import dtt.a800s.i18n.I18n
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trOf
import dtt.a800s.i18n.trn
import dtt.a800s.live.LivePlayer
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.GoodBadge
import dtt.a800s.ui.common.GroupButton
import dtt.a800s.ui.common.JpegImage
import dtt.a800s.ui.common.LocalNetwork
import dtt.a800s.ui.common.PictureIconButton
import dtt.a800s.ui.common.PicturePill
import dtt.a800s.ui.common.fromStart
import dtt.a800s.ui.common.rememberLocalNetworkGate
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.library.clipLabel
import dtt.a800s.ui.library.rememberThumb
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt
import dtt.a800s.update.HomeUpdateCard
import java.time.LocalDate

class HomeNav(
    val live: () -> Unit,
    val library: (ClipCategory?) -> Unit,
    val viewer: (String) -> Unit,
    val trips: () -> Unit,
    /** Performance (shown when the camera says it has it). */
    val performance: () -> Unit,
    /** Navigation (shown while the camera has route guidance on). */
    val navigate: () -> Unit,
    val health: () -> Unit,
    val settings: () -> Unit,
    val update: () -> Unit,
    val pair: () -> Unit,
)

/*
 * Home (Main, HomeSheet and HomeLight boards): the camera picture fills the screen behind the
 * status bar, the camera's name over it, and one sheet below. Resting, the sheet wraps its content
 * (actions, the figure row, the update card, Library and Trips) and the picture fills the rest;
 * raised, the picture shrinks to a 148 dp strip (dimmed, picture stops per UI-10) and the sheet
 * shows the big Storage and Heat readouts, GPS and power rows and the recent event thumbnails.
 * Board y values count a 28 dp status bar; here they are offsets from the real one.
 */

/** How far the sheet's rounded top overlaps the picture (board: 28 dp). */
private val SheetOverlap = 28.dp

/** Raised: the sheet's top 120 dp from the board's top, i.e. 92 dp below the status bar. */
private val RaisedTopBelowStatus = 92.dp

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
    HapticOutcomes(vm.outcomes)

    val density = LocalDensity.current
    val statusTop = with(density) { WindowInsets.statusBars.getTop(this).toDp() }
    val navBottom = with(density) { WindowInsets.navigationBars.getBottom(this).toDp() }
    Box(Modifier.fillMaxSize().background(Color.Black)) {
        BoxWithConstraints(Modifier.fillMaxSize()) {
            if (HomeLayout.landscape(maxWidth.value, maxHeight.value)) {
                LandscapeHome(ui, picture, vm, nav, pictureWidth = HomeLayout.pictureWidth(maxWidth.value).dp, statusTop = statusTop)
                return@BoxWithConstraints
            }
            val full = maxHeight
            // The resting sheet's content height (measured; the board's is 364 dp).
            var restingContent by remember { mutableStateOf(0.dp) }
            val resting = (if (restingContent > 0.dp) restingContent else 364.dp) + navBottom
            val raisedHeight = full - statusTop - RaisedTopBelowStatus
            val spec = spring<Dp>(dampingRatio = 0.75f, stiffness = 380f)
            val sheetHeight by animateDpAsState(if (raised) raisedHeight else resting.coerceAtMost(full * 0.75f), spec, label = "sheet")
            val pictureHeight = full - sheetHeight + SheetOverlap

            Hero(
                ui, picture, raised,
                onTap = { if (picture.mode == PictureRules.Mode.LIVE) nav.live() else vm.picture.setLiveTapped(true) },
                video = vm.picture,
                modifier = Modifier.fillMaxWidth().height(pictureHeight),
            )
            Title(ui, statusTop, nav.settings)
            Sheet(
                ui = ui, raised = raised, onRaise = { raised = it }, vm = vm, nav = nav,
                onContentHeight = { if (!raised) restingContent = it },
                modifier = Modifier.align(Alignment.BottomCenter).fillMaxWidth().height(sheetHeight),
            )
        }
        SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).navigationBarsPadding().padding(bottom = 8.dp))
    }
}

/** The camera's name as the boards title it: the model ("A800S"), its hotspot name below in Settings. */
internal fun homeTitle(name: String): String = if (Regex("^DTT-A800S-[0-9A-F]{4}$").matches(name)) "A800S" else name

@Composable
private fun Title(ui: HomeUi, statusTop: Dp, onSettings: () -> Unit) {
    val fixed = LocalFixedColors.current
    Box(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(start = 20.dp, end = 76.dp, top = statusTop + 10.dp)) {
            Txt(
                homeTitle(ui.cameraName), style = Dt.style(34f, 500, width = 112, lineHeight = 1.1f, tracking = -0.01f), color = Color.White,
                maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.semantics { heading() },
            )
            Row(Modifier.padding(top = 4.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (ui.connection is ConnectionState.Connected && ui.state?.recording?.state == RecordingState.RECORDING) {
                    Box(Modifier.size(9.dp).clip(CircleShape).background(fixed.recording))
                }
                Txt(connectionLine(ui), style = Dt.style(14f, 500), color = Color.White, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
        PictureIconButton(DttIcons.Settings, tr("Settings"), onSettings, Modifier.align(Alignment.TopEnd).padding(end = 12.dp, top = statusTop + 6.dp))
    }
}

private fun connectionLine(ui: HomeUi): String = when (val c = ui.connection) {
    is ConnectionState.Connected -> when (ui.state?.recording?.state) {
        RecordingState.RECORDING -> tr("Recording · connected")
        RecordingState.STOPPED -> tr("Not recording · connected")
        else -> tr("Connected")
    }
    is ConnectionState.Connecting -> tr("Connecting…")
    is ConnectionState.Disconnected -> when {
        c.needsPairing -> tr("Removed from the camera")
        c.wifiOff -> tr("Not connected") + " · " + WifiOffWords.SHORT
        c.joinFailure != null -> tr("Not connected") + " · " + JoinFailureWords.title(c.joinFailure, c.retrying)
        else -> c.lastSeen?.let { tr("Not connected · last seen {0}", Format.time(it)) } ?: tr("Not connected")
    }
    ConnectionState.NotPaired -> tr("Not paired")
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
                if (player.latency() != null) {
                    dtt.a800s.live.LiveDiagnostics.record(
                        dtt.a800s.live.LiveDiagnostics.Session("phone Home", player.latency(), null, dtt.a800s.live.LiveDiagnostics.TEXTURE_VIEW, System.currentTimeMillis()),
                    )
                }
                player.release()
            }
        }
    }
}

private val heroHandler = android.os.Handler(android.os.Looper.getMainLooper())

/** The board crops the 16:9 picture to fill the tall area, centred, 30 % from the top. */
private val PictureAlign = BiasAlignment(0f, -0.4f)

@Composable
private fun Hero(ui: HomeUi, p: PictureController.Picture, raised: Boolean, onTap: () -> Unit, video: PictureController, modifier: Modifier, pills: Boolean = true) {
    val fixed = LocalFixedColors.current
    val connected = ui.connection is ConnectionState.Connected
    val description = when (p.mode) {
        PictureRules.Mode.LIVE -> tr("Front camera, live")
        PictureRules.Mode.STILL -> p.capturedAt?.let { tr("Front camera, still picture from {0}", Format.time(it)) } ?: tr("Front camera, still picture")
        PictureRules.Mode.OFF -> tr("Front camera picture, paused")
    }
    BoxWithConstraints(
        modifier.clipToBounds()
            .clickable(enabled = connected && !raised, onClickLabel = if (p.mode == PictureRules.Mode.LIVE) tr("Full-screen live view") else tr("Watch live"), role = Role.Button, onClick = rememberHaptics().onClick(action = onTap))
            .semantics { contentDescription = description },
    ) {
        if (p.mode == PictureRules.Mode.LIVE && p.video) {
            // The video keeps its 16:9 frame, cropped by this box like the still.
            val h = maxHeight
            val w = maxOf(maxWidth, h * 16f / 9f)
            HeroVideo(video, Modifier.requiredSize(w, maxOf(h, w * 9f / 16f)).align(PictureAlign))
        } else {
            JpegImage(p.front, contentDescription = null, modifier = Modifier.fillMaxSize(), alignment = PictureAlign)
        }
        // Shade behind the title: 170 dp from rgba(8,9,14,.76) to clear (landscape: no title here).
        if (pills) Box(Modifier.fillMaxWidth().height(170.dp).background(Brush.verticalGradient(listOf(fixed.pictureShade, Color.Transparent))))
        AnimatedVisibility(raised, enter = fadeIn(), exit = fadeOut()) { Box(Modifier.fillMaxSize().background(fixed.pictureDim)) }
        if (!raised) {
            Column(
                Modifier.align(Alignment.BottomStart).padding(start = 16.dp, bottom = 44.dp, end = 168.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (pills) PicturePills(ui, p)
            }
            if (p.rearAvailable && p.rear != null) {
                JpegImage(
                    p.rear, contentDescription = tr("Rear camera"),
                    modifier = Modifier.align(Alignment.BottomEnd).padding(end = 16.dp, bottom = 44.dp).width(136.dp).aspectRatio(16f / 9f)
                        .border(2.dp, Color.White, RoundedCornerShape(16.dp)).clip(RoundedCornerShape(16.dp)),
                )
            }
        }
        if (!connected) {
            Column(Modifier.align(Alignment.Center).padding(16.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                if (ui.connection is ConnectionState.Connecting) {
                    CircularWavyProgressIndicator(Modifier.size(40.dp), color = Color.White)
                    Spacer(Modifier.height(8.dp))
                }
            }
        }
    }
}

/** The picture's mode, note and REC pills: over the picture in portrait, beside it in landscape. */
@Composable
private fun PicturePills(ui: HomeUi, p: PictureController.Picture) {
    val fixed = LocalFixedColors.current
    if (ui.connection !is ConnectionState.Connected) return
    when (p.mode) {
        PictureRules.Mode.LIVE -> PicturePill(tr("Live · tap for full screen"), dot = fixed.recording)
        PictureRules.Mode.STILL -> PicturePill(tr("Still · {0} s · tap for live", p.refreshS), icon = BoardIcons.Clock)
        PictureRules.Mode.OFF -> Unit
    }
    p.note?.let { PicturePill(it) }
    // Last-known values are not shown as current while the camera is away.
    if (ui.state?.recording?.state == RecordingState.RECORDING) PicturePill(recLabel(ui), dot = fixed.recording)
}

/**
 * Home on a wide window (A40): the picture on the left at full height, and on the right the
 * title, the picture's pills and the sheet's content, scrolling. Portrait's picture-over-sheet
 * left a 131 dp strip in landscape with the pills over the title. No raised sheet here: the
 * content already scrolls beside the picture, which keeps running (UI-10 stops it only raised).
 */
@Composable
private fun LandscapeHome(ui: HomeUi, picture: PictureController.Picture, vm: HomeViewModel, nav: HomeNav, pictureWidth: Dp, statusTop: Dp) {
    val connected = ui.connection is ConnectionState.Connected
    Row(Modifier.fillMaxSize()) {
        Hero(
            ui, picture, raised = false,
            onTap = { if (picture.mode == PictureRules.Mode.LIVE) nav.live() else vm.picture.setLiveTapped(true) },
            video = vm.picture,
            modifier = Modifier.width(pictureWidth).fillMaxHeight(),
            pills = false,
        )
        Column(
            Modifier.weight(1f).fillMaxHeight().background(MaterialTheme.colorScheme.surface)
                .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.End + WindowInsetsSides.Bottom))
                .verticalScroll(rememberScrollState()),
        ) {
            Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp, top = statusTop + 8.dp), verticalAlignment = Alignment.Top) {
                Column(Modifier.weight(1f)) {
                    Txt(
                        homeTitle(ui.cameraName), style = Dt.style(34f, 500, width = 112, lineHeight = 1.1f, tracking = -0.01f),
                        color = MaterialTheme.colorScheme.onSurface, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.semantics { heading() },
                    )
                    Txt(
                        connectionLine(ui), style = Dt.style(14f, 500), color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.padding(top = 4.dp),
                    )
                }
                IconButton(onClick = nav.settings) { Icon(DttIcons.Settings, contentDescription = tr("Settings"), tint = MaterialTheme.colorScheme.onSurface) }
            }
            Row(
                Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 12.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) { PicturePills(ui, picture) }
            SheetContent(ui, raised = false, onRaise = {}, vm = vm, nav = nav, connected = connected, modifier = Modifier.padding(top = 4.dp), handle = false)
        }
    }
}

/** Home's window rules (A40), kept free of Compose so the JVM tests can check them. */
object HomeLayout {
    /** The sheet content's comfortable width: the three action buttons and the two section tiles. */
    const val PANEL_DP = 360f

    /** Picture beside the content when the window is wider than tall (a phone turned, a tablet). */
    fun landscape(widthDp: Float, heightDp: Float): Boolean = widthDp > heightDp

    /** The picture takes what the content leaves, between 40 % and 60 % of the width. */
    fun pictureWidth(widthDp: Float): Float = (widthDp - PANEL_DP).coerceIn(widthDp * 0.4f, widthDp * 0.6f)
}

/** "REC 4K + 1080p" from the feeds the camera reports; plain "REC" when it reports none. */
private fun recLabel(ui: HomeUi): String {
    val cams = ui.state?.cameras.orEmpty()
    val parts = listOf(CameraSide.FRONT, CameraSide.REAR).mapNotNull { side ->
        cams[side]?.takeIf { it.state == FeedState.OK }?.let { Format.resolution(it.resolution) }
    }
    return if (parts.isEmpty()) tr("REC") else tr("REC {0}", parts.joinToString(" + "))
}

@Composable
private fun Sheet(ui: HomeUi, raised: Boolean, onRaise: (Boolean) -> Unit, vm: HomeViewModel, nav: HomeNav, onContentHeight: (Dp) -> Unit, modifier: Modifier) {
    val connected = ui.connection is ConnectionState.Connected
    val density = LocalDensity.current
    Column(
        modifier.clip(RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp)).background(MaterialTheme.colorScheme.surface)
            .verticalScroll(rememberScrollState()),
    ) {
        SheetContent(ui, raised, onRaise, vm, nav, connected, Modifier.onSizeChanged { onContentHeight(with(density) { it.height.toDp() }) })
        Spacer(Modifier.windowInsetsBottomHeight(WindowInsets.navigationBars))
    }
}

@Composable
private fun SheetContent(ui: HomeUi, raised: Boolean, onRaise: (Boolean) -> Unit, vm: HomeViewModel, nav: HomeNav, connected: Boolean, modifier: Modifier, handle: Boolean = true) {
    val haptics = rememberHaptics()
    // The drag calls this for every step of the finger; the sheet moves, and is felt, once.
    val drag = { up: Boolean -> if (up != raised) { haptics.perform(HapticEvent.Tick); onRaise(up) } }
    run {
        Column(
            Modifier.fillMaxWidth().then(modifier).padding(start = 16.dp, end = 16.dp, bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            // Handle: a 44 dp target that takes 32 dp (board margin −12); tap or drag to raise or
            // lower (raising stops the picture, UI-10). Landscape has none.
            if (handle) Box(
                Modifier.fillMaxWidth().layout { m, c ->
                    val p = m.measure(c.copy(minHeight = 44.dp.roundToPx(), maxHeight = 44.dp.roundToPx()))
                    layout(p.width, p.height - 12.dp.roundToPx()) { p.place(0, 0) }
                }
                    .draggable(rememberDraggableState { d -> if (d < -8) drag(true) else if (d > 8) drag(false) }, Orientation.Vertical)
                    .clickable(onClickLabel = if (raised) tr("Lower the sheet") else tr("Raise the sheet for details"), role = Role.Button) { haptics.perform(HapticEvent.Press); onRaise(!raised) }
                    .semantics { stateDescription = if (raised) tr("Details shown") else tr("Details hidden") },
                contentAlignment = Alignment.Center,
            ) {
                Box(Modifier.size(width = 36.dp, height = 4.dp).clip(RoundedCornerShape(2.dp)).background(MaterialTheme.colorScheme.outline))
            }
            when (ui.connection) {
                ConnectionState.NotPaired -> NotConnected(tr("No camera paired yet."), tr("Pair camera"), nav.pair)
                is ConnectionState.Disconnected -> if (ui.connection.needsPairing) {
                    NotConnected(tr("This phone was removed from the camera. Pair it again to use the camera."), tr("Pair again"), nav.pair)
                } else if (ui.connection.wifiOff) {
                    // A34: joining can't work; the app waits and connects once Wi-Fi is on.
                    val context = LocalContext.current
                    NotConnected(WifiOffWords.detail(ui.connection.hotspotOn), WifiOffWords.ACTION) {
                        context.startActivity(Intent(Settings.Panel.ACTION_WIFI))
                    }
                } else if (ui.connection.joinFailure != null) {
                    // A53: Android's reason the join failed (Android 14+).
                    val f = ui.connection.joinFailure
                    val words = JoinFailureWords.detail(f, ui.connection.retrying)
                    if (ui.connection.wrongPassword) NotConnected(words, tr("Pair again"), nav.pair)
                    else NotConnected(words, tr("Connect"), vm::reconnect)
                } else {
                    NotConnected(tr("The camera isn't in range, or it is off."), tr("Connect"), vm::reconnect)
                }
                else -> Unit
            }
            if (ui.connection != ConnectionState.NotPaired) LocalNetworkPrompt(vm::reconnect)
            if (connected) {
                Actions(ui, vm)
                if (raised) Details(ui, nav.health) else Figures(ui, nav.health)
            }
            ui.update?.let { u ->
                UpdateCard(u.title, u.detail, nav.update, if (u.action == HomeUpdateCard.Action.INSTALL_CAMERA) vm::installCameraUpdate else null)
            }
            Sections(ui, nav)
            if (raised) RecentEvents(ui, vm, nav)
        }
    }
}

@Composable
private fun NotConnected(text: String, action: String, onAction: () -> Unit) {
    Column(Modifier.fillMaxWidth().padding(horizontal = 4.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Txt(text, style = BoardText.body, color = MaterialTheme.colorScheme.onSurface)
        BigButton(action, onAction)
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
        if (denied) tr("DTT Dashcam can't reach the camera without the Nearby devices permission. Allow it in Android's settings for DTT Dashcam.")
        else tr("Android asks before DTT Dashcam may reach the camera over its Wi-Fi."),
        tr("Allow"),
    ) { lan { granted = true; onGranted() } }
}

/** Photo · Lock clip · Mic: one connected row, 56 dp, outer corners 28, inner 8 (Main board). */
@Composable
private fun Actions(ui: HomeUi, vm: HomeViewModel) {
    // Unknown until the camera reports it: the toggle is off-limits rather than guessing.
    val audio = ui.state?.recording?.audio
    val mic = audio == true
    // S9: the mic is a camera setting, so it needs the phone's lock (once per grace window).
    val gate = rememberUserGate()
    val canMark = Feature.MOMENTS in ui.features
    val canAct = Feature.ACTIONS in ui.features
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(2.dp)) {
        GroupButton(tr("Photo"), BoardIcons.Photo, vm::takePhoto, 0, 3, primary = true, enabled = canAct)
        GroupButton(tr("Lock clip"), BoardIcons.Lock, vm::lockClip, 1, 3, enabled = canMark)
        GroupButton(
            when (audio) { true -> tr("Mic on"); false -> tr("Mic off"); null -> tr("Mic") },
            if (audio == false) BoardIcons.MicOff else BoardIcons.Mic,
            { gate.check(if (!mic) tr("Turn the camera's mic on") else tr("Turn the camera's mic off")) { vm.setMic(!mic) } },
            2, 3, enabled = audio != null, checked = mic,
        )
    }
}

private fun usedPercent(ui: HomeUi): Int? = ui.state?.sd?.takeIf { it.totalBytes > 0 }?.let { 100 - (it.freeBytes * 100 / it.totalBytes).toInt() }

/** The resting figure row: Storage, Heat, GPS, Power, with hairlines between (Main board). */
@Composable
private fun Figures(ui: HomeUi, onHealth: () -> Unit) {
    val s = ui.state
    val t = s?.thermal
    val heatLabel = listOfNotNull(if (t?.shownIsChip == true) tr("Chip") else tr("Heat"), t?.stepName?.let(::trOf)).joinToString(" · ")
    val gps = s?.gps
    val power = s?.power
    val cells = listOf(
        Triple(usedPercent(ui)?.let { Format.percent(it) } ?: "–", tr("Storage"), 1f),
        Triple(t?.shownC?.let { Format.degrees(it) } ?: "–", heatLabel, 1f),
        when (gps?.fix) {
            GpsFix.FIX_3D, GpsFix.FIX_2D -> Triple("${gps.satellites}", tr("GPS sats"), 0.75f)
            null, GpsFix.UNKNOWN -> Triple("–", tr("GPS"), 0.75f)
            GpsFix.NONE -> Triple("0", tr("No GPS fix"), 0.75f)
        },
        if (power?.parking == true) Triple(tr("On"), tr("Parking"), 1.2f)
        else Triple(powerSource(power?.source) ?: "–", tr("Power"), 1.2f),
    )
    val line = MaterialTheme.colorScheme.outlineVariant
    Row(Modifier.fillMaxWidth().clickable(onClickLabel = tr("Open device health"), onClick = onHealth).padding(horizontal = 4.dp, vertical = 2.dp)) {
        cells.forEachIndexed { i, (value, label, weight) ->
            // CSS flex: the hairline and 14 dp padding sit outside each column's share.
            if (i > 0) Spacer(Modifier.width(15.dp))
            Column(
                Modifier.weight(weight).drawBehind {
                    if (i > 0) {
                        val x = fromStart(-14.5.dp.toPx())
                        drawLine(line, Offset(x, 0f), Offset(x, size.height), 1.dp.toPx())
                    }
                },
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Txt(value, style = Dt.style(26f, 750, width = 122, lineHeight = 1f), color = MaterialTheme.colorScheme.onSurface, maxLines = 1)
                Txt(label, style = BoardText.figureLabel, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}

private fun powerSource(p: PowerSource?): String? = when (p) {
    PowerSource.ACC -> tr("Car")
    PowerSource.USB -> "USB"
    PowerSource.BATTERY -> tr("Battery")
    else -> null
}

/** Raised sheet: big Storage and Heat readouts, then GPS and power rows (HomeSheet board). */
@Composable
private fun Details(ui: HomeUi, onHealth: () -> Unit) {
    val s = ui.state
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val big = Dt.style(56f, 750, width = 122, lineHeight = 1f, tracking = -0.01f, tabular = true)
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(20.dp)) {
            Column(Modifier.weight(1.3f).clickable(onClickLabel = tr("Open device health"), onClick = onHealth), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                ReadoutLabel(BoardIcons.Storage, tr("Storage"))
                val used = usedPercent(ui)
                Txt(used?.let { Format.percent(it) } ?: "–", style = big, color = MaterialTheme.colorScheme.onSurface)
                if (used != null) {
                    LinearWavyProgressIndicator(
                        progress = { used / 100f },
                        modifier = Modifier.fillMaxWidth().height(14.dp),
                        color = MaterialTheme.colorScheme.primary,
                        trackColor = MaterialTheme.colorScheme.secondaryContainer,
                        stroke = meterStroke(),
                        trackStroke = meterStroke(),
                        gapSize = 4.dp,
                        stopSize = 4.dp,
                        amplitude = { 0.6f },
                        wavelength = 30.dp,
                    )
                }
                s?.sd?.let { sd ->
                    Txt(tr("{0} · {1} free", Format.bytes(sd.totalBytes), Format.bytes(sd.freeBytes)), style = BoardText.rowSub, color = muted)
                }
            }
            Column(Modifier.weight(1f).clickable(onClickLabel = tr("Open device health"), onClick = onHealth), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                val t = s?.thermal
                // The board puts the badge beside the number, where it runs past the screen edge
                // ("Norma"); beside the label it reads whole.
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    ReadoutLabel(BoardIcons.Heat, tr("Heat"))
                    t?.stepName?.let { name ->
                        val label = trOf(name.replaceFirstChar(Char::uppercase))
                        if ((t.step ?: 0) >= 2) Badge(label, LocalFixedColors.current.heatContainer, LocalFixedColors.current.onHeatContainer) else GoodBadge(label)
                    }
                }
                Txt(t?.shownC?.let { Format.degrees(it) } ?: "–", style = big, color = MaterialTheme.colorScheme.onSurface, maxLines = 1)
                val parts = listOfNotNull(t?.socC?.let { tr("chip {0}", Format.degrees(it)) }, t?.batteryC?.let { tr("battery {0}", Format.degrees(it)) })
                if (parts.isNotEmpty()) Txt(parts.joinToString(" · "), style = BoardText.rowSub, color = muted)
            }
        }
        Column(Modifier.fillMaxWidth()) {
            Box(Modifier.fillMaxWidth().height(1.dp).background(MaterialTheme.colorScheme.outlineVariant))
            val gps = s?.gps
            if (gps != null) {
                val fix = when (gps.fix) { GpsFix.FIX_3D -> tr("fix"); GpsFix.FIX_2D -> tr("2D fix"); GpsFix.NONE -> tr("no fix"); GpsFix.UNKNOWN -> null }
                val synced = if (s.device?.timeValid == true) tr("time synced") else null
                DetailRow(BoardIcons.Target, "GPS", listOfNotNull(trn(gps.satellites, "{0} sat", "{0} sats"), fix, synced).joinToString(" · "))
            }
            s?.power?.let { p ->
                val value = listOfNotNull(
                    powerSource(p.source),
                    if (p.parking) tr("parking mode on") else null,
                    p.supplyMv?.let { String.format(I18n.locale, "%.1f V", it / 1000.0) },
                ).joinToString(" · ")
                if (value.isNotEmpty()) DetailRow(BoardIcons.Parking, if (p.parking) tr("Parking") else tr("Power"), value)
            }
        }
    }
}

/** The board's wave meter: 4 dp round strokes. */
@Composable
internal fun meterStroke(): Stroke = with(LocalDensity.current) { Stroke(width = 4.dp.toPx(), cap = StrokeCap.Round) }

@Composable
private fun ReadoutLabel(icon: ImageVector, text: String) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Icon(icon, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(16.dp))
        Txt(text, style = Dt.style(13f), color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun DetailRow(icon: ImageVector, label: String, value: String) {
    Row(Modifier.fillMaxWidth().height(40.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Icon(icon, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(18.dp))
        Txt(label, style = Dt.style(14f, 600), color = MaterialTheme.colorScheme.onSurface)
        Spacer(Modifier.weight(1f))
        Txt(value, style = Dt.style(14f), color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

/**
 * The accent card (tertiary container, 24 dp corners): "DTT Dashcam 0.3.0 is ready", what happens next,
 * and "Install now" when the camera's update waits for the user's tap.
 */
@Composable
private fun UpdateCard(title: String, detail: String, onClick: () -> Unit, install: (() -> Unit)?) {
    val s = MaterialTheme.colorScheme
    Row(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(24.dp)).background(s.tertiaryContainer)
            .clickable(onClickLabel = tr("Open update"), role = Role.Button, onClick = onClick)
            .heightIn(min = 60.dp)
            .padding(horizontal = 14.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(BoardIcons.PhoneUpdate, contentDescription = null, tint = s.onTertiaryContainer, modifier = Modifier.size(26.dp))
        Column(Modifier.weight(1f)) {
            Txt(title, style = Dt.style(14.5f, 600), color = s.onTertiaryContainer, maxLines = 2, overflow = TextOverflow.Ellipsis)
            Txt(detail, style = BoardText.rowSub, color = s.onTertiaryContainer, maxLines = if (install != null) 3 else 1, overflow = TextOverflow.Ellipsis)
        }
        if (install != null) {
            androidx.compose.material3.FilledTonalButton(onClick = rememberHaptics().onClick(action = install), modifier = Modifier.heightIn(min = 48.dp)) { Txt(tr("Install now"), style = Dt.style(14f, 600)) }
        } else {
            Icon(BoardIcons.ChevronRight, contentDescription = null, tint = s.onTertiaryContainer, modifier = Modifier.size(20.dp))
        }
    }
}

/** Library and Trips: two touching 76 dp tiles with blob icons (Main board). */
@Composable
private fun Sections(ui: HomeUi, nav: HomeNav) {
    val perf = Feature.PERFORMANCE in ui.features
    val guides = ui.guidance && Feature.NAV in ui.features
    // The second row: Performance, Navigation, both or neither.
    val more = perf || guides
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(2.dp)) {
            SectionTile(tr("Library"), tr("Clips by trip"), BoardIcons.Clips, BlobShapes.Cookie, RoundedCornerShape(topStart = 28.dp, bottomStart = if (more) 8.dp else 28.dp, topEnd = 8.dp, bottomEnd = 8.dp), { nav.library(null) })
            SectionTile(
                tr("Trips"), ui.weekDistanceM?.let { tr("{0} this week", Format.kmWhole(it)) } ?: tr("From the GPS logs"), BoardIcons.Route, BlobShapes.Clover,
                RoundedCornerShape(topStart = 8.dp, bottomStart = 8.dp, topEnd = if (more) 8.dp else 28.dp, bottomEnd = if (more) 8.dp else 28.dp), nav.trips,
            )
        }
        if (more) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(2.dp)) {
                if (perf) {
                    SectionTile(
                        tr("Performance"), tr("Acceleration, braking, laps"), BoardIcons.Gauge, BlobShapes.Burst,
                        RoundedCornerShape(topStart = 8.dp, bottomStart = 28.dp, topEnd = 8.dp, bottomEnd = if (guides) 8.dp else 28.dp), nav.performance,
                    )
                }
                if (guides) {
                    SectionTile(
                        tr("Navigation"), tr("Turn-by-turn on offline maps"), BoardIcons.Navigate, BlobShapes.Sunny,
                        RoundedCornerShape(topStart = 8.dp, bottomStart = if (perf) 8.dp else 28.dp, topEnd = 8.dp, bottomEnd = 28.dp), nav.navigate,
                    )
                }
            }
        }
    }
}

@Composable
private fun androidx.compose.foundation.layout.RowScope.SectionTile(title: String, sub: String, icon: ImageVector, blob: androidx.compose.ui.graphics.Shape, shape: RoundedCornerShape, onClick: () -> Unit) {
    Row(
        Modifier.weight(1f).height(76.dp).clip(shape).background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .clickable(role = Role.Button, onClick = onClick).padding(horizontal = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        BlobIcon(icon, blob)
        Column(Modifier.weight(1f)) {
            Txt(title, style = BoardText.tileTitle, color = MaterialTheme.colorScheme.onSurface, maxLines = 1)
            Txt(sub, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
    }
}

/** Recent events: camera thumbnails in a row, 160 dp high (HomeSheet board), then a stub to Library. */
@Composable
private fun RecentEvents(ui: HomeUi, vm: HomeViewModel, nav: HomeNav) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Txt(
            tr("Recent events"), style = BoardText.section, color = MaterialTheme.colorScheme.primary,
            modifier = Modifier.padding(start = 4.dp, end = 4.dp, top = 6.dp).semantics { heading() },
        )
        if (ui.recentEvents.isEmpty()) {
            Txt(tr("No events."), BoardText.body, Modifier.padding(horizontal = 4.dp), color = MaterialTheme.colorScheme.onSurfaceVariant)
        } else {
            LazyRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                items(ui.recentEvents.take(2).withIndex().toList(), key = { it.value.id }) { (i, c) ->
                    EventThumb(c, if (i == 0) 200.dp else 116.dp, rememberThumb(vm.thumbs, c)) { nav.viewer(c.id) }
                }
                item(key = "more") {
                    val next = ui.recentEvents.getOrNull(2)
                    val thumb = rememberThumb(vm.thumbs, next)
                    Box(
                        Modifier.width(48.dp).height(160.dp).clip(RoundedCornerShape(24.dp)).background(MaterialTheme.colorScheme.surfaceContainerHigh)
                            .clickable(onClickLabel = tr("All events in Library"), role = Role.Button) { nav.library(ClipCategory.EVENT) }
                            .semantics { contentDescription = tr("All events in Library") },
                        contentAlignment = Alignment.Center,
                    ) {
                        if (thumb != null) Image(thumb, contentDescription = null, modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
                        else Icon(BoardIcons.ChevronRight, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            }
        }
    }
}

@Composable
private fun EventThumb(c: Clip, width: Dp, thumb: ImageBitmap?, onClick: () -> Unit) {
    val fixed = LocalFixedColors.current
    val locked = c.category != ClipCategory.PARKING && (c.type == "MK" || c.reason == "marked")
    val kind = when {
        c.category == ClipCategory.PARKING -> tr("Parked")
        locked -> tr("Locked")
        else -> tr("Event")
    }
    val stamp = listOfNotNull(Format.dayTime(c.localTime, LocalDate.now()), c.gPeak?.let { Format.g(it) }).joinToString(" · ")
    Box(
        Modifier.width(width).height(160.dp).clip(RoundedCornerShape(24.dp)).background(Color.Black)
            .clickable(onClickLabel = tr("Open clip"), role = Role.Button, onClick = onClick)
            .semantics { contentDescription = "${clipLabel(c)}, $stamp" },
    ) {
        if (thumb != null) Image(thumb, contentDescription = null, modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
        Row(
            Modifier.align(Alignment.TopStart).padding(10.dp).clip(RoundedCornerShape(8.dp)).background(fixed.scrim).padding(start = 5.dp, end = 7.dp, top = 2.dp, bottom = 2.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Icon(if (locked) BoardIcons.Lock else BoardIcons.Bolt, contentDescription = null, tint = fixed.eventIcon, modifier = Modifier.size(14.dp))
            Txt(kind, style = Dt.style(11f, 700), color = fixed.onScrim)
        }
        Txt(
            stamp, style = Dt.style(11f, 700), color = fixed.onScrim, maxLines = 1, overflow = TextOverflow.Ellipsis,
            modifier = Modifier.align(Alignment.BottomStart).padding(10.dp).clip(RoundedCornerShape(8.dp)).background(fixed.scrim).padding(horizontal = 7.dp, vertical = 2.dp),
        )
    }
}
