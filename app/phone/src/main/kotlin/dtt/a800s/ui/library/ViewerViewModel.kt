package dtt.a800s.ui.library

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.IncidentPack
import dtt.a800s.camera.logic.ClipPlayback
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trOf
import dtt.a800s.transfer.ClipTransfers
import dtt.a800s.transfer.Destination
import dtt.a800s.transfer.TransferItem
import dtt.a800s.transfer.TransferPath
import dtt.a800s.transfer.TransferStatus
import dtt.a800s.transfer.TransferWords
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.takeWhile
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.io.File
import java.time.Instant
import java.time.ZoneId
import java.time.ZoneOffset

data class ViewerUi(
    val clip: Clip? = null,
    val front: ByteArray? = null,
    val rear: ByteArray? = null,
    val features: Set<Feature> = emptySet(),
    val busy: String? = null,
    val progress: Float? = null,
    val pack: IncidentPack? = null,
    val message: String? = null,
    val gone: Boolean = false,
    /** The camera did not answer for the clip; it is asked again until it does. */
    val retrying: Boolean = false,
    /** Where the clip was recorded, from the GPS logs (null: no fix near the clip's time). */
    val place: TrackGeo.ClipPlace? = null,
    /** The GPS logs were read and say nothing of the clip's place. */
    val noPlace: Boolean = false,
    /** When [clip] began, Unix seconds. */
    val startS: Long? = null,
    /** Not connected (A35): the clip loads once the camera is back. */
    val offline: OfflineNote? = null,
    /** Playing (or fetching to play) one camera of the clip; null: the thumbnails show. */
    val playback: PlaybackUi? = null,
    /** The clips of the same kind (video or photo) recorded before and after this one; null: none known. */
    val previous: Clip? = null,
    val next: Clip? = null,
) {
    /** Cameras that can play, front first. */
    val playable: List<CameraSide> get() = clip?.let(ClipPlayback::sides).orEmpty()
    val locked: Boolean get() = clip?.protected == true
    /**
     * km/h [positionMs] into the clip, from the GPS log, which has a fix a second: between two of
     * them in proportion, so the number moves with the video. Null: no fix with a speed at that time.
     */
    fun speedAt(positionMs: Long): Double? {
        val from = startS ?: return null
        val p = place?.takeIf { !it.parked } ?: return null
        return TrackGeo.speedAlong(p.segment, from + positionMs / 1000.0, SPEED_GAP_S)
    }

    /** Latitude and longitude [positionMs] into the clip, on its part of the trip; null when it has none (parked). */
    fun placeAt(positionMs: Long): Pair<Double, Double>? {
        val from = startS ?: return null
        return TrackGeo.along(place?.takeIf { !it.parked }?.segment.orEmpty(), from + positionMs / 1000.0)
    }

    /** "Not an event" moves EV and MK clips back to Normal (UI-8, API §9.2). */
    val canUnlock: Boolean get() = clip != null && (clip.type == "EV" || clip.type == "MK") && Feature.NOT_EVENT in features
    /** Lock a normal clip: mark the moment it was recorded (UI-8, API §9.1). */
    val canLock: Boolean get() = clip?.category == ClipCategory.NORMAL && Feature.MOMENTS in features
    val canPack: Boolean get() = clip?.hashed == true && Feature.INCIDENT in features
}

/** The stamp and the GPS log agree to about a second; further off, no speed is better than a wrong one. */
private const val SPEED_GAP_S = 2L

/**
 * The Viewer's player: which camera, the fetch, then what to play: the phone's copy ([file]), or a
 * clip that plays while it downloads ([stream]).
 */
