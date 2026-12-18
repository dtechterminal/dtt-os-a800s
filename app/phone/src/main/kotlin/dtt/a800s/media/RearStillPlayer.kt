package dtt.a800s.media

import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import androidx.media3.common.util.UnstableApi
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture

/**
 * A Media3 player with no audio at all (UI-11 variant A). The playing "track" is a camera, an
 * event clip or a status line; Android Auto shows it in the media card beside Maps, with our
 * picture as the artwork.
 *
 * It never opens an audio track and never requests audio focus (`SimpleBasePlayer` does neither;
 * only ExoPlayer's audio focus handling would), so another app's music keeps its focus. One item
 * at a time: Switch camera is a custom action, so there is no next/previous and the host gives
 * those two slots to our custom actions. No duration and not seekable, so the host draws no
 * progress bar: the picture is live. Application looper only.
 */
@OptIn(UnstableApi::class)
class RearStillPlayer(
    looper: Looper,
    private val onPlay: (Boolean) -> Unit,
    private val onItem: (String) -> Unit,
) : SimpleBasePlayer(looper) {

    private var wantPlay = false
    // Ready and paused from the start, so the card's play button works after a restart (an idle
    // session showed only "Tap to open" in the DHU).
    private var prepared = true
    private var item: MediaItem = RearMediaItems.camera(RearMedia.ORDER.first(), null, null)
    private var subtitle: String? = null
    private var art: ByteArray? = null
    private var artUri: Uri? = null

    /**
     * A camera picked but not shown yet: its title waits for its first picture, so title and
     * picture change in one metadata push (DHU: pushing the new title first left the old
     * camera's picture under it). After [FIRST_PICTURE_MS] the title shows anyway.
     */
    private var pending: MediaItem? = null
    private val handler = Handler(looper)
    private var switches = 0L
    private var keepUriUntil = 0L
    private val showPendingAnyway = Runnable { pending?.let { show(it, null, null) } }

    /** The item being played: a pending camera counts, so its picture is what gets fetched. */
    val mediaId: String get() = (pending ?: item).mediaId
    /** Whether the user pressed play (the host's play button). */
    val playing: Boolean get() = wantPlay

    /** New artwork (JPEG bytes, or a resource/content URI) and subtitle for the current item. */
    fun update(artwork: ByteArray?, text: String?, uri: Uri? = null) {
        val next = pending
        if (next != null) {
            if (artwork == null && uri == null) return
            item = next
            pending = null
            subtitle = null
            handler.removeCallbacks(showPendingAnyway)
            // The new camera's first picture goes out as a new content URI: Android Auto's player
            // view kept the old camera's picture when it came as bytes, even in the same push as
            // the new title (DHU, playing); a new URI it loads, if left in place long enough to
            // (DHU: replaced by bytes 200 ms later it was sometimes dropped). Then bytes again.
            art = null
            artUri = uri ?: artwork?.let { ArtStore.put("switch", ++switches, it) }
            keepUriUntil = SystemClock.uptimeMillis() + KEEP_URI_MS
            if (text != null) subtitle = text
            invalidateState()
            return
        }
        if (artwork != null && wantPlay && SystemClock.uptimeMillis() < keepUriUntil) {
            if (text != null) subtitle = text
            invalidateState()
            return
        }
        keepUriUntil = 0
        art = artwork
        artUri = uri
        if (text != null) subtitle = text
        invalidateState()
    }

    /** A short message in the subtitle (an action's result) until the next update. */
    fun say(text: String) {
        if (text == subtitle) return
        subtitle = text
        invalidateState()
    }

    /** Switches to [next] (a fully described item from [RearMediaItems]) without stopping. */
    fun select(next: MediaItem) {
        if (next.mediaId == mediaId) return
        handler.removeCallbacks(showPendingAnyway)
        if (RearMedia.side(next.mediaId) != null) {
            pending = next
            handler.postDelayed(showPendingAnyway, FIRST_PICTURE_MS)
        } else {
            show(next, null, null)
        }
        onItem(next.mediaId)
    }

    private fun show(next: MediaItem, artwork: ByteArray?, uri: Uri?) {
        pending = null
        item = next
        art = artwork
        artUri = uri
        subtitle = null
        invalidateState()
    }

    override fun getState(): State {
        val base = item.mediaMetadata
        val meta = base.buildUpon()
            .setArtist(subtitle ?: base.subtitle)
            .setSubtitle(subtitle ?: base.subtitle)
            .setIsPlayable(true)
            .setIsBrowsable(false)
        // Bytes only: the dashboard card redraws them ~4 times a second (measured, README). Android
        // Auto's full-screen player redraws bytes rarely; a new content URI per picture made it
        // redraw ~0.6 times a second there, but was not shipped: the card couldn't be re-measured
        // with URIs (music was playing) and Android Auto tends to prefer URIs when both are set.
        art?.let { meta.setArtworkData(it, MediaMetadata.PICTURE_TYPE_FRONT_COVER).setArtworkUri(null) }
        if (art == null) meta.setArtworkUri(artUri ?: base.artworkUri)
        val data = MediaItemData.Builder(item.mediaId)
            .setMediaItem(item)
            .setMediaMetadata(meta.build())
            .setIsSeekable(false)
            .setIsDynamic(true)
            .setDurationUs(C.TIME_UNSET)
            .build()
        val playback = when {
            !prepared -> Player.STATE_IDLE
            art == null && artUri == null && wantPlay -> Player.STATE_BUFFERING
            else -> Player.STATE_READY
        }
        return State.Builder()
            .setAvailableCommands(COMMANDS)
            .setPlayWhenReady(wantPlay, Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST)
            .setPlaybackState(playback)
            .setPlaylist(listOf(data))
            .setCurrentMediaItemIndex(0)
            .build()
    }

    override fun handleSetPlayWhenReady(playWhenReady: Boolean): ListenableFuture<*> {
        wantPlay = playWhenReady
        if (playWhenReady) prepared = true
        onPlay(playWhenReady)
        return Futures.immediateVoidFuture()
    }

    override fun handlePrepare(): ListenableFuture<*> {
        prepared = true
        return Futures.immediateVoidFuture()
    }

    override fun handleStop(): ListenableFuture<*> {
        // The picture stays (dimmed, "Paused", from the service): an empty square looks broken.
        prepared = false
        wantPlay = false
        onPlay(false)
        return Futures.immediateVoidFuture()
    }

    override fun handleRelease(): ListenableFuture<*> {
        handler.removeCallbacks(showPendingAnyway)
        onPlay(false)
        return Futures.immediateVoidFuture()
    }

    override fun handleSetMediaItems(mediaItems: MutableList<MediaItem>, startIndex: Int, startPositionMs: Long): ListenableFuture<*> {
        val picked = mediaItems.getOrNull(startIndex.coerceAtLeast(0)) ?: mediaItems.firstOrNull()
        if (picked != null) select(picked)
        return Futures.immediateVoidFuture()
    }

    private companion object {
        /** If the new camera has no picture by then (not connected), its title shows anyway. */
        const val FIRST_PICTURE_MS = 3_000L

        /** How long a switch's first picture stays the artwork (as a URI) before bytes resume. */
        const val KEEP_URI_MS = 2_000L

        val COMMANDS = Player.Commands.Builder().addAll(
            Player.COMMAND_PLAY_PAUSE,
            Player.COMMAND_PREPARE,
            Player.COMMAND_STOP,
            Player.COMMAND_SET_MEDIA_ITEM,
            Player.COMMAND_CHANGE_MEDIA_ITEMS,
            Player.COMMAND_GET_CURRENT_MEDIA_ITEM,
            Player.COMMAND_GET_METADATA,
            Player.COMMAND_RELEASE,
        ).build()
    }
}
