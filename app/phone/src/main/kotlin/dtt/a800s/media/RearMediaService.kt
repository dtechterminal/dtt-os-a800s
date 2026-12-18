package dtt.a800s.media

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Rect
import android.os.Bundle
import android.os.Looper
import android.util.Log
import androidx.annotation.OptIn
import androidx.core.graphics.createBitmap
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.CommandButton
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaSession
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionError
import androidx.media3.session.SessionResult
import com.google.common.collect.ImmutableList
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import dtt.a800s.BuildConfig
import dtt.a800s.DttApp
import dtt.a800s.R
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.car.CarActions
import dtt.a800s.car.CarCommand
import dtt.a800s.car.CarModel
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.ByteArrayOutputStream
import java.time.Instant
import java.time.ZoneId

/**
 * UI-11 variant A: the camera as a media source in Android Auto. The media card beside Maps shows
 * the newest still of the chosen camera (rear by default) as album art, resent every
 * `Dtt-Refresh-S` (2–5 s, API §6) while "playing"; the subtitle is the recording state and the
 * picture's time. There is no audio: [RearStillPlayer] never touches audio focus.
 *
 * Next/previous switch cameras; the card's custom button is Lock clip (Mark this moment). Only
 * Android Auto, the system and this app may connect: a stranger could otherwise lock clips.
 */
