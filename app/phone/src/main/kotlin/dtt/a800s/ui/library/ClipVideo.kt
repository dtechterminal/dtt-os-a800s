package dtt.a800s.ui.library

import android.net.Uri
import android.view.SurfaceView
import androidx.annotation.OptIn
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.unit.toSize
import dtt.a800s.ui.common.PicturePill
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material3.LocalContentColor
import androidx.compose.runtime.MutableState
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.platform.LocalAccessibilityManager
import dtt.a800s.ui.common.DttIcons
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.VideoSize
import androidx.media3.common.util.UnstableApi
import androidx.media3.common.util.Util
import androidx.media3.exoplayer.ExoPlayer
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.I18n
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.JpegImage
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.SeekDetents
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.delay
import java.io.File
import java.util.Locale

/**
 * Plays a clip from the phone (the Viewer's copy, [PlayCache]: [file], or [stream] while it still
 * downloads) with Media3's ExoPlayer on a
 * SurfaceView of [height], and under it, so that nothing covers what the camera burned into the
 * picture: play/pause, a seek bar, the time and the full-screen button. With [full] it fills the
 * screen: the controls lie on the picture then and go after a few seconds; a tap brings them back
 * or sends them away ([controls]). Two fingers or a double tap zoom into the picture ([VideoZoom]). Starts at [startMs] (a Performance result's
 * run). Pauses when the screen goes to the background and releases the player when it leaves.
 * [over] is drawn on the video, with the position played, ms into the clip.
 * [onPosition] hears that position too (the place under the finger on the seek bar), and [onPlayed]
 * where the player itself is. A [file] that gives way to a [stream] (preview, then full quality)
 * goes on in the same player at the new [startMs], so its last picture stays until the new one is
 * there; [picture] covers the video until the first one is. [downloaded] is drawn under the seek
 * bar, [marks] (ms into the clip) are felt on it besides its regular detents ([SeekDetents]), and
 * [onWaiting] hears when the player stops to wait for the camera. Audio follows the media
 * rules: it asks for audio focus, so music pauses while a clip plays.
 */