data class PlaybackUi(
    val side: CameraSide,
    /** The front low-res copy (preview quality, [ClipPlayback]). */
    val lowRes: Boolean,
    /** The share fetched (null until the size is known). With [upgrading] that of the full-quality file. */
    val fraction: Float? = null,
    /** Ready: the phone's copy, made seekable. */
    val file: java.io.File? = null,
    /** Ready: plays while it downloads. */
    val stream: ClipStream? = null,
    /** The parts of the clip's time that are on the phone, 0 to 1 ([stream]). */
    val downloaded: List<ClosedFloatingPointRange<Float>> = emptyList(),
    /** The player has stopped to wait for bytes from the camera. */
    val stalled: Boolean = false,
    /** Why no more of [stream] comes at the moment, in words; what is here still plays. */
    val note: String? = null,
    /** The preview plays on while the full quality is fetched to take its place. */
    val upgrading: Boolean = false,
    /** Where to start, ms into the clip (a Performance result's run). */
    val startMs: Long = 0,
    val error: String? = null,
) {
    /** The player is on the screen. */
    val playing: Boolean get() = file != null || stream != null
    val fetching: Boolean get() = !playing && error == null
}

/** The full quality took the preview's place, or did not come; or nothing plays at all. */
internal fun playbackHaptic(before: PlaybackUi?, now: PlaybackUi?): HapticEvent? = when {
    now == null -> null
    now.error != null -> if (before?.error == null) HapticEvent.Error else null
    before?.upgrading != true || now.upgrading || !now.playing || now.side != before.side -> null
    else -> if (now.lowRes) HapticEvent.Error else HapticEvent.Success
}

/** Video that must be there before a clip that still downloads takes the place of the picture. */
private const val AHEAD_MS = 1_500L

/**
 * The same, before it takes the place of the preview, which plays on meanwhile: what the player
 * needs to start ([ClipDataSource.loadControl]). Each second more takes two or three to come.
 */
private const val AHEAD_OF_PREVIEW_MS = 700L

/**
 * The download begins this far ahead of a preview that plays: about what it takes until
 * [AHEAD_OF_PREVIEW_MS] is here. Begun where the preview is, it would have to catch up with it.
 */
private const val LEAD_MS = 1_000L

/** A preview that plays says where it is more often than this. */
private const val PLAYS_MS = 500L

/** Closer to the end than this the preview counts as played to its end. */
private const val AT_END_MS = 500L

/**
 * One clip (Viewer board): both cameras' thumbnails, and Play, which fetches one camera's file
 * into the phone's cache ([PlayCache]: the front low-res copy when the camera wrote one) and plays
 * it there. Opened from a Performance result ([atS], seconds into the clip), it plays the front
 * at once from the run.
 */
