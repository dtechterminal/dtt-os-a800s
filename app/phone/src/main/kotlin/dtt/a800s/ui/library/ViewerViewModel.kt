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
import dtt.a800s.transfer.ClipTransfers
import dtt.a800s.transfer.Destination
import dtt.a800s.transfer.TransferItem
import dtt.a800s.transfer.TransferPath
import dtt.a800s.transfer.TransferStatus
import dtt.a800s.transfer.TransferWords
import dtt.a800s.ui.common.DeviceFiles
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
) {
    /** Cameras that can play, front first. */
    val playable: List<CameraSide> get() = clip?.let(ClipPlayback::sides).orEmpty()
    val locked: Boolean get() = clip?.protected == true
    /** km/h [positionMs] into the clip, from the GPS log; null: no fix with a speed at that time. */
    fun speedAt(positionMs: Long): Double? {
        val from = startS ?: return null
        val p = place?.takeIf { !it.parked } ?: return null
        return TrackGeo.at(p.segment, from + positionMs / 1000, SPEED_GAP_S)?.speed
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

/** The Viewer's player: which camera, the fetch, then the phone's copy to play. */
data class PlaybackUi(
    val side: CameraSide,
    /** The front low-res copy (preview quality, [ClipPlayback]). */
    val lowRes: Boolean,
    /** Fetching: the share fetched (null until the size is known). */
    val fraction: Float? = null,
    /** Ready: the phone's copy, made seekable. */
    val file: java.io.File? = null,
    /** Where to start, ms into the clip (a Performance result's run). */
    val startMs: Long = 0,
    val error: String? = null,
) {
    val fetching: Boolean get() = file == null && error == null
}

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
    private val atS: Double? = null,
    private val clock: () -> Instant = Instant::now,
    /** The phone's kept pictures and clip list; null: the pictures come from the camera (tests). */
    private val library: LibraryStore? = null,
) : ViewModel() {
    // Before init: its coroutines run at once and use these.
    private var playJob: Job? = null
    /** The camera has told about [clipId]; until then the clip shown is the one kept on the phone. */
    private var confirmed = false
    /** [confirmed], and the pictures are there as far as the camera has them. */
    private var loaded = false
    private var loading: Job? = null
    private var placing: Job? = null
    /** The time [placing] looks for or found: from, to (Unix seconds), parked. */
    private var placed: Triple<Long, Long, Boolean>? = null
    private val _ui = MutableStateFlow(ViewerUi(features = session.features.value))
    val ui: StateFlow<ViewerUi> = _ui.asStateFlow()
    private val _share = MutableSharedFlow<Pair<List<File>, String>>(extraBufferCapacity = 1)
    val share: SharedFlow<Pair<List<File>, String>> = _share.asSharedFlow()

    init {
        viewModelScope.launch { session.features.collect { f -> _ui.update { it.copy(features = f) } } }
        // What the phone kept of the clip, at once and also without the camera; the camera's answer replaces it.
        library?.let { l ->
            viewModelScope.launch {
                val kept = l.clips.load(session.paired.value?.cameraId)?.clips?.firstOrNull { it.id == clipId } ?: return@launch
                if (confirmed || _ui.value.gone) return@launch
                _ui.update { it.copy(clip = kept, startS = startOf(kept).epochSecond) }
                try {
                    pictures(kept)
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
        var found: Clip?
        var cursor: String? = null
        do {
            val page = repo.files(FileQuery(limit = 200, cursor = cursor))
            found = page.items.firstOrNull { it.id == clipId }
            cursor = page.nextCursor
        } while (found == null && cursor != null)
        if (found == null) {
            _ui.update { it.copy(clip = null, gone = true, retrying = false, message = "This clip is no longer on the camera") }
            return false
        }
        val clip = library?.clips?.withKnownLength(session.paired.value?.cameraId, found) ?: found
        confirmed = true
        _ui.update { it.copy(clip = clip, startS = startOf(clip).epochSecond, retrying = false) }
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
        _ui.update { it.copy(front = f ?: it.front, rear = r ?: it.rear) }
    }

    /**
     * Plays [side]: fetches its file to the phone if it isn't there yet (progress in
     * [PlaybackUi.fraction]), then [PlaybackUi.file] is ready for the player. Another call
     * replaces the one before. [fromMs]: where to start; null: where the screen was opened at.
     */
    fun play(side: CameraSide = CameraSide.FRONT, fullQuality: Boolean = false, fromMs: Long? = null) {
        val c = _ui.value.clip ?: return
        val cache = player ?: return
        val src = ClipPlayback.source(c, side, fullQuality) ?: return
        val growing = c.files.any { it.camera == side && it.growing }
        val startMs = (ClipPlayback.startS(fromMs?.let { it / 1000.0 } ?: atS, c.durationS) * 1000).toLong()
        playJob?.cancel()
        _ui.update { it.copy(playback = PlaybackUi(side, src.lowRes, startMs = startMs)) }
        playJob = viewModelScope.launch {
            try {
                cache.prepare(src, growing).collect { step ->
                    when (step) {
                        is PlayCache.Step.Fetching -> _ui.update { u -> u.copy(playback = u.playback?.copy(fraction = step.fraction)) }
                        is PlayCache.Step.Ready -> _ui.update { u ->
                            // A start past what the copy holds (a clip still being recorded) plays from 0.
                            val start = step.durationS?.let { d -> if (startMs >= d * 1000) 0L else startMs } ?: startMs
                            u.copy(playback = u.playback?.copy(file = step.file, fraction = 1f, startMs = start))
                        }
                    }
                }
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "play ${src.path}: ${e.message}")
                _ui.update { u -> u.copy(playback = u.playback?.copy(error = PlayCache.message(e))) }
            } catch (e: PlayCache.NotPlayable) {
                AppLog.w("DttLibrary", "play ${src.path}: ${e.message}")
                _ui.update { u -> u.copy(playback = u.playback?.copy(error = PlayCache.message(e))) }
            }
        }
    }

    /** The player failed on the phone's copy (its message), or the user closed it (null). */
    fun stopPlayback(error: String? = null) {
        playJob?.cancel()
        playJob = null
        _ui.update { u -> if (error == null) u.copy(playback = null) else u.copy(playback = u.playback?.copy(error = error, file = null)) }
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
            _ui.update { it.copy(busy = "Saving in the background", progress = 0f, message = TransferWords.IN_BACKGROUND) }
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
            is TransferStatus.Done -> if (s.destination == Destination.GALLERY) "Saved to the gallery" else "Saved to the phone"
            is TransferStatus.Failed -> TransferWords.failed(s.code)
            is TransferStatus.Cancelled -> TransferWords.CANCELLED
            else -> null
        }
        _ui.update { it.copy(busy = null, progress = null, message = message ?: it.message) }
        if (thenShare && s is TransferStatus.Done) _share.tryEmit(s.saved.mapNotNull { it.file } to "video/mp4")
    }

    /** Incident pack (API §9.3): one ZIP with the clip, signed manifests and a verification result. */
    fun incidentPack() {
        val c = _ui.value.clip ?: return
        val dir = files ?: return
        viewModelScope.launch {
            _ui.update { it.copy(busy = "Building the Incident pack", progress = null) }
            val file = File(dir.packs, packName(c.id))
            try {
                val pack = repo.buildIncidentPack(listOf(c.id), dir.sink(file))
                _ui.update { it.copy(busy = null, pack = pack) }
                if (pack.allVerified) _share.tryEmit(listOf(file) to "application/zip")
                else _ui.update { it.copy(message = "Verification failed: the pack was not shared") }
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "incident pack: ${e.message}")
                _ui.update { it.copy(busy = null, message = "Incident pack failed (${e.code})") }
            }
        }
    }

    fun notAnEvent() {
        val c = _ui.value.clip ?: return
        viewModelScope.launch {
            try {
                val r = repo.notAnEvent(listOf(c.id))
                val newId = r.moved[c.id]
                if (newId != null) {
                    clipId = newId
                    _ui.update { it.copy(message = "Moved back to normal clips; it can be overwritten") }
                    confirmed = false
                    loaded = false
                    load()
                } else {
                    _ui.update { it.copy(message = r.failed[c.id]?.message ?: "Couldn't unlock") }
                }
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "unlock: ${e.message}")
                _ui.update { it.copy(message = "Couldn't unlock (${e.code})") }
            }
        }
    }

    fun lock() {
        val c = _ui.value.clip ?: return
        viewModelScope.launch {
            try {
                val at = startOf(c).plusSeconds(((c.durationS ?: 60.0) / 2).toLong())
                repo.markMoment(at = at)
                _ui.update { it.copy(message = "Locking this clip, front and rear") }
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "lock: ${e.message}")
                _ui.update { it.copy(message = "Couldn't lock (${e.code})") }
            }
        }
    }

    fun messageShown() = _ui.update { it.copy(message = null) }

    companion object {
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
