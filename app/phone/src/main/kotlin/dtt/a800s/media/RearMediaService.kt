package dtt.a800s.media

import android.os.Bundle
import android.os.Looper
import androidx.annotation.OptIn
import androidx.media3.common.MediaItem
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.CommandButton
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaConstants
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaSession
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionError
import androidx.media3.session.SessionResult
import com.google.common.collect.ImmutableList
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.SettableFuture
import dtt.a800s.BuildConfig
import dtt.a800s.DttApp
import dtt.a800s.R
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.car.CarActions
import dtt.a800s.car.CarCommand
import dtt.a800s.car.LastImpact
import dtt.a800s.car.RearViewPolicy
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.AppLanguage
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import dtt.a800s.car.LiveBridgeProvider
import dtt.a800s.i18n.tr
import dtt.a800s.live.holdingWifiForLive
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.async
import java.io.File
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId

/**
 * UI-11 variant A: the camera as a media app in Android Auto ([RearMedia] has the tree and the
 * words). Playing a camera puts its live picture in the media card beside Maps, rear camera
 * first. There is no audio: [RearStillPlayer] never touches audio focus.
 *
 * Custom actions (vector icons, white, tinted by the host): Lock clip, Switch camera, Photo and
 * Mic on/off while a camera plays; Not an event on an impact clip. Only Android Auto, the system
 * and this app may connect: a stranger could otherwise lock clips or read the cameras.
 */
