package dtt.a800s.ui.live

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ActivityInfo
import android.os.Handler
import android.os.Looper
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.foundation.AndroidEmbeddedExternalSurface
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBars
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.RecordingState
import dtt.a800s.diag.LiveMemoryGuard
import dtt.a800s.live.LiveDiagnostics
import dtt.a800s.live.LivePlayer
import dtt.a800s.live.PhoneLiveMode
import dtt.a800s.live.windowPresented
import androidx.lifecycle.repeatOnLifecycle
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.JpegImage
import dtt.a800s.ui.common.PictureIconButton
import dtt.a800s.ui.common.OfflinePictureNote
import dtt.a800s.ui.common.PicturePill
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.DttTheme
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt
import kotlin.math.roundToInt
import kotlinx.coroutines.delay
import java.time.LocalDateTime
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.abs

/**
 * Live board: the streaming camera over a black screen with the board's shades, close button and
 * pills on top, speed, time and position at the bottom left, the other camera's still as a
 * picture-in-picture (drag to move, tap to swap) and the round control bar with the record button.
 *
 * Kept from after Draft 3 (the S23 run): the whole 16:9 picture shows in portrait rather than a
 * crop of it, and the full-screen button turns the screen to landscape (and back) even with
 * auto-rotate off; leaving Live gives the orientation back to the phone.
 */
@Composable
fun LiveScreen(vm: LiveViewModel, onBack: () -> Unit) {
    // Live is always on black: the dark scheme, whatever the app theme.
    DttTheme(dark = true) { LiveContent(vm, onBack) }
}

