package dtt.a800s.ui.perf

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Feature
import dtt.a800s.camera.perf.LiveSample
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.camera.perf.PerfResult
import dtt.a800s.camera.perf.PerfState
import dtt.a800s.camera.perf.SpeedUnit
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import dtt.a800s.ui.haptics.HapticEvent
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlin.math.hypot
import kotlin.math.max

/** What the dashboard shows. */
data class DashboardUi(
    val connected: Boolean = false,
    /** The camera says it has Performance mode (hello `features`). */
    val available: Boolean = true,
    val state: PerfState? = null,
    val sample: LiveSample? = null,
    val settings: PerfSettings = PerfSettings(),
    val vehicle: Vehicle? = null,
    /** The newest result saved while this screen was open. */
    val last: PerfResult? = null,
    /** Lateral, longitudinal g over the last 2 s. */
    val gTrail: List<Pair<Double, Double>> = emptyList(),
    val peakG: Double = 0.0,
    val busy: Boolean = false,
) {
    val unit: SpeedUnit get() = settings.speedUnit
    val tone: PerfMath.Tone get() = state?.let(PerfMath::tone) ?: PerfMath.Tone.IDLE
    val word: String get() = state?.let(PerfMath::stateWord) ?: if (connected) tr("NOT AVAILABLE") else tr("NOT CONNECTED")
    val hint: String get() = when {
        !connected -> tr("Connect to the camera to time runs")
        !available -> tr("This camera has no Performance mode")
        else -> state?.let { PerfMath.stateHint(it, unit) } ?: ""
    }
    val armed: Boolean get() = state?.state in setOf(Perf.WAITING, Perf.ARMED, Perf.RUNNING, Perf.DONE)
    val testLabel: String get() = state?.test?.let(PerfMath::label) ?: tr("No test chosen")
}

/**
 * The Performance dashboard. While it exists it holds performance mode ([CameraSession.holdPerformance]),
 * so the camera streams live samples (API §17.2); results arrive as `performance_result` events.
 */
class PerformanceViewModel(
    private val session: CameraSession,
    private val repo: CameraRepository,
    private val store: PerfStore,
) : ViewModel() {
    private val extras = MutableStateFlow(DashboardUi())
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages.asSharedFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** A result was saved, or the camera refused something, to be felt. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()

    val ui: StateFlow<DashboardUi> = combine(session.connection, session.state, session.features, store.settings, extras) { c, s, f, set, x ->
        x.copy(
            connected = c is ConnectionState.Connected,
            available = f.isEmpty() || Feature.PERFORMANCE in f,
            state = s?.performance ?: x.state,
            settings = set,
            vehicle = store.vehicle,
        )
    }.stateIn(viewModelScope, SharingStarted.Eagerly, DashboardUi(settings = store.settings.value))

    init {
        session.holdPerformance(true)
        viewModelScope.launch {
            session.performance.collect { smp -> extras.update { it.withSample(smp) } }
        }
        viewModelScope.launch {
            session.events.filterIsInstance<CameraEvent.PerformanceResult>().collect { e ->
                runCatching { repo.performanceResult(e.resultId, 2).result }.onSuccess { r ->
                    extras.update { it.copy(last = r) }
                    _outcomes.tryEmit(HapticEvent.Success)
                }
            }
        }
    }

    private fun DashboardUi.withSample(s: LiveSample): DashboardUi {
        val g = (s.gLat ?: 0.0) to (s.gLong ?: 0.0)
        val trail = (gTrail + g).takeLast(TRAIL)
        return copy(sample = s, gTrail = trail, peakG = max(peakG, hypot(g.first, g.second)))
    }

    override fun onCleared() {
        session.holdPerformance(false)
    }

    fun arm() = act { repo.performanceArm(null) }

    fun cancel() = act { repo.performanceCancel() }

    fun speedReset() = act {
        repo.performanceSpeedReset()
        extras.update { it.copy(peakG = 0.0) }
    }

    fun setGpsMode(mode: String) = act { repo.setPerformanceGpsMode(mode) }

    fun setUnit(u: SpeedUnit) = store.update { it.copy(unit = u.wire) }

    fun setMirror(on: Boolean) = store.update { it.copy(hudMirror = on) }

    fun dismissLast() = extras.update { it.copy(last = null) }

    private fun act(block: suspend () -> Unit) {
        viewModelScope.launch {
            extras.update { it.copy(busy = true) }
            try {
                block()
            } catch (e: CameraApiException) {
                AppLog.w("DttPerf", "action: ${e.message}")
                _messages.tryEmit(PerfMath.errorText(e.code))
                _outcomes.tryEmit(HapticEvent.Error)
            } finally {
                extras.update { it.copy(busy = false) }
            }
        }
    }

    companion object {
        /** 2 s of samples at 10 Hz. */
        const val TRAIL = 20

        /** The constellation settings of §17.7 the camera accepts. */
        val GPS_MODES: Map<String, String>
            get() = linkedMapOf(
                "chip" to tr("As the chip comes"), "gps" to "GPS", "gps_glonass" to "GPS + GLONASS", "gps_bds" to "GPS + BeiDou",
                "gps_bds_glonass" to "GPS + BeiDou + GLONASS",
            )
    }
}