@OptIn(UnstableApi::class)
class RearMediaService : MediaLibraryService() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private lateinit var player: RearStillPlayer
    private var session: MediaLibrarySession? = null
    private var stills: Job? = null
    private var count = 0
    private val container get() = (application as DttApp).container

    override fun onCreate() {
        super.onCreate()
        player = RearStillPlayer(Looper.getMainLooper(), ::onPlay) { restartStills() }
        val lock = CommandButton.Builder(CommandButton.ICON_UNDEFINED)
            .setCustomIconResId(R.drawable.ic_lock)
            .setDisplayName("Lock clip")
            .setSessionCommand(LOCK_CLIP)
            .build()
        session = MediaLibrarySession.Builder(this, player, Callback())
            .setId("dtt-rear")
            .setMediaButtonPreferences(ImmutableList.of(lock))
            .build()
        container.connection.want(Want.MEDIA)
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaLibrarySession? = session

    override fun onTaskRemoved(rootIntent: android.content.Intent?) {
        // Nothing is audible: no reason to stay once the user swipes the app away.
        player.stop()
        stopSelf()
    }

    override fun onDestroy() {
        stills?.cancel()
        scope.cancel()
        session?.release()
        session = null
        player.release()
        container.connection.release(Want.MEDIA)
        super.onDestroy()
    }

    private fun onPlay(play: Boolean) {
        stills?.cancel()
        stills = if (play) scope.launch { stillsLoop() } else null
        if (!play) player.say("Paused · press play for pictures")
    }

    private fun restartStills() {
        if (stills != null) onPlay(true)
    }

    /** The newest still of [RearStillPlayer.side] every `Dtt-Refresh-S`, while playing. */
    private suspend fun stillsLoop() {
        val zone = ZoneId.systemDefault()
        val conn = container.connection
        val side = player.side
        var etag: String? = null
        var taken: Instant? = null
        var art: ByteArray? = null
        while (true) {
            val c = conn.connection.value
            var failure: String? = null
            var hint: Int? = null
            if (c is ConnectionState.Connected) {
                try {
                    when (val st = container.repository.still(side, StillSize.SMALL, etag)) {
                        is Still.Frame -> {
                            etag = st.etag
                            taken = st.capturedAt
                            count++
                            val n = count
                            art = withContext(Dispatchers.Default) { StillArt.make(st.jpeg, RearMedia.clock(st.capturedAt, zone), if (BuildConfig.DEBUG) n else null) }
                            hint = st.refreshS
                            if (BuildConfig.DEBUG) Log.d(TAG, "artwork #$n ${RearMedia.clock(st.capturedAt, zone)} ${art?.size ?: 0} bytes")
                        }
                        is Still.NotModified -> hint = st.refreshS
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: CameraApiException) {
                    art = null
                    failure = when (e.code) {
                        ErrorCodes.CAMERA_UNAVAILABLE -> "No signal from this camera"
                        ErrorCodes.HEAT -> "Too hot for pictures"
                        ErrorCodes.NOT_SUPPORTED -> CarModel.NOT_AVAILABLE
                        else -> CarModel.NOT_CONNECTED
                    }
                } catch (_: Exception) {
                    art = null
                    failure = CarModel.NOT_CONNECTED
                }
            } else {
                art = null // never a stale picture while the camera is away
            }
            player.update(art, RearMedia.subtitle(c, conn.state.value, taken, zone, failure))
            delay(RearMedia.refreshMs(hint))
        }
    }

    private inner class Callback : MediaLibrarySession.Callback {
        override fun onConnect(session: MediaSession, controller: MediaSession.ControllerInfo): MediaSession.ConnectionResult {
            val ok = controller.isTrusted || controller.packageName in TRUSTED || controller.packageName == packageName
            Log.i(TAG, "controller ${controller.packageName} trusted=${controller.isTrusted} → ${if (ok) "accepted" else "rejected"}")
            if (!ok) return MediaSession.ConnectionResult.reject()
            return MediaSession.ConnectionResult.AcceptedResultBuilder(session)
                .setAvailableSessionCommands(
                    MediaSession.ConnectionResult.DEFAULT_SESSION_AND_LIBRARY_COMMANDS.buildUpon().add(LOCK_CLIP).build(),
                )
                .build()
        }

        override fun onCustomCommand(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
            customCommand: SessionCommand,
            args: Bundle,
        ): ListenableFuture<SessionResult> {
            if (customCommand.customAction != LOCK_CLIP.customAction) {
                return Futures.immediateFuture(SessionResult(SessionError.ERROR_NOT_SUPPORTED))
            }
            scope.launch {
                val said = CarActions(container.repository, container.connection).run(CarCommand.MARK)
                Log.i(TAG, "Lock clip from ${controller.packageName}: $said")
                player.say(said)
            }
            return Futures.immediateFuture(SessionResult(SessionResult.RESULT_SUCCESS))
        }

        override fun onGetLibraryRoot(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<MediaItem>> = Futures.immediateFuture(LibraryResult.ofItem(ROOT, params))

        override fun onGetChildren(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            parentId: String,
            page: Int,
            pageSize: Int,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> {
            val items = if (parentId == RearMedia.ROOT_ID) RearMedia.ORDER.map(RearStillPlayer::item) else emptyList()
            return Futures.immediateFuture(LibraryResult.ofItemList(ImmutableList.copyOf(items), params))
        }

        override fun onGetItem(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            mediaId: String,
        ): ListenableFuture<LibraryResult<MediaItem>> {
            val s = RearMedia.side(mediaId) ?: return Futures.immediateFuture(LibraryResult.ofError(SessionError.ERROR_BAD_VALUE))
            return Futures.immediateFuture(LibraryResult.ofItem(RearStillPlayer.item(s), null))
        }

        override fun onAddMediaItems(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: MutableList<MediaItem>,
        ): ListenableFuture<MutableList<MediaItem>> =
            Futures.immediateFuture(
                mediaItems.map {
                    // A voice request has no media id, only a search query.
                    RearStillPlayer.item(RearMedia.side(it.mediaId) ?: RearMedia.sideForQuery(it.requestMetadata.searchQuery))
                }.toMutableList(),
            )

        override fun onPlaybackResumption(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            isForPlayback: Boolean,
        ): ListenableFuture<MediaSession.MediaItemsWithStartPosition> = Futures.immediateFuture(
            MediaSession.MediaItemsWithStartPosition(RearMedia.ORDER.map(RearStillPlayer::item), 0, 0),
        )
    }

    private companion object {
        const val TAG = "DttMedia"
        val LOCK_CLIP = SessionCommand("dtt.a800s.LOCK_CLIP", Bundle.EMPTY)

        /** Android Auto (phone projection). Other system controllers pass `isTrusted`. */
        val TRUSTED = setOf("com.google.android.projection.gearhead")

        val ROOT: MediaItem = MediaItem.Builder()
            .setMediaId(RearMedia.ROOT_ID)
            .setMediaMetadata(
                MediaMetadata.Builder().setTitle("A800S cameras").setIsBrowsable(true).setIsPlayable(false)
                    .setMediaType(MediaMetadata.MEDIA_TYPE_FOLDER_MIXED).build(),
            )
            .build()
    }
}

/**
 * A still as small album art. Android Auto's media card crops art to a square, which would cut
 * the sides off a 16:9 rear view, so the still is fitted to the width of a 320×320 square
 * (bars above and below) with its time under it. About 10 kB as JPEG, far inside binder limits.
 */
object StillArt {
    const val SIDE = 320

    fun make(jpeg: ByteArray, time: String, counter: Int?): ByteArray? {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size, bounds)
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
        var sample = 1
        while (bounds.outWidth / (sample * 2) >= SIDE) sample *= 2
        val src = BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size, BitmapFactory.Options().apply { inSampleSize = sample }) ?: return null
        val out = createBitmap(SIDE, SIDE)
        val c = Canvas(out)
        c.drawColor(Color.BLACK)
        val scale = minOf(SIDE.toFloat() / src.width, SIDE.toFloat() / src.height)
        val w = (src.width * scale).toInt()
        val h = (src.height * scale).toInt()
        val top = (SIDE - h) / 2
        c.drawBitmap(src, null, Rect((SIDE - w) / 2, top, (SIDE - w) / 2 + w, top + h), Paint(Paint.FILTER_BITMAP_FLAG))
        src.recycle()
        val label = if (counter != null) "$time  #$counter" else time
        val p = Paint(Paint.ANTI_ALIAS_FLAG).apply { textSize = 26f; color = Color.WHITE }
        c.drawText(label, 16f, (top + h + (SIDE - top - h) / 2 + 9).toFloat(), p)
        val bytes = ByteArrayOutputStream()
        out.compress(Bitmap.CompressFormat.JPEG, 80, bytes)
        out.recycle()
        return bytes.toByteArray()
    }
}
