package dtt.a800s.ui.live

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraSide
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.JpegImage
import dtt.a800s.ui.common.PicturePill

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

    Surface(color = Color.Black, modifier = Modifier.fillMaxSize()) {
        Box(Modifier.fillMaxSize()) {
            JpegImage(
                ui.mainFrame, contentDescription = "$mainName camera, " + if (ui.streaming) "live" else "not streaming",
                modifier = Modifier.fillMaxSize(), contentScale = ContentScale.Fit,
            )
            Row(Modifier.statusBarsPadding().padding(4.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = onBack) { Icon(DttIcons.Back, contentDescription = "Back", tint = Color.White) }
                if (ui.streaming) PicturePill("LIVE · $mainName") else PicturePill(mainName)
            }
            if (ui.pipFrame != null) {
                JpegImage(
                    ui.pipFrame, contentDescription = "$pipName camera, still picture. Tap to swap.",
                    modifier = Modifier.align(Alignment.TopEnd).statusBarsPadding().padding(12.dp).width(136.dp).aspectRatio(16f / 9f)
                        .clip(RoundedCornerShape(12.dp)).clickable(onClickLabel = "Swap cameras", role = Role.Button, onClick = vm::swap),
                )
            }
            ui.note?.let { PicturePill(it, Modifier.align(Alignment.Center).padding(24.dp)) }
            Box(Modifier.align(Alignment.BottomCenter).fillMaxWidth().navigationBarsPadding().padding(bottom = 16.dp), contentAlignment = Alignment.Center) {
                // Floating toolbar (stable in Material 3 1.5).
                HorizontalFloatingToolbar(expanded = true) {
                    IconButton(onClick = vm::swap) { Icon(DttIcons.Swap, contentDescription = "Swap cameras") }
                    IconButton(onClick = vm::takePhoto) { Icon(DttIcons.Photo, contentDescription = "Photo") }
                    IconButton(onClick = vm::lockClip) { Icon(DttIcons.Lock, contentDescription = "Lock clip") }
                    IconToggleButton(checked = ui.mic, onCheckedChange = vm::setMic) {
                        Icon(if (ui.mic) DttIcons.Mic else DttIcons.MicOff, contentDescription = if (ui.mic) "Mic on" else "Mic off")
                    }
                }
            }
            SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).navigationBarsPadding().padding(bottom = 96.dp))
        }
    }
}
