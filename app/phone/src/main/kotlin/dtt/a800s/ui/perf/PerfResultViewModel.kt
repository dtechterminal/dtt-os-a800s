package dtt.a800s.ui.perf

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfExport
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.camera.perf.PerfResultDetail
import dtt.a800s.camera.perf.SpeedUnit
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import dtt.a800s.ui.haptics.HapticEvent
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File

data class ResultUi(
    val detail: PerfResultDetail? = null,
    val settings: PerfSettings = PerfSettings(),
    val vehicle: Vehicle? = null,
    val loading: Boolean = true,
    val error: String? = null,
    val busy: Boolean = false,
    val deleted: Boolean = false,
    /** Not connected (A35): the result loads once the camera is back. */
    val offline: OfflineNote? = null,
) {
    val unit: SpeedUnit get() = settings.speedUnit

    /** Speed marks reached in the run (every 20 km/h or 10 mph). */
    val speedSplits: List<PerfMath.Split>
        get() {
            val d = detail ?: return emptyList()
            if (d.result.kind == Perf.LAP) return emptyList()
            val decel = d.result.kind == Perf.DECEL
            return PerfMath.speedSplits(d.trace, PerfMath.speedMarks(d.trace, unit, decel), unit, decel)
        }

    /** The drag-strip timeslip, for distance tests. */
    val timeslip: List<PerfMath.Split>
        get() {
            val d = detail ?: return emptyList()
            val end = d.result.test?.endDistanceM ?: return emptyList()
            return PerfMath.distanceSplits(d.trace, PerfMath.TIMESLIP_M.filter { it <= end + 0.01 })
        }

    val power: PerfMath.PowerEstimate?
        get() {
            val d = detail ?: return null
            val v = vehicle ?: return null
            if (d.result.kind != Perf.ACCEL) return null
            return PerfMath.power(d.trace, v.physics())
        }

    val levelTime: Double? get() = detail?.result?.takeUnless { PerfMath.isLevel(it, settings.slopeLimitPct) }?.let(PerfMath::levelTime)

    val qualityNotes: List<String> get() = detail?.result?.qualityNotes?.map(PerfMath::noteText).orEmpty()
}

/** A file to hand to the share sheet. */
data class ShareFile(val file: File, val mime: String)

/** One saved result (§17.6): the full trace, laps and clips; share, export and delete. */
class PerfResultViewModel(
    private val id: String,
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val store: PerfStore,
    /** Where exports are written before sharing (the FileProvider's `perf/` cache folder). */
    private val exportDir: File,
) : ViewModel() {
    private val state = MutableStateFlow(ResultUi(settings = store.settings.value, vehicle = store.vehicle))
    private val _share = MutableSharedFlow<ShareFile>(extraBufferCapacity = 1)
    val share: SharedFlow<ShareFile> = _share.asSharedFlow()
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages.asSharedFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** An export, a delete or the reference lap is done or failed, to be felt. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    val ui: StateFlow<ResultUi> = combine(state, store.settings, store.vehicles) { s, set, _ -> s.copy(settings = set, vehicle = store.vehicle) }
        .stateIn(viewModelScope, SharingStarted.Eagerly, state.value)

    init {
        viewModelScope.launch {
            // A35: no spinner without a link; load on the first connection, again after a failed load.
            session.connection.collect { c ->
                val note = Offline.note(c)
                state.update { it.copy(offline = note, loading = if (note != null) false else it.loading) }
                if (c is ConnectionState.Connected && state.value.detail == null) {
                    state.update { it.copy(loading = true, error = null) }
                    load()
                }
            }
        }
    }

    suspend fun load() {
        try {
            val d = repo.performanceResult(id, MAX_POINTS)
            state.update { it.copy(detail = d, loading = false, error = null) }
        } catch (e: CameraApiException) {
            AppLog.w("DttPerf", "result: ${e.message}")
            state.update { it.copy(loading = false, error = if (e.code == "not_found") tr("This result is no longer on the camera.") else PerfMath.errorText(e.code)) }
        }
    }

    fun export(format: PerfExport) = act {
        val text = repo.exportPerformanceResult(id, format)
        val f = withContext(Dispatchers.IO) {
            exportDir.mkdirs()
            File(exportDir, "performance-$id.${format.extension}").apply { writeText(text) }
        }
        _share.tryEmit(ShareFile(f, format.mime))
    }

    fun delete() = act {
        repo.deletePerformanceResult(id)
        state.update { it.copy(deleted = true) }
    }

    /** Compares the running lap delta with lap [n] of this session (§17.5). */
    fun useAsReference(n: Int) = act {
        repo.lapReferenceSet(id, n)
        _messages.tryEmit(tr("Lap {0} is now the reference", n))
    }

    private fun act(block: suspend () -> Unit) {
        viewModelScope.launch {
            state.update { it.copy(busy = true) }
            try {
                block()
                _outcomes.tryEmit(HapticEvent.Success)
            } catch (e: CameraApiException) {
                AppLog.w("DttPerf", "result action: ${e.message}")
                _messages.tryEmit(PerfMath.errorText(e.code))
                _outcomes.tryEmit(HapticEvent.Error)
            } finally {
                state.update { it.copy(busy = false) }
            }
        }
    }

    companion object {
        const val MAX_POINTS = 2000
    }
}