@Composable
private fun LiveContent(vm: LiveViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    LifecycleStartEffect(vm) {
        vm.setForeground(true)
        onStopOrDispose { vm.setForeground(false) }
    }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
    LivePlatformEffects(vm, ui)
    val mainName = if (ui.main == CameraSide.FRONT) "Front" else "Rear"
    val pipName = if (ui.main == CameraSide.FRONT) "Rear" else "Front"

    // The full-screen button's choice; unspecified (follow the phone) until it is used.
    var orientation by rememberSaveable { mutableIntStateOf(ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED) }
    val activity = LocalContext.current.findActivity()
    DisposableEffect(activity, orientation) {
        activity?.requestedOrientation = orientation
        onDispose {
            // Rotation recreates the activity; only give orientation back when Live really closes.
            if (activity != null && !activity.isChangingConfigurations) activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        }
    }

    val haptics = rememberHaptics()
    val gate = rememberUserGate()
    val fixed = LocalFixedColors.current
    Surface(color = Color.Black, modifier = Modifier.fillMaxSize()) {
        BoxWithConstraints(Modifier.fillMaxSize()) {
            val landscape = maxWidth > maxHeight
            val mainDescription = "$mainName camera, " + if (ui.streaming) "live" else "not streaming"
            // One call site for the video in and out of picture-in-picture, so its surface and
            // decoder survive the switch; PiP shows nothing else but a line when it isn't live.
            MainPicture(vm, ui, mainDescription, landscape)
            if (ui.inPip) {
                PipLine(ui)
                return@BoxWithConstraints
            }
            ImmersiveWhile(landscape)
            val bars = if (landscape) WindowInsets.safeDrawing else WindowInsets.systemBars
            val density = LocalDensity.current
            val top = with(density) { bars.getTop(this).toDp() }
            val bottomInset = with(density) { bars.getBottom(this).toDp() }
            val toolbarBottom = maxOf(24.dp, bottomInset + 8.dp)

            // The board's shades: behind the top row and behind the readout and controls.
            Box(Modifier.fillMaxWidth().height(top + 162.dp).background(Brush.verticalGradient(listOf(fixed.pictureShade, Color.Transparent))))
            Box(
                Modifier.align(Alignment.BottomCenter).fillMaxWidth().height(if (landscape) 220.dp else 440.dp)
                    .background(Brush.verticalGradient(listOf(Color.Transparent, Color(0xE008090E)))),
            )

            Row(
                Modifier.fillMaxWidth().windowInsetsPadding(bars.only(WindowInsetsSides.Horizontal)).padding(start = 12.dp, end = 12.dp, top = top + 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                PictureIconButton(BoardIcons.ChevronDown, "Close the live view", onBack)
                if (ui.streaming) PicturePill("LIVE", dot = fixed.recording)
                PicturePill(mainName)
                Spacer(Modifier.weight(1f))
                if (ui.recording == RecordingState.STOPPED) Badge("Not recording", fixed.heatContainer, fixed.onHeatContainer, style = Dt.style(12.5f, 700))
                PictureIconButton(
                    if (landscape) DttIcons.ExitFullScreen else DttIcons.FullScreen,
                    if (landscape) "Leave full screen" else "Full screen, landscape",
                    {
                        haptics.perform(HapticEvent.Press)
                        orientation = if (landscape) ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT else ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                    },
                    iconSize = 20.dp,
                )
            }

            val offline = ui.offline
            if (offline != null) OfflinePictureNote(offline, Modifier.align(Alignment.Center).padding(24.dp))
            else if (ui.connecting) PicturePill("Connecting to the camera…", Modifier.align(Alignment.Center).padding(24.dp))
            else if (ui.phoneHeat == PhoneLiveMode.PAUSED) PhoneHotPaused(Modifier.align(Alignment.Center).padding(24.dp)) { haptics.perform(HapticEvent.Press); vm.resumeAfterHeat() }
            else ui.note?.let { PicturePill(it, Modifier.align(Alignment.Center).padding(24.dp)) }
            if (ui.phoneHeat == PhoneLiveMode.REDUCED && offline == null) {
                PicturePill(PHONE_HOT_REDUCED, Modifier.align(Alignment.TopCenter).padding(top = top + 64.dp))
            }

            Readout(ui, Modifier.align(Alignment.BottomStart).windowInsetsPadding(bars.only(WindowInsetsSides.Start)).padding(start = 20.dp, bottom = toolbarBottom + 98.dp))

            ui.pipFrame?.let { pip ->
                Pip(
                    pip, "$pipName camera, still picture. Drag to move, tap to swap.",
                    areaWidth = maxWidth, areaHeight = maxHeight, top = top, bottom = toolbarBottom,
                    onSwap = { haptics.perform(HapticEvent.Tick); vm.swap() },
                )
            }

            SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).padding(bottom = toolbarBottom + 84.dp))
            Controls(
                ui,
                Modifier.align(Alignment.BottomCenter).padding(bottom = toolbarBottom),
                onSwap = { haptics.perform(HapticEvent.Tick); vm.swap() },
                onPhoto = { haptics.perform(HapticEvent.Press); vm.takePhoto() },
                onRecord = { on ->
                    haptics.perform(HapticEvent.Press)
                    if (on) vm.setRecording(true) else gate.check("Stop recording") { vm.setRecording(false) }
                },
                onLock = { haptics.perform(HapticEvent.Press); vm.lockClip() },
                onMic = { on ->
                    haptics.perform(if (on) HapticEvent.ToggleOn else HapticEvent.ToggleOff)
                    gate.check(if (on) "Turn the camera's mic on" else "Turn the camera's mic off") { vm.setMic(on) }
                },
            )
        }
    }
}

private const val PHONE_HOT_REDUCED = "Phone is hot · live view reduced"

/**
 * What the platform tells the Live screen: picture-in-picture (Android 12+ auto-enter, actions by
 * version, [PipHost]), the phone's heat comes through the view model, whether the window is
 * covered (Android 15+, [windowPresented]) and the live view's memory budget (Android 17 QPR2,
 * [LiveMemoryGuard]). Each is a no-op where the phone's Android lacks it.
 */