@OptIn(UnstableApi::class)
class RearMediaService : MediaLibraryService() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private lateinit var player: RearStillPlayer
    private var session: MediaLibrarySession? = null
    private var playing: Job? = null
    private var pushes = 0
    private var tuning = RearMedia.Tuning()
    private val container get() = (application as DttApp).container
    private val actions by lazy { CarActions(container.repository, container.connection) }
    private val zone: ZoneId get() = ZoneId.systemDefault()

    /** The Events tab as last loaded, for playing one of them. */
    private var events: List<RearMedia.EventItem> = emptyList()
    private val eventArt = HashMap<String, ByteArray>()

    override fun onCreate() {
        super.onCreate()
        player = RearStillPlayer(Looper.getMainLooper(), ::onPlay) { onItem() }
        session = MediaLibrarySession.Builder(this, player, Callback())
            .setId("dtt-rear")
            .setMediaButtonPreferences(buttons())
            .build()
        // Paused from the start: show the camera's picture (dimmed), not an empty square.
        onPlay(false)
        container.connection.want(Want.MEDIA)
        // The words follow the camera: subtitle, the Mic button's state and the Camera tab.
        scope.launch {
            combine(container.connection.connection, container.connection.state, AppLanguage.shown) { c, s, l -> Triple(c, s, l) }.distinctUntilChanged().collect { (c, s) ->
                session?.setMediaButtonPreferences(buttons())
                session?.notifyChildrenChanged(RearMedia.TAB_STATUS, RearMedia.StatusLine.entries.size, null)
                val id = player.mediaId
                RearMedia.side(id)?.let { player.say(if (player.playing) RearMedia.cameraSubtitle(c, s, failure) else RearMedia.PAUSED) }
                RearMedia.status(id)?.let { line -> RearMedia.statusItems(c, s).first { it.line == line }.let { player.update(null, it.subtitle, RearMediaItems.statusArt(this@RearMediaService, it)) } }
            }
        }
        if (BuildConfig.DEBUG) {
            scope.launch {
                while (true) {
                    tuning = withContext(Dispatchers.IO) { RearMedia.Tuning.parse(File(filesDir, "media_debug.properties").takeIf { it.exists() }?.readText()) }
                    delay(2_000)
                }
            }
        }
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaLibrarySession? = session

    override fun onTaskRemoved(rootIntent: android.content.Intent?) {
        // Nothing is audible: no reason to stay once the user swipes the app away.
        player.stop()
        stopSelf()
    }

    override fun onDestroy() {
        playing?.cancel()
        scope.cancel()
        session?.release()
        session = null
        player.release()
        container.connection.release(Want.MEDIA)
        super.onDestroy()
    }

    // ---- Playback ----

    /** Why the camera's picture is missing, shown instead of its status. */
    private var failure: String? = null

    /** The playing camera's newest artwork, kept so a pause shows the last picture, not an empty square. */
    private var lastArt: Pair<CameraSide, ByteArray>? = null

    private fun onPlay(play: Boolean) {
        playing?.cancel()
        playing = scope.launch { if (play) play(player.mediaId) else paused(player.mediaId) }
    }

    private fun onItem() {
        session?.setMediaButtonPreferences(buttons())
        onPlay(player.playing)
    }

    /**
     * Paused or stopped on a camera: its last picture, dimmed, with "Paused". After a restart
     * there is no last picture yet, so one still is fetched (once connected) and dimmed.
     */
    private suspend fun paused(id: String) {
        val side = RearMedia.side(id) ?: return
        val kept = lastArt?.takeIf { it.first == side }?.second
        if (kept != null) {
            player.update(withContext(Dispatchers.Default) { MediaArt.dimmed(kept) }, RearMedia.PAUSED)
            return
        }
        player.update(null, RearMedia.PAUSED)
        container.connection.connection.first { it is ConnectionState.Connected }
        val jpeg = withTimeoutOrNull(5_000) {
            runCatching { (container.repository.still(side, StillSize.SMALL, null) as? Still.Frame)?.jpeg }.getOrNull()
        } ?: return
        val art = withContext(Dispatchers.Default) { MediaArt.decode(jpeg, MediaArt.PLAYING_SIDE)?.let { MediaArt.playing(it, picture()) } } ?: return
        lastArt = side to art
        player.update(withContext(Dispatchers.Default) { MediaArt.dimmed(art) }, RearMedia.PAUSED)
    }

    /** The phone setting "Media card picture", read per frame so a change shows at once. */
    private fun picture(): RearMedia.Picture = (if (BuildConfig.DEBUG) tuning.picture else null) ?: MediaPicture.current(this)

    private suspend fun play(id: String) {
        RearMedia.side(id)?.let { return playCamera(it) }
        RearMedia.clipId(id)?.let { clip ->
            val e = events.firstOrNull { it.clipId == clip }
            val art = eventArt[clip] ?: e?.thumbPath?.let { thumb(clip, it) }
            player.update(art?.let { withContext(Dispatchers.Default) { MediaArt.decode(it, MediaArt.PLAYING_SIDE)?.let { b -> MediaArt.playing(b, picture()) } } }, e?.subtitle)
            return
        }
        RearMedia.status(id)?.let { line ->
            val c = container.connection
            val item = RearMedia.statusItems(c.connection.value, c.state.value).first { it.line == line }
            player.update(null, item.subtitle, RearMediaItems.statusArt(this, item))
        }
    }

    /**
     * The camera's live picture as artwork, a new frame every [RearMedia.Tuning.artMs]. When the
     * camera ends the stream it reconnects by the rear view's rules ([RearViewPolicy]); while live
     * is unavailable (heat, two viewers already), stills at the camera's still rate stand in.
     */
    private suspend fun playCamera(side: CameraSide) {
        val conn = container.connection
        val live = LiveArt(container.repository.holdingWifiForLive(container.liveWifi, "media card"))
        var attempt = 0
        while (true) {
            if (conn.connection.value !is ConnectionState.Connected) {
                failure = null
                player.update(null, RearMedia.cameraSubtitle(conn.connection.value, conn.state.value))
                delay(1_000)
                continue
            }
            if (PictureRules.liveBlockedByHeat(conn.state.value?.thermal)) {
                failure = RearViewPolicy.HOT
                stills(side, 5_000)
                continue
            }
            if (LiveBridgeProvider.openFeeds.value > 0) {
                // "A800S live" is on the car screen (the card isn't): stills, one viewer free.
                stills(side, 5_000)
                continue
            }
            var shown = 0
            val code = liveUntilLiveViewOpens(live, side) { bmp ->
                pushes++
                shown++
                val measure = BuildConfig.DEBUG && tuning.counter
                val n = pushes
                val art = withContext(Dispatchers.Default) {
                    MediaArt.playing(bmp, picture(), counter = if (measure) n else null, label = "#$n ${tuning.artMs} ms").also { bmp.recycle() }
                }
                failure = null
                lastArt = side to art
                player.update(art, RearMedia.cameraSubtitle(conn.connection.value, conn.state.value))
                if (BuildConfig.DEBUG && tuning.counter) AppLog.d(TAG, "artwork #$pushes ${art.size} bytes")
            }
            if (shown > 0) attempt = 0
            AppLog.i(TAG, "live artwork stopped: $code after $shown frames")
            if (code == YIELDED) continue
            when (val next = RearViewPolicy.next(code, attempt++)) {
                is RearViewPolicy.Next.Retry -> {
                    if (next.stills) {
                        failure = next.note
                        stills(side, next.afterMs)
                    } else {
                        delay(next.afterMs)
                    }
                }
                is RearViewPolicy.Next.WaitForCool -> {
                    failure = next.note
                    stills(side, 5_000)
                }
                is RearViewPolicy.Next.Stop -> {
                    failure = next.note
                    player.update(null, next.note)
                    awaitCancellation()
                }
            }
        }
    }

    /** [LiveArt.run] until it ends or "A800S live" opens a live view ([YIELDED]). */
    private suspend fun liveUntilLiveViewOpens(live: LiveArt, side: CameraSide, onFrame: suspend (android.graphics.Bitmap) -> Unit): String? = coroutineScope {
        val run = async { live.run(side, everyMs = { tuning.artMs }, repeat = { tuning.counter }, onFrame = onFrame) }
        val yielded = async { LiveBridgeProvider.openFeeds.first { it > 0 } }
        select {
            run.onAwait { yielded.cancel(); it }
            yielded.onAwait { run.cancel(); YIELDED }
        }
    }

    /** Stills (API §6 rate) for [forMs], while live is unavailable. */
    private suspend fun stills(side: CameraSide, forMs: Long) {
        val until = System.currentTimeMillis() + forMs
        var etag: String? = null
        while (System.currentTimeMillis() < until) {
            var hint: Int? = null
            try {
                when (val st = container.repository.still(side, StillSize.SMALL, etag)) {
                    is Still.Frame -> {
                        etag = st.etag
                        hint = st.refreshS
                        val art = withContext(Dispatchers.Default) { MediaArt.decode(st.jpeg, MediaArt.PLAYING_SIDE)?.let { MediaArt.playing(it, picture()) } }
                        if (art != null) lastArt = side to art
                        player.update(art, failure)
                    }
                    is Still.NotModified -> hint = st.refreshS
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                player.update(null, failure)
            }
            delay(RearMedia.refreshMs(hint))
        }
    }

    // ---- Custom actions ----

    private fun buttons(): ImmutableList<CommandButton> {
        val id = player.mediaId
        val list = mutableListOf<CommandButton>()
        RearMedia.clipId(id)?.let { clip ->
            if (events.firstOrNull { it.clipId == clip }?.canNotEvent == true) list += button(NOT_EVENT, tr("Not an event"), R.drawable.ic_not_event)
            list += button(LOCK_CLIP, tr("Lock clip"), R.drawable.ic_lock)
            return ImmutableList.copyOf(list)
        }
        val mic = container.connection.state.value?.recording?.audio
        list += button(LOCK_CLIP, tr("Lock clip"), R.drawable.ic_lock)
        if (RearMedia.side(id) != null) {
            val other = if (RearMedia.side(id) == CameraSide.FRONT) tr("Rear camera") else tr("Front camera")
            list += button(SWITCH, other, R.drawable.ic_switch_camera)
        }
        list += button(PHOTO, tr("Photo"), R.drawable.ic_photo)
        list += button(MIC, if (mic == false) tr("Mic on") else tr("Mute mic"), if (mic == false) R.drawable.ic_mic_off else R.drawable.ic_mic)
        return ImmutableList.copyOf(list)
    }

    private fun button(cmd: SessionCommand, name: String, icon: Int): CommandButton =
        CommandButton.Builder(CommandButton.ICON_UNDEFINED).setCustomIconResId(icon).setDisplayName(name).setSessionCommand(cmd).build()

    private fun runAction(cmd: SessionCommand, from: String) {
        scope.launch {
            val said = when (cmd.customAction) {
                LOCK_CLIP.customAction -> actions.run(CarCommand.MARK)
                PHOTO.customAction -> actions.run(CarCommand.PHOTO)
                MIC.customAction -> actions.run(CarCommand.MIC)
                SWITCH.customAction -> {
                    val s = RearMedia.side(player.mediaId) ?: CameraSide.REAR
                    val other = if (s == CameraSide.FRONT) CameraSide.REAR else CameraSide.FRONT
                    player.select(RearMediaItems.camera(other, null, null))
                    return@launch
                }
                NOT_EVENT.customAction -> {
                    val clip = RearMedia.clipId(player.mediaId) ?: return@launch
                    actions.notAnEvent(LastImpact(Instant.EPOCH, 0.0, listOf(clip), null)).also { session?.notifyChildrenChanged(RearMedia.TAB_EVENTS, 0, null) }
                }
                else -> return@launch
            }
            AppLog.i(TAG, "${cmd.customAction} from $from: $said")
            player.say(said)
            session?.setMediaButtonPreferences(buttons())
        }
    }

    // ---- Browse ----

    private suspend fun children(parentId: String, rootLimit: Int): List<MediaItem> = when (parentId) {
        RearMedia.ROOT_ID -> RearMedia.tabs(rootLimit).map { RearMediaItems.tab(it, this) }
        RearMedia.TAB_CAMERAS -> RearMedia.ORDER.map { side ->
            val c = container.connection
            RearMediaItems.camera(side, RearMedia.tileSubtitle(c.connection.value, c.state.value), cameraTile(side))
        }
        RearMedia.TAB_EVENTS -> loadEvents().map { e -> RearMediaItems.event(e, eventArt[e.clipId]?.let { ArtStore.put("event-${e.clipId}", 0, it) }) }
        RearMedia.TAB_STATUS -> {
            val c = container.connection
            RearMedia.statusItems(c.connection.value, c.state.value).map { RearMediaItems.status(it, this) }
        }
        else -> emptyList()
    }

    private var tileVersion = 0L

    /** The camera's newest still, cropped to a square tile; null when it can't be had quickly. */
    private suspend fun cameraTile(side: CameraSide): android.net.Uri? {
        if (container.connection.connection.value !is ConnectionState.Connected) return null
        val jpeg = withTimeoutOrNull(2_500) {
            runCatching { (container.repository.still(side, StillSize.SMALL, null) as? Still.Frame)?.jpeg }.getOrNull()
        } ?: return null
        val tile = withContext(Dispatchers.Default) { MediaArt.decode(jpeg, MediaArt.TILE_SIDE * 2)?.let { MediaArt.tile(it) } } ?: return null
        return ArtStore.put("camera-${side.wire}", ++tileVersion, tile)
    }

    private suspend fun loadEvents(): List<RearMedia.EventItem> {
        if (container.connection.connection.value !is ConnectionState.Connected) return events
        val clips = withTimeoutOrNull(5_000) {
            runCatching {
                container.repository.files(FileQuery(category = ClipCategory.EVENT, limit = 20)).items +
                    container.repository.files(FileQuery(category = ClipCategory.PARKING, limit = 10)).items
            }.getOrNull()
        } ?: return events
        val trips = withTimeoutOrNull(3_000) { runCatching { container.trips.trips() }.getOrNull() } ?: emptyList()
        events = RearMedia.events(clips, trips, zone, LocalDate.now(zone))
        for (e in events) if (e.clipId !in eventArt) e.thumbPath?.let { thumb(e.clipId, it) }
        return events
    }

    private suspend fun thumb(clipId: String, path: String): ByteArray? {
        val raw = withTimeoutOrNull(2_000) { runCatching { container.repository.thumbnail(path) }.getOrNull() } ?: return null
        val tile = withContext(Dispatchers.Default) { MediaArt.decode(raw, MediaArt.TILE_SIDE * 2)?.let { MediaArt.tile(it) } } ?: return null
        eventArt[clipId] = tile
        return tile
    }

    /** A full item (title, words, artwork) for a media id the host hands back to us. */
    private fun itemFor(id: String?, query: String? = null): MediaItem {
        RearMedia.clipId(id)?.let { clip -> events.firstOrNull { it.clipId == clip }?.let { return RearMediaItems.event(it, null) } }
        RearMedia.status(id)?.let { line ->
            val c = container.connection
            return RearMediaItems.status(RearMedia.statusItems(c.connection.value, c.state.value).first { it.line == line }, this)
        }
        return RearMediaItems.camera(RearMedia.side(id) ?: RearMedia.sideForQuery(query), null, null)
    }

    private fun <T> future(block: suspend () -> T): ListenableFuture<T> {
        val f = SettableFuture.create<T>()
        scope.launch {
            try {
                f.set(block())
            } catch (e: CancellationException) {
                f.cancel(false)
                throw e
            } catch (e: Exception) {
                f.setException(e)
            }
        }
        return f
    }

    private inner class Callback : MediaLibrarySession.Callback {
        override fun onConnect(session: MediaSession, controller: MediaSession.ControllerInfo): MediaSession.ConnectionResult {
            val ok = controller.isTrusted || controller.packageName in TRUSTED || controller.packageName == packageName
            AppLog.i(TAG, "controller ${controller.packageName} trusted=${controller.isTrusted} → ${if (ok) "accepted" else "rejected"}")
            if (!ok) return MediaSession.ConnectionResult.reject()
            val commands = MediaSession.ConnectionResult.DEFAULT_SESSION_AND_LIBRARY_COMMANDS.buildUpon()
            for (c in CUSTOM) commands.add(c)
            return MediaSession.ConnectionResult.AcceptedResultBuilder(session).setAvailableSessionCommands(commands.build()).build()
        }

        override fun onCustomCommand(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
            customCommand: SessionCommand,
            args: Bundle,
        ): ListenableFuture<SessionResult> {
            if (CUSTOM.none { it.customAction == customCommand.customAction }) {
                return Futures.immediateFuture(SessionResult(SessionError.ERROR_NOT_SUPPORTED))
            }
            runAction(customCommand, controller.packageName)
            return Futures.immediateFuture(SessionResult(SessionResult.RESULT_SUCCESS))
        }

        override fun onGetLibraryRoot(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<MediaItem>> {
            rootLimit = params?.extras?.getInt(MediaConstants.EXTRAS_KEY_ROOT_CHILDREN_LIMIT, 4)?.takeIf { it > 0 } ?: 4
            val out = LibraryParams.Builder().setExtras(RearMediaItems.rootExtras()).build()
            return Futures.immediateFuture(LibraryResult.ofItem(RearMediaItems.root(), out))
        }

        override fun onGetChildren(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            parentId: String,
            page: Int,
            pageSize: Int,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> = future {
            LibraryResult.ofItemList(ImmutableList.copyOf(children(parentId, rootLimit)), params)
        }

        override fun onGetItem(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            mediaId: String,
        ): ListenableFuture<LibraryResult<MediaItem>> {
            val known = RearMedia.side(mediaId) != null || RearMedia.clipId(mediaId) != null || RearMedia.status(mediaId) != null
            if (!known) return Futures.immediateFuture(LibraryResult.ofError(SessionError.ERROR_BAD_VALUE))
            return Futures.immediateFuture(LibraryResult.ofItem(itemFor(mediaId), null))
        }

        override fun onAddMediaItems(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: MutableList<MediaItem>,
        ): ListenableFuture<MutableList<MediaItem>> =
            // A voice request has no media id, only a search query.
            Futures.immediateFuture(mediaItems.map { itemFor(it.mediaId.ifEmpty { null }, it.requestMetadata.searchQuery) }.toMutableList())

        override fun onPlaybackResumption(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            isForPlayback: Boolean,
        ): ListenableFuture<MediaSession.MediaItemsWithStartPosition> = Futures.immediateFuture(
            MediaSession.MediaItemsWithStartPosition(listOf(RearMediaItems.camera(RearMedia.ORDER.first(), null, null)), 0, 0),
        )
    }

    private var rootLimit = 4

    private companion object {
        const val TAG = "DttMedia"
        /** Pseudo stop code: live artwork made way for an "A800S live" view. */
        const val YIELDED = "yielded"
        val LOCK_CLIP = SessionCommand("dtt.a800s.LOCK_CLIP", Bundle.EMPTY)
        val SWITCH = SessionCommand("dtt.a800s.SWITCH_CAMERA", Bundle.EMPTY)
        val PHOTO = SessionCommand("dtt.a800s.PHOTO", Bundle.EMPTY)
        val MIC = SessionCommand("dtt.a800s.MIC", Bundle.EMPTY)
        val NOT_EVENT = SessionCommand("dtt.a800s.NOT_EVENT", Bundle.EMPTY)
        val CUSTOM = listOf(LOCK_CLIP, SWITCH, PHOTO, MIC, NOT_EVENT)

        /** Android Auto (phone projection). Other system controllers pass `isTrusted`. */
        val TRUSTED = setOf("com.google.android.projection.gearhead")
    }
}
