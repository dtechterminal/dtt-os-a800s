package dtt.a800s.ui.home

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.UpdateSource
import dtt.a800s.camera.logic.KnownSettings
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import java.time.Instant

data class HomeUi(
    val connection: ConnectionState = ConnectionState.NotPaired,
    val cameraName: String = "A800S",
    val state: CameraState? = null,
    val features: Set<Feature> = emptySet(),
    val recentEvents: List<Clip> = emptyList(),
    val update: UpdatePackage? = null,
    val weekDistanceM: Double? = null,
    val busy: Boolean = false,
)

class HomeViewModel(
    private val session: CameraSession,
    private val repo: CameraRepository,
    private val updates: UpdateSource,
    private val trips: TripsRepository?,
    nowMs: () -> Long,
    private val clock: () -> Instant = Instant::now,
) : ViewModel() {

    val picture = PictureController(session, repo, viewModelScope, nowMs).also { it.start() }

    private val extras = MutableStateFlow(HomeUi())
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages.asSharedFlow()

    val ui: StateFlow<HomeUi> = combine(session.connection, session.state, session.features, session.paired, extras) { c, s, f, p, x ->
        x.copy(connection = c, state = s, features = f, cameraName = p?.name ?: "A800S")
    }.stateIn(viewModelScope, SharingStarted.Eagerly, HomeUi())

    init {
        viewModelScope.launch {
            session.connection.collect { if (it is ConnectionState.Connected) refreshExtras() }
        }
        viewModelScope.launch {
            session.events.collect { e ->
                when (e) {
                    is CameraEvent.MomentMarked -> { _messages.tryEmit("Clip locked, front and rear"); refreshEvents() }
                    is CameraEvent.GSensor -> { _messages.tryEmit("Impact saved"); refreshEvents() }
                    is CameraEvent.NotEvent -> refreshEvents()
                    else -> Unit
                }
            }
        }
        viewModelScope.launch {
            session.events.filterIsInstance<CameraEvent.ClipSaved>().collect { if (it.category == "Photo") _messages.tryEmit("Photo saved") }
        }
    }

    private suspend fun refreshExtras() {
        refreshEvents()
        val pkg = runCatching { updates.latest() }.getOrNull()
        val current = session.state.value?.device?.osVersion
        extras.value = extras.value.copy(update = pkg?.takeIf { current == null || newer(it.version, current) })
        trips?.let { t ->
            val weekAgo = clock().minusSeconds(7 * 86_400)
            runCatching { t.trips() }.getOrNull()?.let { list ->
                extras.value = extras.value.copy(weekDistanceM = list.filter { it.start > weekAgo }.sumOf { it.distanceM })
            }
        }
    }

    private suspend fun refreshEvents() {
        val ev = runCatching {
            val e = repo.files(FileQuery(category = ClipCategory.EVENT, limit = 3)).items
            val p = repo.files(FileQuery(category = ClipCategory.PARKING, limit = 3)).items
            (e + p).sortedByDescending { it.localTime }.take(3)
        }.getOrNull() ?: return
        extras.value = extras.value.copy(recentEvents = ev)
    }

    /** The clip's camera thumbnail (Recent events row); null when the camera has none. */
    suspend fun thumbnail(c: Clip): ByteArray? = c.files.firstOrNull { it.thumb }?.let { f -> runCatching { repo.thumbnail(f.path) }.getOrNull() }

    fun setForeground(v: Boolean) = picture.setForeground(v)
    fun setSheetRaised(v: Boolean) = picture.setSheetRaised(v)
    fun setOnScreen(v: Boolean) = picture.setOnScreen(v)

    fun reconnect() = session.reconnect()

    fun takePhoto() = act("Photo") { repo.action(CameraAction.PHOTO) }

    /** Lock clip = Mark this moment (UI-8, API §9.1). */
    fun lockClip() = act("Lock clip") {
        repo.markMoment()
        _messages.tryEmit("Locking this moment…")
    }

    fun setMic(on: Boolean) = act("Mic") { KnownSettings.setAudio(repo, on) }

    private fun act(what: String, block: suspend () -> Unit) {
        viewModelScope.launch {
            try {
                block()
            } catch (e: CameraApiException) {
                _messages.tryEmit("$what failed: ${e.code}")
            }
        }
    }

    companion object {
        fun newer(candidate: String, current: String): Boolean {
            val a = candidate.split('.').map { it.toIntOrNull() ?: 0 }
            val b = current.split('.').map { it.toIntOrNull() ?: 0 }
            for (i in 0 until maxOf(a.size, b.size)) {
                val d = a.getOrElse(i) { 0 } - b.getOrElse(i) { 0 }
                if (d != 0) return d > 0
            }
            return false
        }
    }
}