class ViewerViewModel(
    private var clipId: String,
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val files: DeviceFiles?,
    private val trips: TripsRepository? = null,
    /** The phone's zone; clip names follow the camera's ([zoneOf]). */
    private val phoneZone: () -> ZoneId = { ZoneId.systemDefault() },
    /** Save, Save to gallery and Share; null: saving is not offered (tests). */
    private val transfers: ClipTransfers? = null,
    /** Fetches files to play; null: Play is not offered (tests that don't play). */
    private val player: PlayCache? = null,
    /** Opened at this point of the clip (a Performance result's `clip_from_s`): plays the front from there. */
    private var atS: Double? = null,
    private val clock: () -> Instant = Instant::now,
    /** The phone's kept pictures and clip list; null: the pictures come from the camera (tests). */
    private val library: LibraryStore? = null,
) : ViewModel() {
    // Before init: its coroutines run at once and use these.
    private var playJob: Job? = null
    /** Where the player is, ms into the clip. */
    private val played = MutableStateFlow(0L)
    /** When that was last reported, ms on the phone's own clock: often while the player runs. */
    private var playedAt = 0L
    /** The camera has told about [clipId]; until then the clip shown is the one kept on the phone. */
    private var confirmed = false
    /** [confirmed], and the pictures are there as far as the camera has them. */
    private var loaded = false
    private var loading: Job? = null
    private var showing: Job? = null
    /** The camera's list from the newest clip on, as far as [find] read it; [seenAll]: to its end. */
    private var seen: List<Clip> = emptyList()
    private var seenAll = false
    /** The list the phone kept, for what [seen] does not reach. */
    private var kept: List<Clip> = emptyList()
    private var placing: Job? = null
    /** The time [placing] looks for or found: from, to (Unix seconds), parked. */
    private var placed: Triple<Long, Long, Boolean>? = null
    private val _ui = MutableStateFlow(ViewerUi(features = session.features.value))
    val ui: StateFlow<ViewerUi> = _ui.asStateFlow()
    private val _share = MutableSharedFlow<Pair<List<File>, String>>(extraBufferCapacity = 1)
    val share: SharedFlow<Pair<List<File>, String>> = _share.asSharedFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** What the user asked for is done or failed, to be felt; playing is [playbackHaptic]'s. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    init {
        viewModelScope.launch { session.features.collect { f -> _ui.update { it.copy(features = f) } } }
        // What the phone kept of the clip, at once and also without the camera; the camera's answer replaces it.
        library?.let { l ->
            viewModelScope.launch {
                kept = l.clips.load(session.paired.value?.cameraId)?.clips.orEmpty()
                besides()
                val here = kept.firstOrNull { it.id == clipId } ?: return@launch
                if (confirmed || _ui.value.gone) return@launch
                _ui.update { it.copy(clip = here, startS = startOf(here).epochSecond) }
                besides()
                try {
                    pictures(here)
                } catch (e: CameraApiException) {
                    AppLog.w("DttLibrary", "viewer pictures: ${e.message}")
                }
                if (!confirmed && session.connection.value is ConnectionState.Connected) _ui.value.clip?.let(::locate)
            }
        }
        // A35: asking the camera without a link only fails; load once it is up.
        viewModelScope.launch {
            session.connection.collect { c ->
                _ui.update { it.copy(offline = Offline.note(c)) }
                if (c is ConnectionState.Connected) _ui.value.playback?.stream?.retry()
                when {
                    c !is ConnectionState.Connected -> loading?.cancel()
                    _ui.value.gone || loading?.isActive == true -> Unit
                    !loaded -> load()
                    else -> _ui.value.clip?.let(::locate)
                }
            }
        }
    }

    /**
     * Asks the camera for the clip and its pictures. A link that drops for a moment fails a call
     * while the session still counts as connected, so this asks again until the camera answers.
     */
    private fun load() {
        loading?.cancel()
        loading = viewModelScope.launch {
            var failures = 0
            while (!loaded) {
                try {
                    if (!confirmed && !find()) return@launch
                    _ui.value.clip?.let { pictures(it) }
                    loaded = true
                } catch (e: CameraApiException) {
                    AppLog.w("DttLibrary", "viewer load: ${e.message}")
                    // Only a picture the camera refuses: the page does without it.
                    if (confirmed && e.code != ErrorCodes.NOT_CONNECTED) loaded = true
                    else {
                        _ui.update { it.copy(retrying = !confirmed) }
                        delay(RETRY_MS[minOf(failures++, RETRY_MS.lastIndex)])
                    }
                }
            }
            // Last: a large GPS log takes a minute or more to fetch, and the thumbnails must not wait for it.
            _ui.value.clip?.let(::locate)
        }
    }

    /** Finds the clip in the camera's list; false: it is gone. */
    private suspend fun find(): Boolean {
        var found: Clip? = null
        var cursor: String? = null
        val read = ArrayList<Clip>()
        do {
            val page = repo.files(FileQuery(limit = 200, cursor = cursor))
            read += page.items
            found = found ?: page.items.firstOrNull { it.id == clipId }
            cursor = page.nextCursor
            // The last of a page: the clip before it is on the next.
        } while (cursor != null && (found == null || found.id == read.last().id))
        seen = read
        seenAll = cursor == null
        if (found == null) {
            _ui.update { it.copy(clip = null, gone = true, retrying = false, message = tr("This clip is no longer on the camera")) }
            return false
        }
        val clip = library?.clips?.withKnownLength(session.paired.value?.cameraId, found) ?: found
        confirmed = true
        _ui.update { it.copy(clip = clip, startS = startOf(clip).epochSecond, retrying = false) }
        besides()
        if (atS != null && _ui.value.playback == null) play(CameraSide.FRONT)
        return true
    }

    /** The first frames of both cameras. */
    private suspend fun pictures(c: Clip) {
        suspend fun of(side: CameraSide): ByteArray? {
            val f = c.files.firstOrNull { it.camera == side && it.thumb } ?: return null
            return if (library != null) library.thumbs.jpeg(f) else repo.thumbnail(f.path)
        }
        val f = of(CameraSide.FRONT)
        val r = of(CameraSide.REAR)
        _ui.update { if (it.clip?.id == c.id) it.copy(front = f ?: it.front, rear = r ?: it.rear) else it }
    }

    /** Looks up the clips recorded just before and just after the one shown. */
    private fun besides() {
        val c = _ui.value.clip ?: return
        val last = seen.lastOrNull()
        val all = if (last == null) kept else if (seenAll) seen else seen + kept.filter { IN_TIME.compare(it, last) < 0 }
        val video = ClipPlayback.sides(c).isNotEmpty()
        val same = all.filter { it.id != c.id && ClipPlayback.sides(it).isNotEmpty() == video }
        _ui.update { u ->
            u.copy(
                previous = same.filter { IN_TIME.compare(it, c) < 0 }.maxWithOrNull(IN_TIME),
                next = same.filter { IN_TIME.compare(it, c) > 0 }.minWithOrNull(IN_TIME),
            )
        }
    }

    /** Shows the clip recorded after this one ([later]) or before it. While one plays, that one plays too, from the same camera. */
    fun step(later: Boolean) {
        val to = (if (later) _ui.value.next else _ui.value.previous) ?: return
        val side = _ui.value.playback?.side
        playJob?.cancel()
        playJob = null
        loading?.cancel()
        showing?.cancel()
        placing?.cancel()
        placed = null
        atS = null
        played.value = 0
        clipId = to.id
        val clip = library?.clips?.withKnownLength(session.paired.value?.cameraId, to) ?: to
        // One the camera has just listed needs no new listing, unless it grows or its neighbour is not in that list.
        confirmed = clip.files.none { it.growing } && seen.any { it.id == to.id } && (seenAll || seen.last().id != to.id)
        loaded = false
        _ui.update {
            ViewerUi(clip = clip, features = it.features, busy = it.busy, progress = it.progress, startS = startOf(clip).epochSecond, offline = it.offline)
        }
        besides()
        if (side != null) ClipPlayback.sides(clip).let { s -> if (side in s) side else s.firstOrNull() }?.let { play(it) }
        showing = viewModelScope.launch {
            try {
                pictures(clip)
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "viewer pictures: ${e.message}")
            }
        }
        if (session.connection.value is ConnectionState.Connected) {
            locate(clip)
            load()
        }
    }

    /**
     * Plays [side]: fetches its file to the phone if it isn't there yet, then [PlaybackUi.file] or
     * [PlaybackUi.stream] is ready for the player: a stream as soon as its first second and a half
     * is here. Another call replaces the one before; only the front preview plays on until its full
     * quality is ready, which then goes on where the preview is ([playerAt]). [fromMs]: where to
     * start; null: where the screen was opened at.
     */
    fun play(side: CameraSide = CameraSide.FRONT, fullQuality: Boolean = false, fromMs: Long? = null) {
        val c = _ui.value.clip ?: return
        val cache = player ?: return
        val src = ClipPlayback.source(c, side, fullQuality) ?: return
        val growing = c.files.any { it.camera == side && it.growing }
        val startMs = (ClipPlayback.startS(fromMs?.let { it / 1000.0 } ?: atS, c.durationS) * 1000).toLong()
        val preview = _ui.value.playback?.takeIf { it.playing && it.lowRes && it.side == side && !src.lowRes }
        playJob?.cancel()
        _ui.update { it.copy(playback = preview?.copy(upgrading = true, fraction = null) ?: PlaybackUi(side, src.lowRes, startMs = startMs)) }
        // A start past what the copy holds (a clip still being recorded) plays from 0.
        fun startIn(durationS: Double?) = durationS?.let { d -> if (startMs >= d * 1000) 0L else startMs } ?: startMs
        // After a preview: where that is by now; one that has ended starts where the full quality was asked for.
        fun startAfter(previewMs: Long, durationS: Double?) = if (durationS != null && previewMs >= durationS * 1000 - AT_END_MS) startIn(durationS) else previewMs
        if (preview != null) played.value = startMs
        playJob = viewModelScope.launch {
            try {
                val from = { if (preview == null) startMs else played.value + if (uptimeMs() - playedAt < PLAYS_MS) LEAD_MS else 0 }
                if (src.lowRes) ClipPlayback.source(c, side, fullQuality = true)?.let { full -> launch { cache.warm(full) } }
                cache.prepare(src, growing, from).collect { step ->
                    when (step) {
                        is PlayCache.Step.Fetching -> playback { copy(fraction = step.fraction) }
                        is PlayCache.Step.Ready -> playback { PlaybackUi(side, src.lowRes, fraction = 1f, file = step.file, startMs = if (preview != null) startAfter(played.value, step.durationS) else startIn(step.durationS)) }
                        // Beside the download, which goes on in prepare().
                        is PlayCache.Step.Streaming -> this@launch.launch {
                            launch { step.stream.state.collect { s -> playback { if (stream == step.stream) with(s) else copy(note = PlayCache.note(s)) } } }
                            try {
                                val start = if (preview != null) step.stream.ready(played.map { startAfter(it, step.durationS) }, AHEAD_OF_PREVIEW_MS)
                                else startIn(step.durationS).also { step.stream.ready(it, AHEAD_MS) }
                                playback { PlaybackUi(side, src.lowRes, stream = step.stream, startMs = start).with(step.stream.state.value) }
                            } catch (e: CameraApiException) {
                                failed(src, e)
                            }
                        }
                    }
                }
            } catch (e: CameraApiException) {
                failed(src, e)
            } catch (e: PlayCache.NotPlayable) {
                failed(src, e)
            }
        }
    }

    private fun uptimeMs() = System.nanoTime() / 1_000_000

    private fun PlaybackUi.with(s: ClipStream.State) = copy(fraction = s.share, downloaded = s.parts, note = PlayCache.note(s))

    private fun playback(change: PlaybackUi.() -> PlaybackUi) = _ui.update { it.copy(playback = (it.playback ?: return@update it).change()) }

    /** Nothing to play; a preview that waited for the full quality plays on. */
    private fun failed(src: ClipPlayback.Source, e: Exception) {
        AppLog.w("DttLibrary", "play ${src.path}: ${e.message}")
        _ui.update { u ->
            val pb = u.playback
            if (pb?.upgrading == true) u.copy(playback = pb.copy(upgrading = false, fraction = 1f, note = null), message = PlayCache.message(e))
            else u.copy(playback = pb?.copy(error = PlayCache.message(e), note = null))
        }
    }

    /** Where the player is, ms into the clip. */
    fun playerAt(ms: Long) {
        played.value = ms
        playedAt = uptimeMs()
    }

    /** The player waits for bytes ([waiting]), or has them again. */
    fun playerWaiting(waiting: Boolean) = playback { copy(stalled = waiting) }

    /** The player failed on the phone's copy (its message), or the user closed it (null). */
    fun stopPlayback(error: String? = null) {
        playJob?.cancel()
        playJob = null
        if (error == null) {
            _ui.update { it.copy(playback = null) }
        } else {
            playback {
                // The part it needed can no longer come from the camera: that says more than the player's error.
                val why = stream?.state?.value?.failure?.let(PlayCache::message)
                copy(error = why ?: error, file = null, stream = null, downloaded = emptyList(), stalled = false, note = null, upgrading = false)
            }
        }
    }

    /** The clip on the map: its part of the trip and the point to mark (PLAN §7: on the phone). Once per clip, again if that failed. */
    private fun locate(c: Clip) {
        val t = trips ?: return
        val from = startOf(c).epochSecond
        val to = from + (c.durationS ?: 60.0).toLong()
        val parked = c.category == ClipCategory.PARKING || c.reason == "parking"
        val time = Triple(from, to, parked)
        if (time == placed && (placing?.isActive == true || _ui.value.place != null || _ui.value.noPlace)) return
        placing?.cancel()
        placed = time
        placing = viewModelScope.launch {
            try {
                val place = t.placeOf(from, to, parked)
                _ui.update { it.copy(place = place, noPlace = place == null) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                AppLog.w("DttLibrary", "clip place: ${e.message}")
            }
        }
    }

    /** When the clip began: its name is the camera's local time (docs/CONTRACTS.md "Camera clock"). */
    private fun startOf(c: Clip): Instant = c.localTime.atZone(cameraZone()).toInstant()

    private fun cameraZone(): ZoneId = zoneOf(session.state.value?.device?.utcOffsetS, phoneZone(), clock())

    /**
     * Save to the phone (the app's folder) or to the gallery ([destination]): both cameras, or
     * one. On Android 14+ a save runs in the background service and carries on when the user
     * leaves the app; Share stays in the app ([dtt.a800s.transfer.TransferPolicy]).
     */
    fun save(side: CameraSide? = null, thenShare: Boolean = false, destination: Destination = Destination.PHONE) {
        val c = _ui.value.clip ?: return
        val t = transfers ?: return
        val request = t.newRequest(TransferItem.of(c, cameraZone(), side), if (thenShare) Destination.PHONE else destination)
        if (request.items.isEmpty()) return
        if (t.path(thenShare) == TransferPath.BACKGROUND_SERVICE && t.startInBackground(request)) {
            _ui.update { it.copy(busy = tr("Saving in the background"), progress = 0f, message = TransferWords.IN_BACKGROUND) }
            viewModelScope.launch {
                t.status.takeWhile { s -> s == null || s.requestId < request.id || (s.requestId == request.id && s is TransferStatus.Running) }
                    .collect { s -> if (s is TransferStatus.Running && s.requestId == request.id) show(s) }
                finish(t.status.value?.takeIf { it.requestId == request.id }, thenShare = false)
            }
            return
        }
        viewModelScope.launch {
            var last: TransferStatus? = null
            try {
                t.runner.run(request).collect { s ->
                    last = s
                    if (s is TransferStatus.Running) show(s)
                }
            } finally {
                if (last !is TransferStatus.Done && last !is TransferStatus.Failed) _ui.update { it.copy(busy = null, progress = null) }
            }
            finish(last, thenShare)
        }
    }

    private fun show(s: TransferStatus.Running) = _ui.update { it.copy(busy = TransferWords.busy(s), progress = s.fraction) }

    private fun finish(s: TransferStatus?, thenShare: Boolean) {
        val message = when (s) {
            is TransferStatus.Done -> if (s.destination == Destination.GALLERY) tr("Saved to the gallery") else tr("Saved to the phone")
            is TransferStatus.Failed -> TransferWords.failed(s.code)
            is TransferStatus.Cancelled -> TransferWords.CANCELLED
            else -> null
        }
        _ui.update { it.copy(busy = null, progress = null, message = message ?: it.message) }
        if (s is TransferStatus.Done) _outcomes.tryEmit(HapticEvent.Success) else if (s is TransferStatus.Failed) _outcomes.tryEmit(HapticEvent.Error)
        if (thenShare && s is TransferStatus.Done) _share.tryEmit(s.saved.mapNotNull { it.file } to "video/mp4")
    }

    /** Incident pack (API §9.3): one ZIP with the clip, signed manifests and a verification result. */
    fun incidentPack() {
        val c = _ui.value.clip ?: return
        val dir = files ?: return
        viewModelScope.launch {
            _ui.update { it.copy(busy = tr("Building the Incident pack"), progress = null) }
            val file = File(dir.packs, packName(c.id))
            try {
                val pack = repo.buildIncidentPack(listOf(c.id), dir.sink(file))
                _ui.update { it.copy(busy = null, pack = pack) }
                _outcomes.tryEmit(if (pack.allVerified) HapticEvent.Success else HapticEvent.Error)
                if (pack.allVerified) _share.tryEmit(listOf(file) to "application/zip")
                else _ui.update { it.copy(message = tr("Verification failed: the pack was not shared")) }
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "incident pack: ${e.message}")
                _ui.update { it.copy(busy = null, message = tr("Incident pack failed ({0})", e.code)) }
                _outcomes.tryEmit(HapticEvent.Error)
            }
        }
    }

    fun notAnEvent() {
        val c = _ui.value.clip ?: return
        viewModelScope.launch {
            try {
                val r = repo.notAnEvent(listOf(c.id))
                val newId = r.moved[c.id]
                _outcomes.tryEmit(if (newId != null) HapticEvent.Success else HapticEvent.Error)
                if (newId != null && clipId != c.id) {
                    // Another clip is shown by now.
                    _ui.update { it.copy(message = tr("Moved back to normal clips; it can be overwritten")) }
                } else if (newId != null) {
                    clipId = newId
                    _ui.update { it.copy(message = tr("Moved back to normal clips; it can be overwritten")) }
                    confirmed = false
                    loaded = false
                    load()
                } else {
                    _ui.update { it.copy(message = r.failed[c.id]?.message?.let(::trOf) ?: tr("Couldn't unlock")) }
                }
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "unlock: ${e.message}")
                _ui.update { it.copy(message = tr("Couldn't unlock ({0})", e.code)) }
                _outcomes.tryEmit(HapticEvent.Error)
            }
        }
    }

    fun lock() {
        val c = _ui.value.clip ?: return
        viewModelScope.launch {
            try {
                val at = startOf(c).plusSeconds(((c.durationS ?: 60.0) / 2).toLong())
                repo.markMoment(at = at)
                _ui.update { it.copy(message = tr("Locking this clip, front and rear")) }
                _outcomes.tryEmit(HapticEvent.Success)
            } catch (e: CameraApiException) {
                if (e.code == ErrorCodes.EVENT_SPACE_FULL) {
                    _ui.update { it.copy(message = tr("Not kept: no space left for event clips")) }
                    _outcomes.tryEmit(HapticEvent.Error)
                    return@launch
                }
                AppLog.w("DttLibrary", "lock: ${e.message}")
                _ui.update { it.copy(message = tr("Couldn't lock ({0})", e.code)) }
                _outcomes.tryEmit(HapticEvent.Error)
            }
        }
    }

    fun messageShown() = _ui.update { it.copy(message = null) }

    companion object {
        private val IN_TIME = compareBy<Clip>({ it.localTime }, { it.id })

        /** Between two tries for a camera that does not answer; the last one repeats. */
        private val RETRY_MS = longArrayOf(500, 1_000, 2_000, 5_000)

        /** The pack's file for a clip id (`Event/EV…`, API §8.1): the id's slash is not a folder here. */
        fun packName(clipId: String): String = "incident-" + clipId.replace(Regex("[^A-Za-z0-9._-]"), "-") + ".zip"

        /**
         * The zone the camera names clips in: its own offset ([cameraOffsetS]). While the phone's
         * zone has that offset [now] the phone's rules are used, which also know the offset a clip
         * from before a daylight-saving change was named in.
         */
        fun zoneOf(cameraOffsetS: Int?, phone: ZoneId, now: Instant): ZoneId = when (cameraOffsetS) {
            null, phone.rules.getOffset(now).totalSeconds, !in ZoneOffset.MIN.totalSeconds..ZoneOffset.MAX.totalSeconds -> phone
            else -> ZoneOffset.ofTotalSeconds(cameraOffsetS)
        }
    }
}
