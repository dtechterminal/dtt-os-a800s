package dtt.a800s.ui.library

import android.net.Uri
import android.view.SurfaceView
import androidx.annotation.OptIn
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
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
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.Dp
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
import androidx.media3.exoplayer.ExoPlayer
import dtt.a800s.diag.AppLog
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.JpegImage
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
 * picture: play/pause, a seek bar and the time. Starts at [startMs] (a Performance result's
 * run). Pauses when the screen goes to the background and releases the player when it leaves.
 * [over] is drawn on the video, with the position played, ms into the clip.
 * [onPosition] hears that position too. A [file] that gives way to a [stream] (preview, then full
 * quality) goes on from the same place in the same player, so its last picture stays until the
 * new one is there; [picture] covers the video until the first one is. [downloaded] is drawn under
 * the seek bar, and [onWaiting] hears when the player stops to wait for the camera. Audio follows the media rules: it asks for audio focus, so music pauses while a clip plays.
 */
@OptIn(UnstableApi::class)
@Composable
fun ClipVideo(
    file: File?, startMs: Long, height: Dp, label: String, onError: (String) -> Unit, modifier: Modifier = Modifier, onPosition: (Long) -> Unit = {},
    stream: ClipStream? = null, picture: ByteArray? = null, downloaded: List<ClosedFloatingPointRange<Float>> = emptyList(), onWaiting: (Boolean) -> Unit = {},
    over: @Composable BoxScope.(positionMs: Long) -> Unit = {},
) {
    val context = LocalContext.current
    val player = remember {
        // Waiting for a camera that is out of reach is no error, however long it takes.
        ExoPlayer.Builder(context).setLoadControl(ClipDataSource.loadControl()).setStuckBufferingDetectionTimeoutMs(Int.MAX_VALUE).build().apply {
            setAudioAttributes(AudioAttributes.Builder().setUsage(C.USAGE_MEDIA).setContentType(C.AUDIO_CONTENT_TYPE_MOVIE).build(), true)
        }
    }
    LaunchedEffect(player, file, stream) {
        val at = if (player.mediaItemCount == 0 || player.playbackState == Player.STATE_ENDED) startMs else player.currentPosition
        when {
            stream != null -> player.setMediaSource(ClipDataSource.source(stream), at)
            file != null -> player.setMediaItem(MediaItem.fromUri(Uri.fromFile(file)), at)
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
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(player, lifecycle) {
        val listener = object : Player.Listener {
            override fun onIsPlayingChanged(isPlaying: Boolean) { playing = isPlaying || player.playWhenReady && player.playbackState == Player.STATE_BUFFERING }
            override fun onVideoSizeChanged(videoSize: VideoSize) {
                if (videoSize.width > 0 && videoSize.height > 0) aspect = videoSize.width * videoSize.pixelWidthHeightRatio / videoSize.height
            }
            override fun onPlaybackStateChanged(state: Int) {
                if (state == Player.STATE_ENDED) playing = false
                buffering = state == Player.STATE_BUFFERING
                if (player.duration != C.TIME_UNSET) duration = player.duration
            }
            override fun onRenderedFirstFrame() { pictured = true }
            override fun onPlayerError(error: PlaybackException) {
                AppLog.w("DttLibrary", "player: ${error.errorCodeName} ${error.message}")
                onError("This clip can't be played on the phone (${error.errorCodeName})")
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
    Column(modifier.fillMaxWidth()) {
        Box(Modifier.fillMaxWidth().height(height).background(Color.Black)) {
            AndroidView(
                factory = { SurfaceView(it).also { v -> player.setVideoSurfaceView(v) } },
                modifier = Modifier.align(Alignment.Center).aspectRatio(aspect).semantics { contentDescription = label },
                onRelease = { v -> player.clearVideoSurfaceView(v) },
            )
            if (!pictured && picture != null) JpegImage(picture, contentDescription = null, modifier = Modifier.fillMaxSize())
            over(shown)
        }
        Row(
            Modifier.fillMaxWidth().padding(start = 4.dp, end = 16.dp, top = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            IconButton(
                onClick = {
                    if (player.isPlaying) player.pause()
                    else {
                        if (player.playbackState == Player.STATE_ENDED) player.seekTo(0)
                        player.play()
                    }
                    playing = !playing
                },
                modifier = Modifier.size(48.dp),
            ) { Icon(if (playing) BoardIcons.Pause else BoardIcons.Play, if (playing) "Pause" else "Play", Modifier.size(24.dp)) }
            val total = duration.coerceAtLeast(1)
            val here = MaterialTheme.colorScheme.primary.copy(alpha = 0.45f)
            Slider(
                value = dragging ?: (position.toFloat() / total).coerceIn(0f, 1f),
                onValueChange = { dragging = it },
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
                }.semantics { stateDescription = "${clock(position)} of ${clock(duration)}" },
            )
            Txt("${clock(position)} / ${clock(duration)}", style = Dt.style(12f, 600, tabular = true), color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

/** All of the clip is on the phone. */
private val WHOLE = listOf(0f..1f)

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
