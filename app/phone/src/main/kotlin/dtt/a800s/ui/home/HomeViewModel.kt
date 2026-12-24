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
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.logic.KnownSettings
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.i18n.tr
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.library.ThumbnailCache
import dtt.a800s.ui.trips.TripsRepository
import dtt.a800s.update.HomeUpdateCard
import dtt.a800s.update.UpdateCards
import dtt.a800s.update.Updates
import dtt.a800s.update.Versions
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
    /** Route guidance is switched on, so Navigation has its tile. */
    val guidance: Boolean = false,
    val recentEvents: List<Clip> = emptyList(),
    /** Camera or app update to show (README "Updates"). */
    val update: HomeUpdateCard? = null,
    val weekDistanceM: Double? = null,
    val busy: Boolean = false,
)

class HomeViewModel(
    private val session: CameraSession,
    private val repo: CameraRepository,
    private val updates: Updates?,
    private val trips: TripsRepository?,
    nowMs: () -> Long,
    private val clock: () -> Instant = Instant::now,
    /** The recent events' pictures; null: none (tests). */
    val thumbs: ThumbnailCache? = null,
    /** Waits until the Library's lists and pictures are in; false: the link went first ([dtt.a800s.ui.library.LibraryStore.quiet]). */
    private val quiet: suspend () -> Boolean = { true },
    routeGuidance: StateFlow<Boolean> = MutableStateFlow(false),
) : ViewModel() {

    val picture = PictureController(session, repo, viewModelScope, nowMs).also { it.start() }

    private val extras = MutableStateFlow(HomeUi())
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages.asSharedFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** The camera took or refused what the user asked for, to be felt. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    private val updateCard: kotlinx.coroutines.flow.Flow<HomeUpdateCard?> = updates?.let { u -> combine(u.record, u.progress) { r, p -> UpdateCards.home(r, p) } }
        ?: kotlinx.coroutines.flow.flowOf(null)

    val ui: StateFlow<HomeUi> = combine(
        combine(session.connection, session.state, session.features) { c, s, f -> Triple(c, s, f) },
        session.paired, extras, updateCard, routeGuidance,
    ) { (c, s, f), p, x, u, g ->
        x.copy(connection = c, state = s, features = f, guidance = g, cameraName = p?.name ?: "A800S", update = u)
    }.stateIn(viewModelScope, SharingStarted.Eagerly, HomeUi())

    /** "Install now" on the Home card: the user's tap installs the camera update. */
    fun installCameraUpdate() { updates?.installCamera() }

    init {
        viewModelScope.launch {
            session.connection.collect { if (it is ConnectionState.Connected) refreshExtras() }
        }
        viewModelScope.launch {
            session.events.collect { e ->
                when (e) {
                    is CameraEvent.MomentMarked -> { _messages.tryEmit(tr("Clip locked, front and rear")); refreshEvents() }
                    is CameraEvent.GSensor -> { _messages.tryEmit(if (e.clipIds.isEmpty()) tr("Impact not saved: no space left for event clips") else tr("Impact saved")); refreshEvents() }
                    is CameraEvent.NotEvent -> refreshEvents()
                    else -> Unit
                }
            }
        }
        viewModelScope.launch {
            session.events.filterIsInstance<CameraEvent.ClipSaved>().collect { if (it.category == "Photo") _messages.tryEmit(tr("Photo saved")) }
        }
    }

    private suspend fun refreshExtras() {
        refreshEvents()
        // The week's distance needs the GPS logs (tens of MB): not while the clips and pictures are on their way.
        if (quiet()) trips?.let { t ->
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

    fun setForeground(v: Boolean) = picture.setForeground(v)
    fun setSheetRaised(v: Boolean) = picture.setSheetRaised(v)
    fun setOnScreen(v: Boolean) = picture.setOnScreen(v)

    fun reconnect() = session.reconnect()

    fun takePhoto() = act({ tr("Photo failed: {0}", it) }) { repo.action(CameraAction.PHOTO) }

    /** Lock clip = Mark this moment (UI-8, API §9.1). */
    fun lockClip() = act({ tr("Lock clip failed: {0}", it) }) {
        repo.markMoment()
        _messages.tryEmit(tr("Locking this moment…"))
    }

    fun setMic(on: Boolean) = act({ tr("Mic failed: {0}", it) }, done = null) { KnownSettings.setAudio(repo, on) }

    /** [failed]: the message for an error code. [done]: null where the touch itself said it all (a switch). */
    private fun act(failed: (String) -> String, done: HapticEvent? = HapticEvent.Success, block: suspend () -> Unit) {
        viewModelScope.launch {
            try {
                block()
                done?.let(_outcomes::tryEmit)
            } catch (e: CameraApiException) {
                if (e.code == ErrorCodes.EVENT_SPACE_FULL) {
                    _messages.tryEmit(tr("Not kept: no space left for event clips"))
                    _outcomes.tryEmit(HapticEvent.Error)
                    return@launch
                }
                _outcomes.tryEmit(HapticEvent.Error)
                _messages.tryEmit(failed(e.code))
            }
        }
    }

    companion object {
        fun newer(candidate: String, current: String): Boolean = Versions.newer(candidate, current)
    }
}