@Composable
private fun LivePlatformEffects(vm: LiveViewModel, ui: LiveUi) {
    val pip = LocalPipHost.current
    val context = LocalContext.current
    val activity = context.findActivity()
    val inPip by (pip?.inPip ?: remember { kotlinx.coroutines.flow.MutableStateFlow(false) }).collectAsStateWithLifecycle()
    LaunchedEffect(inPip) { vm.setPip(inPip) }
    val video = ui.video
    val canSwitch = !ui.rearAbsent || ui.main == CameraSide.REAR
    LaunchedEffect(pip, video?.width, video?.height, ui.canLock, canSwitch) {
        pip?.setLive(PipLive(video?.width ?: 16, video?.height ?: 9, ui.canLock, canSwitch), onLock = vm::lockClip, onSwitch = vm::swap)
    }
    DisposableEffect(pip) { onDispose { pip?.setLive(null) } }

    val lifecycle = androidx.lifecycle.compose.LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(activity, lifecycle) {
        if (activity == null) return@LaunchedEffect
        try {
            lifecycle.repeatOnLifecycle(androidx.lifecycle.Lifecycle.State.STARTED) {
                windowPresented(activity).collect(vm::setPresented)
            }
        } finally {
            vm.setPresented(true)
        }
    }

    val guard = remember(context) { LiveMemoryGuard(context.applicationContext, vm::trimMemory) }
    DisposableEffect(guard, video?.width, video?.height) {
        if (video != null) guard.start(video.width, video.height)
        onDispose { guard.stop() }
    }
}

/** Picture-in-picture: a line over the video when it isn't plainly live. */
@Composable
private fun BoxScope.PipLine(ui: LiveUi) {
    val line = when {
        ui.offline != null || ui.connecting -> "Not connected"
        ui.phoneHeat == PhoneLiveMode.PAUSED -> "Phone is too hot"
        ui.phoneHeat == PhoneLiveMode.REDUCED -> "Phone is hot"
        else -> ui.note
    }
    line?.let { PicturePill(it, Modifier.align(Alignment.BottomCenter).padding(6.dp)) }
}

/** Live view paused for the phone's heat: the reason and a tap to resume (reduced). */
@Composable
private fun PhoneHotPaused(modifier: Modifier, onResume: () -> Unit) {
    Column(modifier, horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(10.dp)) {
        PicturePill("Phone is too hot · live view paused. The camera keeps recording.")
        Box(
            Modifier.clip(CircleShape).background(MaterialTheme.colorScheme.secondaryContainer)
                .clickable(role = Role.Button, onClick = onResume).padding(horizontal = 18.dp, vertical = 10.dp),
        ) {
            Txt("Tap to resume", style = Dt.style(14f, 600), color = MaterialTheme.colorScheme.onSecondaryContainer)
        }
    }
}

/** Speed (only with a GPS fix), the time and the position, as on the board; nothing made up. */
@Composable
private fun Readout(ui: LiveUi, modifier: Modifier) {
    val locale = LocalConfiguration.current.locales[0]
    val time = remember(locale) { DateTimeFormatter.ofPattern("d MMM HH:mm:ss", locale) }
    val now by produceState(LocalDateTime.now()) {
        while (true) {
            value = LocalDateTime.now()
            delay(1_000L - System.currentTimeMillis() % 1_000L)
        }
    }
    val sub = Dt.style(13f, tabular = true)
    val subColor = MaterialTheme.colorScheme.onSurface
    Column(modifier, verticalArrangement = Arrangement.spacedBy(3.dp)) {
        if (ui.speedKmh != null) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Txt("${ui.speedKmh}", style = Dt.style(96f, 800, width = 125, lineHeight = 0.86f, tracking = -0.02f, tabular = true), color = Color.White, modifier = Modifier.alignByBaseline())
                Txt("km/h", style = Dt.style(18f, 600), color = Color.White, modifier = Modifier.alignByBaseline())
            }
        }
        Txt(now.format(time), style = sub, color = subColor, modifier = Modifier.padding(top = if (ui.speedKmh != null) 8.dp else 0.dp))
        if (ui.lat != null && ui.lon != null) Txt(position(ui.lat, ui.lon, locale), style = sub, color = subColor)
    }
}

