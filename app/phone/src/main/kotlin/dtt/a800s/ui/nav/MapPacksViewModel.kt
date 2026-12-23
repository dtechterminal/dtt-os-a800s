package dtt.a800s.ui.nav

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.nav.NavStatus
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.i18n.tr
import dtt.a800s.nav.MapIndexEntry
import dtt.a800s.nav.MapLibrary
import dtt.a800s.nav.MapLibraryState
import dtt.a800s.nav.MapSender
import dtt.a800s.nav.MapSenderState
import dtt.a800s.nav.MapTaken
import dtt.a800s.nav.NavText
import dtt.a800s.nav.PhoneMap
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.io.InputStream

data class MapPacksUi(
    val offline: OfflineNote? = null,
    val status: NavStatus? = null,
    val library: MapLibraryState = MapLibraryState(),
    val sender: MapSenderState = MapSenderState(),
    /** A file is being copied in. */
    val importing: Boolean = false,
    val busy: Boolean = false,
    val message: String? = null,
)

/** The maps on this phone and on the camera: import, download, send, remove. */
class MapPacksViewModel(
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val library: MapLibrary,
    private val sender: MapSender,
    private val pollMs: Long = NavViewModel.POLL_MS,
) : ViewModel() {
    private val _ui = MutableStateFlow(MapPacksUi(library = library.state.value, sender = sender.state.value))
    val ui: StateFlow<MapPacksUi> = _ui.asStateFlow()

    init {
        viewModelScope.launch { library.scan() }
        viewModelScope.launch { library.loadIndex() }
        viewModelScope.launch { library.state.collect { s -> _ui.update { it.copy(library = s) } } }
        viewModelScope.launch { session.connection.collect { c -> _ui.update { it.copy(offline = Offline.note(c), status = if (c is ConnectionState.Connected) it.status else null) } } }
        viewModelScope.launch {
            sender.state.collect { s ->
                val arrived = s.arrived != _ui.value.sender.arrived
                _ui.update { it.copy(sender = s) }
                if (arrived) refresh()
            }
        }
    }

    /** Asks the camera while the screen shows. While a map is sent, the sender's own progress is enough. */
    suspend fun watch() {
        session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged().collectLatest { up ->
            if (!up) return@collectLatest
            while (true) {
                if (_ui.value.sender.sending == null) refresh()
                delay(pollMs)
            }
        }
    }

    private suspend fun refresh() {
        try {
            val s = repo.navStatus()
            _ui.update { it.copy(status = s) }
        } catch (_: CameraApiException) {
            // Asked again in a moment.
        }
    }

    fun import(size: Long?, open: () -> InputStream?) {
        if (_ui.value.importing) return
        _ui.update { it.copy(importing = true, message = null) }
        viewModelScope.launch {
            val out = try {
                library.import(size, open)
            } finally {
                _ui.update { it.copy(importing = false) }
            }
            _ui.update { it.copy(message = taken(out)) }
        }
    }

    fun download(entry: MapIndexEntry) {
        if (_ui.value.library.download != null) return
        _ui.update { it.copy(message = null) }
        viewModelScope.launch {
            val out = library.download(entry)
            _ui.update { it.copy(message = taken(out)) }
        }
    }

    private fun taken(out: MapTaken): String = when (out) {
        is MapTaken.Ok -> tr("{0} is on this phone.", out.map.info.name)
        MapTaken.NotAMap -> tr("That file is not a map for this camera, or it is damaged.")
        MapTaken.WrongFile -> tr("The download is not the file the list promised. It was not kept.")
        MapTaken.TooLarge -> tr("That file is larger than the camera takes.")
        MapTaken.NoSpace -> tr("This phone has no room for the map.")
        is MapTaken.Failed -> tr("Couldn't get the map ({0}).", out.why)
    }

    fun send(map: PhoneMap) {
        val s = _ui.value.status
        if (s != null && !s.roomFor(map.info.id, map.info.bytes)) {
            _ui.update { it.copy(message = tr("The camera has no room left for this map. Remove another map from the camera first.")) }
            return
        }
        _ui.update { it.copy(message = null) }
        sender.send(map)
    }

    fun cancelSend() = sender.cancel()

    fun removeFromPhone(id: String) {
        viewModelScope.launch { library.remove(id) }
    }

    fun removeFromCamera(id: String) {
        if (_ui.value.busy) return
        _ui.update { it.copy(busy = true, message = null) }
        viewModelScope.launch {
            try {
                val s = repo.navRemovePack(id)
                _ui.update { it.copy(status = s) }
            } catch (e: CameraApiException) {
                _ui.update { it.copy(message = NavText.error(e)) }
            } finally {
                _ui.update { it.copy(busy = false) }
            }
        }
    }

    fun messageShown() {
        sender.messageShown()
        _ui.update { it.copy(message = null) }
    }
}
