package dtt.a800s.ui.library

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.IncidentPack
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
import java.time.ZoneId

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
    /** Where the clip was recorded, from the GPS logs (null: no fix near the clip's time). */
    val place: TrackGeo.ClipPlace? = null,
    /** Not connected (A35): the clip loads once the camera is back. */
    val offline: OfflineNote? = null,
) {
    val locked: Boolean get() = clip?.protected == true
    /** "Not an event" moves EV and MK clips back to Normal (UI-8, API §9.2). */
    val canUnlock: Boolean get() = clip != null && (clip.type == "EV" || clip.type == "MK") && Feature.NOT_EVENT in features
    /** Lock a normal clip: mark the moment it was recorded (UI-8, API §9.1). */
    val canLock: Boolean get() = clip?.category == ClipCategory.NORMAL && Feature.MOMENTS in features
    val canPack: Boolean get() = clip?.hashed == true && Feature.INCIDENT in features
}

/**
 * One clip (Viewer board). Shows both cameras' thumbnails: playing the MP4s is not built yet (it
 * needs a player for files on the phone or streamed over the camera link; no network library).
 */
class ViewerViewModel(
    private var clipId: String,
    private val repo: CameraRepository,
    session: CameraSession,
    private val files: DeviceFiles?,
    private val trips: TripsRepository? = null,
    private val zone: () -> ZoneId = { ZoneId.systemDefault() },
    /** Save, Save to gallery and Share; null: saving is not offered (tests). */
    private val transfers: ClipTransfers? = null,
) : ViewModel() {
    private val _ui = MutableStateFlow(ViewerUi(features = session.features.value))
    val ui: StateFlow<ViewerUi> = _ui.asStateFlow()
    private val _share = MutableSharedFlow<Pair<List<File>, String>>(extraBufferCapacity = 1)
    val share: SharedFlow<Pair<List<File>, String>> = _share.asSharedFlow()

    init {
        viewModelScope.launch { session.features.collect { f -> _ui.update { it.copy(features = f) } } }
        // A35: asking the camera without a link only fails; load once it is up (again after a failed load).
        viewModelScope.launch {
            session.connection.collect { c ->
                _ui.update { it.copy(offline = Offline.note(c)) }
                if (c is ConnectionState.Connected && _ui.value.clip == null && !_ui.value.gone) load()
            }
        }
    }

    private fun load() {
        viewModelScope.launch {
            _ui.update { it.copy(message = null) }
            try {
                var cursor: String? = null
                var found: Clip? = null
                do {
                    val page = repo.files(FileQuery(limit = 200, cursor = cursor))
                    found = page.items.firstOrNull { it.id == clipId }
                    cursor = page.nextCursor
                } while (found == null && cursor != null)
                if (found == null) {
                    _ui.update { it.copy(gone = true, message = "This clip is no longer on the camera") }
                    return@launch
                }
                _ui.update { it.copy(clip = found) }
                locate(found)
                val f = found.files.firstOrNull { it.camera == CameraSide.FRONT && it.thumb }?.let { repo.thumbnail(it.path) }
                val r = found.files.firstOrNull { it.camera == CameraSide.REAR && it.thumb }?.let { repo.thumbnail(it.path) }
                _ui.update { it.copy(front = f, rear = r) }
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "viewer load: ${e.message}")
                _ui.update { it.copy(message = "Couldn't load the clip (${e.code})") }
            }
        }
    }

    /** The clip on the map: its part of the trip and the point to mark (PLAN §7: on the phone). */
    private suspend fun locate(c: Clip) {
        val all = runCatching { trips?.trips() }.getOrNull() ?: return
        val from = c.localTime.atZone(zone()).toEpochSecond()
        val to = from + (c.durationS ?: 60.0).toLong()
        _ui.update { it.copy(place = TrackGeo.clipPlace(all, from, to)) }
    }

    /**
     * Save to the phone (the app's folder) or to the gallery ([destination]): both cameras, or
     * one. On Android 14+ a save runs in the background service and carries on when the user
     * leaves the app; Share stays in the app ([dtt.a800s.transfer.TransferPolicy]).
     */
    fun save(side: CameraSide? = null, thenShare: Boolean = false, destination: Destination = Destination.PHONE) {
        val c = _ui.value.clip ?: return
        val t = transfers ?: return
        val request = t.newRequest(TransferItem.of(c, zone(), side), if (thenShare) Destination.PHONE else destination)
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
            val file = File(dir.packs, "incident-${c.id}.zip")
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
                val at = c.localTime.atZone(zone()).toInstant().plusSeconds(((c.durationS ?: 60.0) / 2).toLong())
                repo.markMoment(at = at)
                _ui.update { it.copy(message = "Locking this clip, front and rear") }
            } catch (e: CameraApiException) {
                AppLog.w("DttLibrary", "lock: ${e.message}")
                _ui.update { it.copy(message = "Couldn't lock (${e.code})") }
            }
        }
    }

    fun messageShown() = _ui.update { it.copy(message = null) }
}
