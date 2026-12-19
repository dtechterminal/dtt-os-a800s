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
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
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

    /** Save to the phone: both cameras, or one. */
    fun save(side: CameraSide? = null, thenShare: Boolean = false) {
        val c = _ui.value.clip ?: return
        val dir = files ?: return
        val chosen = c.files.filter { side == null || it.camera == side }
        viewModelScope.launch {
            val out = mutableListOf<File>()
            try {
                chosen.forEachIndexed { i, f ->
                    _ui.update { it.copy(busy = "Saving ${if (f.camera == CameraSide.FRONT) "front" else "rear"}", progress = i.toFloat() / chosen.size) }
                    val file = File(dir.downloads, f.name)
                    repo.download(f.path, dir.sink(file), if (file.exists()) file.length() else 0).collect { p ->
                        val frac = p.totalBytes?.takeIf { it > 0 }?.let { p.bytes.toFloat() / it } ?: 0f
                        _ui.update { it.copy(progress = (i + frac) / chosen.size) }
                    }
                    out += file
                }
                _ui.update { it.copy(busy = null, progress = null, message = "Saved to the phone") }
                if (thenShare) _share.tryEmit(out to "video/mp4")
            } catch (e: CameraApiException) {
                _ui.update { it.copy(busy = null, progress = null, message = "Save failed (${e.code})") }
            }
        }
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
                _ui.update { it.copy(message = "Couldn't lock (${e.code})") }
            }
        }
    }

    fun messageShown() = _ui.update { it.copy(message = null) }
}