@OptIn(UnstableApi::class)
@Composable
fun ClipVideo(
    file: File?, startMs: Long, height: Dp, label: String, onError: (String) -> Unit, modifier: Modifier = Modifier, full: Boolean = false, onFull: (Boolean) -> Unit = {}, controls: MutableState<Boolean> = remember { mutableStateOf(true) },
    onPosition: (Long) -> Unit = {}, onPlayed: (Long) -> Unit = {},
    stream: ClipStream? = null, picture: ByteArray? = null, downloaded: List<ClosedFloatingPointRange<Float>> = emptyList(), onWaiting: (Boolean) -> Unit = {},
    marks: List<Long> = emptyList(),
    /** To the clip before and after this one; null: there is none. */
    onPrevious: (() -> Unit)? = null, onNext: (() -> Unit)? = null,
    over: @Composable BoxScope.(positionMs: Long) -> Unit = {},
) {
    val context = LocalContext.current
    val haptics = rememberHaptics()
    val player = remember {
        // Waiting for a camera that is out of reach is no error, however long it takes.
        ExoPlayer.Builder(context).setLoadControl(ClipDataSource.loadControl()).setStuckBufferingDetectionTimeoutMs(Int.MAX_VALUE).build().apply {
            setAudioAttributes(AudioAttributes.Builder().setUsage(C.USAGE_MEDIA).setContentType(C.AUDIO_CONTENT_TYPE_MOVIE).build(), true)
        }
    }
    LaunchedEffect(player, file, stream) {
        when {
            stream != null -> player.setMediaSource(ClipDataSource.source(stream), startMs)
            file != null -> player.setMediaItem(MediaItem.fromUri(Uri.fromFile(file)), startMs)
            else -> return@LaunchedEffect
        }
        player.prepare()
        player.play()
    }
    var playing by remember { mutableStateOf(true) }
    var position by remember { mutableLongStateOf(startMs) }
    var duration by remember { mutableLongStateOf(0L) }
    var aspect by remember { mutableFloatStateOf(16f / 9f) }
    var dragging by remember { mutableStateOf<Float?>(null) }
    var pictured by remember { mutableStateOf(false) }
    var buffering by remember { mutableStateOf(false) }
    // Kept from the preview to full quality: that is when one looks closer.
    val zoom = remember { VideoZoom() }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(player, lifecycle) {
        val listener = object : Player.Listener {
            // Also while it waits for bytes: Pause then keeps it from starting when they come.
            override fun onEvents(p: Player, events: Player.Events) { playing = !Util.shouldShowPlayButton(p) }
            override fun onVideoSizeChanged(videoSize: VideoSize) {
                if (videoSize.width > 0 && videoSize.height > 0) aspect = videoSize.width * videoSize.pixelWidthHeightRatio / videoSize.height
            }
            override fun onPlaybackStateChanged(state: Int) {
                buffering = state == Player.STATE_BUFFERING
                if (player.duration != C.TIME_UNSET) duration = player.duration
            }
            override fun onRenderedFirstFrame() { pictured = true }
            override fun onPlayerError(error: PlaybackException) {
                AppLog.w("DttLibrary", "player: ${error.errorCodeName} ${error.message}")
                onError(tr("This clip can't be played on the phone ({0})", error.errorCodeName))
            }
        }
        player.addListener(listener)
        val observer = LifecycleEventObserver { _, e -> if (e == Lifecycle.Event.ON_STOP) player.pause() }
        lifecycle.addObserver(observer)
        onDispose {
            lifecycle.removeObserver(observer)
            player.removeListener(listener)
            player.release()
        }
    }
    LaunchedEffect(player) {
        while (true) {
            if (player.duration != C.TIME_UNSET) duration = player.duration
            // At the end the player's position can lie a little past the length.
            if (dragging == null) position = player.currentPosition.let { if (duration > 0) it.coerceAtMost(duration) else it }
            delay(200)
        }
    }
    LaunchedEffect(buffering) {
        if (buffering) delay(600) // Every seek buffers for a moment.
        onWaiting(buffering)
    }
    // Under the finger on the seek bar, the place it points at.
    val shown = dragging?.let { (it * duration).toLong() } ?: position
    LaunchedEffect(shown) { onPosition(shown) }
    LaunchedEffect(position) { onPlayed(position) }
    // Nothing hides while the clip is paused or a finger is on the seek bar.
    val patience = LocalAccessibilityManager.current?.calculateRecommendedTimeoutMillis(CONTROLS_MS, containsControls = true) ?: CONTROLS_MS
    LaunchedEffect(full, controls.value, playing, dragging == null) {
        if (!full) controls.value = true
        else if (controls.value && playing && dragging == null) {
            delay(patience)
            controls.value = false
        }
    }
    // One place for the video in and out of full screen, so its surface and decoder stay.
    Box(modifier.then(if (full) Modifier.fillMaxSize().background(Color.Black) else Modifier.fillMaxWidth())) {
        Box(
            (if (full) Modifier.fillMaxSize() else Modifier.fillMaxWidth().height(height).background(Color.Black))
                .clipToBounds()
                .onSizeChanged { zoom.resize(it.toSize(), aspect) }
                .pointerInput(zoom, haptics) { zoomGestures(zoom, onLimit = { haptics.perform(HapticEvent.Tick) }) }
                .pointerInput(full, haptics) { detectTapGestures(onDoubleTap = { haptics.perform(HapticEvent.Tick); zoom.toggle(it) }, onTap = { if (full) controls.value = !controls.value }) }
                .semantics { if (full) onClick(if (controls.value) tr("Hide the controls") else tr("Show the controls")) { controls.value = !controls.value; true } },
        ) {
            AndroidView(
                factory = { SurfaceView(it).also { v -> player.setVideoSurfaceView(v) } },
                modifier = Modifier.align(Alignment.Center).aspectRatio(aspect).semantics { contentDescription = label },
                // The view's own scale and place: the system moves a SurfaceView's picture with them.
                update = { v -> v.scaleX = zoom.scale; v.scaleY = zoom.scale; v.translationX = zoom.offset.x; v.translationY = zoom.offset.y },
                onRelease = { v -> player.clearVideoSurfaceView(v) },
            )
            if (!pictured && picture != null) JpegImage(picture, contentDescription = null, modifier = Modifier.fillMaxSize())
            // Above the controls while they lie on the picture.
            Box(Modifier.fillMaxSize().then(if (full) Modifier.windowInsetsPadding(WindowInsets.safeDrawing).padding(bottom = if (controls.value) CONTROLS_HEIGHT else 0.dp) else Modifier)) { over(shown) }
            if (zoom.zoomed) PicturePill(
                String.format(I18n.locale, "%.1f×", zoom.scale),
                Modifier.align(Alignment.TopCenter).padding(top = 12.dp).clickable(role = Role.Button, onClickLabel = tr("Show the whole picture")) { haptics.perform(HapticEvent.Press); zoom.reset() },
            )
        }
        if (!full || controls.value) {
            val fixed = LocalFixedColors.current
            val ink = if (full) fixed.onScrim else MaterialTheme.colorScheme.onSurfaceVariant
            // Time runs to the right in every language, as on the video itself.
            CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) { Column(
                (
                    if (full) Modifier.align(Alignment.BottomCenter).background(Brush.verticalGradient(listOf(Color.Transparent, fixed.pictureShade)))
                        .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom)).heightIn(min = CONTROLS_HEIGHT)
                    else Modifier.padding(top = height + 4.dp)
                    ).fillMaxWidth().padding(start = if (full) 4.dp else 16.dp),
            ) {
                val tint = if (full) ink else LocalContentColor.current
                val transport = @Composable {
                    SkipButton(BoardIcons.SkipPrevious, tr("Previous clip"), tint, onPrevious)
                    IconButton(
                        onClick = { haptics.perform(HapticEvent.Press); Util.handlePlayPauseButtonAction(player) },
                        modifier = Modifier.size(48.dp),
                    ) { Icon(if (playing) BoardIcons.Pause else BoardIcons.Play, if (playing) tr("Pause") else tr("Play"), Modifier.size(24.dp), tint = tint) }
                    SkipButton(BoardIcons.SkipNext, tr("Next clip"), tint, onNext)
                }
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (full) transport()
                    val total = duration.coerceAtLeast(1)
                    val here = MaterialTheme.colorScheme.primary.copy(alpha = 0.45f)
                    val detents = remember(duration, marks) { SeekDetents(duration, marks) }
                    Slider(
                        value = dragging ?: (position.toFloat() / total).coerceIn(0f, 1f),
                        onValueChange = {
                            if (dragging == null) detents.start(position)
                            if (detents.moveTo((it * total).toLong())) haptics.perform(HapticEvent.Tick)
                            dragging = it
                        },
                        onValueChangeFinished = {
                            dragging?.let { player.seekTo((it * total).toLong()) ; position = (it * total).toLong() }
                            dragging = null
                        },
                        enabled = duration > 0,
                        modifier = Modifier.weight(1f).drawBehind {
                            // What is on the phone, while the rest still downloads.
                            val y = size.height - 4.dp.toPx()
                            if (downloaded != WHOLE) for (part in downloaded) {
                                drawLine(here, Offset(part.start * size.width, y), Offset(part.endInclusive * size.width, y), 3.dp.toPx(), StrokeCap.Round)
                            }
                        }.semantics { stateDescription = tr("{0} of {1}", clock(position), clock(duration)) },
                    )
                    Txt("${clock(position)} / ${clock(duration)}", style = Dt.style(12f, 600, tabular = true), color = ink)
                    IconButton(onClick = haptics.onClick { onFull(!full) }, modifier = Modifier.size(48.dp)) {
                        Icon(
                            if (full) DttIcons.ExitFullScreen else DttIcons.FullScreen, if (full) tr("Leave full screen") else tr("Full screen"),
                            Modifier.size(20.dp), tint = tint,
                        )
                    }
                }
                // Beside the seek bar only where the screen is wide.
                if (!full) Row(Modifier.fillMaxWidth().padding(end = 16.dp), horizontalArrangement = Arrangement.spacedBy(24.dp, Alignment.CenterHorizontally)) { transport() }
            } }
        }
    }
}