private fun position(lat: Double, lon: Double, locale: Locale): String =
    String.format(locale, "%.4f %s, %.4f %s", abs(lat), if (lat >= 0) "N" else "S", abs(lon), if (lon >= 0) "E" else "W")

/** The other camera's still: 168 x 95 with a white outline, bottom right; drag to move, tap to swap. */
@Composable
private fun Pip(jpeg: ByteArray, description: String, areaWidth: Dp, areaHeight: Dp, top: Dp, bottom: Dp, onSwap: () -> Unit) {
    val w = 168.dp
    val h = 95.dp
    val minX = 8.dp
    val maxX = (areaWidth - w - 8.dp).coerceAtLeast(minX)
    val minY = top + 68.dp
    val maxY = (areaHeight - h - bottom - 84.dp).coerceAtLeast(minY)
    var pos by remember { mutableStateOf<DpOffset?>(null) }
    val p = pos ?: DpOffset(areaWidth - w - 16.dp, areaHeight - h - bottom - 98.dp)
    val at = DpOffset(p.x.coerceIn(minX, maxX), p.y.coerceIn(minY, maxY))
    val density = LocalDensity.current
    Box(
        Modifier.offset(at.x, at.y).size(w, h)
            .border(2.dp, Color.White, RoundedCornerShape(18.dp)).padding(2.dp).clip(RoundedCornerShape(16.dp))
            .pointerInput(maxX, maxY) {
                detectDragGestures { change, drag ->
                    change.consume()
                    val cur = pos ?: at
                    with(density) { pos = DpOffset((cur.x + drag.x.toDp()).coerceIn(minX, maxX), (cur.y + drag.y.toDp()).coerceIn(minY, maxY)) }
                }
            }
            .clickable(onClickLabel = "Swap cameras", role = Role.Button, onClick = onSwap),
    ) {
        JpegImage(jpeg, contentDescription = description, modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
    }
}

/** The board's control bar: swap, photo, record, lock, mic on a round surfaceContainerHigh bar. */
@Composable
private fun Controls(
    ui: LiveUi, modifier: Modifier, onSwap: () -> Unit, onPhoto: () -> Unit, onRecord: (Boolean) -> Unit, onLock: () -> Unit, onMic: (Boolean) -> Unit,
) {
    val s = MaterialTheme.colorScheme
    val fixed = LocalFixedColors.current
    Row(
        modifier.clip(CircleShape).background(s.surfaceContainerHigh).padding(6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        val canSwap = !ui.rearAbsent || ui.main == CameraSide.REAR
        BarButton(BoardIcons.Swap, if (canSwap) "Swap front and rear" else "Swap cameras (no rear camera connected)", onSwap, enabled = canSwap)
        BarButton(BoardIcons.Photo, "Take photo", onPhoto)
        val known = ui.recording != null && ui.recording != RecordingState.UNKNOWN
        val rec = ui.recording == RecordingState.RECORDING || ui.recording == RecordingState.STARTING
        val corner by animateDpAsState(if (rec) 18.dp else 30.dp, MaterialTheme.motionScheme.fastSpatialSpec(), label = "record")
        Box(
            Modifier.padding(horizontal = 4.dp).size(60.dp).clip(RoundedCornerShape(corner))
                .background(if (rec) fixed.recording else Color(0xFFFFDAD6))
                .clickable(enabled = known, role = Role.Button, onClickLabel = null) { onRecord(!rec) }
                .semantics { contentDescription = if (rec) "Stop recording" else "Start recording" },
            contentAlignment = Alignment.Center,
        ) {
            Icon(if (rec) BoardIcons.Stop else BoardIcons.Record, contentDescription = null, tint = if (rec) fixed.onRecording else Color(0xFF410002), modifier = Modifier.size(30.dp))
        }
        BarButton(BoardIcons.Lock, "Lock this clip", onLock)
        BarButton(
            if (ui.mic) BoardIcons.Mic else BoardIcons.MicOff, if (ui.mic) "Microphone on" else "Microphone off", { onMic(!ui.mic) },
            background = if (ui.mic) s.secondaryContainer else Color.Transparent,
        )
    }
}

@Composable
private fun BarButton(icon: ImageVector, description: String, onClick: () -> Unit, enabled: Boolean = true, background: Color = Color.Transparent) {
    val c = MaterialTheme.colorScheme.onSurface
    Box(
        Modifier.size(48.dp).clip(CircleShape).background(background)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .semantics { contentDescription = description },
        contentAlignment = Alignment.Center,
    ) { Icon(icon, contentDescription = null, tint = if (enabled) c else c.copy(alpha = 0.38f), modifier = Modifier.size(22.dp)) }
}

/** The streaming camera: a [LivePlayer] on an embedded surface (camera video, or the simulated camera's frames). */
@Composable
private fun BoxScope.MainPicture(vm: LiveViewModel, ui: LiveUi, description: String, landscape: Boolean) {
    val video = ui.video
    val ratio = if (video != null && video.width > 0 && video.height > 0) video.width.toFloat() / video.height else 16f / 9f
    val pip = LocalPipHost.current
    LiveSurface(
        vm,
        Modifier.align(Alignment.Center).aspectRatio(ratio, matchHeightConstraintsFirst = landscape)
            .onGloballyPositioned { c ->
                val b = c.boundsInWindow()
                pip?.setSourceRect(android.graphics.Rect(b.left.roundToInt(), b.top.roundToInt(), b.right.roundToInt(), b.bottom.roundToInt()))
            }
            .semantics { contentDescription = description },
    )
}

/**
 * A [LivePlayer] on an embedded surface (TextureView-backed) while the surface exists. Embedded,
 * not a SurfaceView, because a SurfaceView is a separate window layer: it cannot follow the
 * predictive-back scale, rounded corners and fade, so the video lagged and stayed square while the
 * rest of the screen moved. The cost is one GPU copy per frame of the low-resolution live stream.
 * Rotation and leaving the screen destroy the surface: the player goes, and a new one picks the
 * stream up at the next key frame.
 */
@Composable
private fun LiveSurface(vm: LiveViewModel, modifier: Modifier) {
    AndroidEmbeddedExternalSurface(modifier) {
        onSurface { surface, width, height ->
            val player = LivePlayer(object : LivePlayer.Listener {
                override fun onError(message: String) { mainHandler.post { vm.videoFailed(message) } }
            })
            vm.attachVideo(player)
            player.setSurface(surface, width, height)
            surface.onChanged { w, h -> player.setSurface(this, w, h) }
            surface.onDestroyed {
                vm.attachVideo(null)
                // SurfaceView's jank listener (Android 17 QPR2) can't see an embedded surface.
                LiveDiagnostics.record(LiveDiagnostics.Session("phone Live", player.latency(), null, LiveDiagnostics.TEXTURE_VIEW, System.currentTimeMillis()))
                player.release()
            }
        }
    }
}

private val mainHandler = Handler(Looper.getMainLooper())

/** Hides the status and navigation bars while [on] (landscape video); a swipe shows them briefly. */
@Composable
private fun ImmersiveWhile(on: Boolean) {
    val view = LocalView.current
    val activity = LocalContext.current.findActivity() ?: return
    DisposableEffect(on) {
        val controller = WindowCompat.getInsetsController(activity.window, view)
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        if (on) controller.hide(WindowInsetsCompat.Type.systemBars()) else controller.show(WindowInsetsCompat.Type.systemBars())
        onDispose { controller.show(WindowInsetsCompat.Type.systemBars()) }
    }
}

private tailrec fun Context.findActivity(): Activity? = when (this) {
    is Activity -> this
    is ContextWrapper -> baseContext.findActivity()
    else -> null
}
