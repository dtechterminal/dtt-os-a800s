package dtt.a800s.media

import android.os.Looper
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import androidx.media3.common.util.UnstableApi
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import dtt.a800s.camera.CameraSide

/**
 * A Media3 player with no audio at all (UI-11 variant A): it reports a camera as the playing
 * "track" so Android Auto shows a media card whose album art is the newest still.
 *
 * It never opens an audio track and never requests audio focus (`SimpleBasePlayer` does neither;
 * only ExoPlayer's audio focus handling would), so another app's music keeps its focus. Play
 * starts the stills, pause stops them, next/previous switch cameras. Application looper only.
 */
@OptIn(UnstableApi::class)
class RearStillPlayer(
    looper: Looper,
    private val onPlay: (Boolean) -> Unit,
    private val onSide: (CameraSide) -> Unit,
) : SimpleBasePlayer(looper) {

    private var playWhenReady = false
    // Ready and paused from the start, so the card's play button works after a restart (an idle
    // session showed only "Tap to open" in the DHU).
    private var prepared = true
    private var index = 0
    private var art: ByteArray? = null
    private var subtitle: String = "Paused · press play for pictures"

    val side: CameraSide get() = RearMedia.ORDER[index]

    /** New artwork (a small JPEG, or null for none) and subtitle for the current camera. */
    fun update(artwork: ByteArray?, text: String) {
        art = artwork
        subtitle = text
        invalidateState()
    }

    /** A short message in the subtitle (Lock clip's result) until the next still. */
    fun say(text: String) {
        subtitle = text
        invalidateState()
    }

    override fun getState(): State {
        val items = RearMedia.ORDER.mapIndexed { i, s ->
            val meta = MediaMetadata.Builder()
                .setTitle(RearMedia.title(s))
                .setDisplayTitle(RearMedia.title(s))
                .setArtist(if (i == index) subtitle else null)
                .setSubtitle(if (i == index) subtitle else null)
                .setIsPlayable(true)
                .setIsBrowsable(false)
                .setMediaType(MediaMetadata.MEDIA_TYPE_VIDEO)
            if (i == index) art?.let { meta.setArtworkData(it, MediaMetadata.PICTURE_TYPE_FRONT_COVER) }
            MediaItemData.Builder(RearMedia.id(s))
                .setMediaItem(item(s))
                .setMediaMetadata(meta.build())
                .setIsSeekable(false)
                .setIsDynamic(true)
                .setLiveConfiguration(MediaItem.LiveConfiguration.UNSET)
                .setDurationUs(C.TIME_UNSET)
                .build()
        }
        val playback = when {
            !prepared -> Player.STATE_IDLE
            art == null && playWhenReady -> Player.STATE_BUFFERING
            else -> Player.STATE_READY
        }
        return State.Builder()
            .setAvailableCommands(COMMANDS)
            .setPlayWhenReady(playWhenReady, Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST)
            .setPlaybackState(playback)
            .setPlaylist(items)
            .setCurrentMediaItemIndex(index)
            .setRepeatMode(Player.REPEAT_MODE_ALL)
            .build()
    }

    override fun handleSetPlayWhenReady(playWhenReady: Boolean): ListenableFuture<*> {
        this.playWhenReady = playWhenReady
        if (playWhenReady) prepared = true
        onPlay(playWhenReady)
        return Futures.immediateVoidFuture()
    }

    override fun handlePrepare(): ListenableFuture<*> {
        prepared = true
        return Futures.immediateVoidFuture()
    }

    override fun handleStop(): ListenableFuture<*> {
        prepared = false
        playWhenReady = false
        art = null
        onPlay(false)
        return Futures.immediateVoidFuture()
    }

    override fun handleRelease(): ListenableFuture<*> {
        onPlay(false)
        return Futures.immediateVoidFuture()
    }

    override fun handleSeek(mediaItemIndex: Int, positionMs: Long, seekCommand: Int): ListenableFuture<*> {
        if (mediaItemIndex in RearMedia.ORDER.indices) select(mediaItemIndex)
        return Futures.immediateVoidFuture()
    }

    override fun handleSetMediaItems(mediaItems: MutableList<MediaItem>, startIndex: Int, startPositionMs: Long): ListenableFuture<*> {
        val picked = mediaItems.getOrNull(startIndex.coerceAtLeast(0)) ?: mediaItems.firstOrNull()
        RearMedia.side(picked?.mediaId)?.let { select(RearMedia.ORDER.indexOf(it)) }
        return Futures.immediateVoidFuture()
    }

    private fun select(i: Int) {
        if (i == index) return
        index = i
        art = null
        subtitle = "Loading…"
        onSide(side)
    }

    companion object {
        fun item(s: CameraSide): MediaItem = MediaItem.Builder()
            .setMediaId(RearMedia.id(s))
            .setMediaMetadata(
                MediaMetadata.Builder().setTitle(RearMedia.title(s)).setIsPlayable(true).setIsBrowsable(false)
                    .setMediaType(MediaMetadata.MEDIA_TYPE_VIDEO).build(),
            )
            .build()

        private val COMMANDS = Player.Commands.Builder().addAll(
            Player.COMMAND_PLAY_PAUSE,
            Player.COMMAND_PREPARE,
            Player.COMMAND_STOP,
            Player.COMMAND_SEEK_TO_NEXT,
            Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM,
            Player.COMMAND_SEEK_TO_PREVIOUS,
            Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM,
            Player.COMMAND_SEEK_TO_MEDIA_ITEM,
            Player.COMMAND_SET_MEDIA_ITEM,
            Player.COMMAND_CHANGE_MEDIA_ITEMS,
            Player.COMMAND_GET_CURRENT_MEDIA_ITEM,
            Player.COMMAND_GET_TIMELINE,
            Player.COMMAND_GET_METADATA,
            Player.COMMAND_RELEASE,
        ).build()
    }
}