/** [onClick] null: greyed out. */
@Composable
private fun SkipButton(icon: ImageVector, label: String, tint: Color, onClick: (() -> Unit)?) {
    val haptics = rememberHaptics()
    IconButton(onClick = haptics.onClick { onClick?.invoke() }, enabled = onClick != null, modifier = Modifier.size(48.dp)) {
        Icon(icon, label, Modifier.size(24.dp), tint = if (onClick != null) tint else tint.copy(alpha = 0.38f))
    }
}

/** All of the clip is on the phone. */
private val WHOLE = listOf(0f..1f)
/** How long the controls stay on a full-screen video. */
private const val CONTROLS_MS = 3000L
private val CONTROLS_HEIGHT = 56.dp

private fun clock(ms: Long): String {
    val s = (ms.coerceAtLeast(0) / 1000)
    return "%d:%02d".format(Locale.getDefault(), s / 60, s % 60)
}

/** While the Viewer waits for the camera: the thumbnail or the last picture stays, with this over it. */
@Composable
fun FetchingNote(text: String, modifier: Modifier = Modifier) {
    val fixed = LocalFixedColors.current
    Box(modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        Txt(text, style = Dt.style(14f, 600), color = fixed.onScrim, modifier = Modifier.background(fixed.scrim).padding(horizontal = 12.dp, vertical = 6.dp))
    }
}
