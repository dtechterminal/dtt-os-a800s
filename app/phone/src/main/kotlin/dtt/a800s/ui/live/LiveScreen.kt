package dtt.a800s.ui.live

import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.haptics.HapticEvent
import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ActivityInfo
import android.os.Handler
import android.os.Looper
import androidx.compose.foundation.clickable
import androidx.compose.foundation.AndroidEmbeddedExternalSurface
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.HorizontalFloatingToolbar
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconToggleButton
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraSide
import dtt.a800s.live.LivePlayer
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.JpegImage
import dtt.a800s.ui.common.PicturePill
import dtt.a800s.ui.common.rememberUserGate

/**
 * Live board. Portrait: the streaming camera full width at the top, the other camera's still full
 * width below it (tap to swap), the toolbar under them. Landscape: the stream fills the screen with
 * the system bars hidden. The full-screen button turns the screen to landscape (and back) even with
 * auto-rotate off (sensor landscape / portrait, for this screen only); leaving Live gives the
 * orientation back to the phone.
 */
@Composable
fun LiveScreen(vm: LiveViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    LifecycleStartEffect(vm) {
        vm.setForeground(true)
        onStopOrDispose { vm.setForeground(false) }
    }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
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
    Surface(color = Color.Black, modifier = Modifier.fillMaxSize()) {
        BoxWithConstraints(Modifier.fillMaxSize()) {
            val landscape = maxWidth > maxHeight
            ImmersiveWhile(landscape)
            val toolbar: @Composable () -> Unit = {
                HorizontalFloatingToolbar(expanded = true) {
                    val canSwap = !ui.rearAbsent || ui.main == CameraSide.REAR
                    IconButton(onClick = { haptics.perform(HapticEvent.Tick); vm.swap() }, enabled = canSwap) {
                        Icon(DttIcons.Swap, contentDescription = if (canSwap) "Swap cameras" else "Swap cameras (no rear camera connected)")
                    }
                    IconButton(onClick = { haptics.perform(HapticEvent.Press); vm.takePhoto() }) { Icon(DttIcons.Photo, contentDescription = "Photo") }
                    IconButton(onClick = { haptics.perform(HapticEvent.Press); vm.lockClip() }) { Icon(DttIcons.Lock, contentDescription = "Lock clip") }
                    IconToggleButton(checked = ui.mic, onCheckedChange = {
                        haptics.perform(if (it) HapticEvent.ToggleOn else HapticEvent.ToggleOff)
                        gate.check(if (it) "Turn the camera's mic on" else "Turn the camera's mic off") { vm.setMic(it) }
                    }) {
                        Icon(if (ui.mic) DttIcons.Mic else DttIcons.MicOff, contentDescription = if (ui.mic) "Mic on" else "Mic off")
                    }
                    IconButton(onClick = {
                        haptics.perform(HapticEvent.Press)
                        orientation = if (landscape) ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT else ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                    }) {
                        Icon(
                            if (landscape) DttIcons.ExitFullScreen else DttIcons.FullScreen,
                            contentDescription = if (landscape) "Leave full screen" else "Full screen, landscape",
                        )
                    }
                }
            }
            val mainDescription = "$mainName camera, " + if (ui.streaming) "live" else "not streaming"
            if (landscape) {
                Box(Modifier.fillMaxSize()) {
                    MainPicture(vm, ui, mainDescription, landscape = true)
                    TopBar(onBack, if (ui.streaming) "LIVE · $mainName" else mainName, Modifier.safeDrawingPadding())
                    if (ui.pipFrame != null) {
                        JpegImage(
                            ui.pipFrame, contentDescription = "$pipName camera, still picture. Tap to swap.",
                            modifier = Modifier.align(Alignment.TopEnd).safeDrawingPadding().padding(12.dp).width(176.dp).aspectRatio(16f / 9f)
                                .clip(RoundedCornerShape(12.dp)).clickable(onClickLabel = "Swap cameras", role = Role.Button, onClick = vm::swap),
                        )
                    }
                    ui.note?.let { PicturePill(it, Modifier.align(Alignment.Center).padding(24.dp)) }
                    Box(Modifier.align(Alignment.BottomCenter).safeDrawingPadding().padding(bottom = 12.dp)) { toolbar() }
                    SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).safeDrawingPadding().padding(bottom = 88.dp))
                }
            } else {
                Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
                    TopBar(onBack, if (ui.streaming) "LIVE · $mainName" else mainName)
                    Box(Modifier.fillMaxWidth().aspectRatio(16f / 9f)) {
                        MainPicture(vm, ui, mainDescription, landscape = false)
                        ui.note?.let { PicturePill(it, Modifier.align(Alignment.Center).padding(24.dp)) }
                    }
                    if (ui.pipFrame != null) {
                        Spacer(Modifier.height(4.dp))
                        Box(
                            Modifier.fillMaxWidth().aspectRatio(16f / 9f)
                                .clickable(onClickLabel = "Swap cameras", role = Role.Button, onClick = vm::swap),
                        ) {
                            JpegImage(ui.pipFrame, contentDescription = "$pipName camera, still picture. Tap to swap.", modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
                            PicturePill("$pipName · still · tap to swap", Modifier.align(Alignment.BottomStart).padding(12.dp))
                        }
                    }
                    Spacer(Modifier.weight(1f))
                    SnackbarHost(snackbar, Modifier.align(Alignment.CenterHorizontally))
                    Box(Modifier.fillMaxWidth().padding(bottom = 16.dp), contentAlignment = Alignment.Center) { toolbar() }
                }
            }
        }
    }
}

/** The streaming camera: a [LivePlayer] on an embedded surface (camera video, or the simulated camera's frames). */
@Composable
private fun BoxScope.MainPicture(vm: LiveViewModel, ui: LiveUi, description: String, landscape: Boolean) {
    val video = ui.video
    val ratio = if (video != null && video.width > 0 && video.height > 0) video.width.toFloat() / video.height else 16f / 9f
    LiveSurface(
        vm,
        Modifier.align(Alignment.Center).aspectRatio(ratio, matchHeightConstraintsFirst = landscape)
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
                player.release()
            }
        }
    }
}

private val mainHandler = Handler(Looper.getMainLooper())

@Composable
private fun TopBar(onBack: () -> Unit, label: String, modifier: Modifier = Modifier) {
    Row(modifier.padding(4.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        IconButton(onClick = onBack) { Icon(DttIcons.Back, contentDescription = "Back", tint = Color.White) }
        PicturePill(label)
    }
}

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
