package dtt.a800s.ui.system

import android.content.Intent
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.logic.ProblemReport
import dtt.a800s.camera.logic.ReportKind
import dtt.a800s.diag.AppLog
import dtt.a800s.diag.ReportSource
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trError
import dtt.a800s.ui.haptics.HapticEvent
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.time.Instant

/**
 * Settings › System › Report a problem (docs/DIAGNOSTICS.md): the owner writes what happened,
 * the app collects and redacts, the preview shows every file, then Save, Share or Open GitHub.
 * Nothing is uploaded by the app.
 */
class ReportViewModel(
    private val source: ReportSource,
    private val clock: () -> Instant = Instant::now,
    private val work: CoroutineDispatcher = Dispatchers.Default,
) : ViewModel() {

    sealed interface Phase {
        data object Edit : Phase
        data object Collecting : Phase
        class Preview(val report: ProblemReport.Report, val fileName: String) : Phase
        data class Failed(val message: String) : Phase
    }

    data class State(
        val kind: ReportKind = ReportKind.APP,
        val title: String = "",
        val description: String = "",
        val steps: String = "",
        val withCamera: Boolean = true,
        val cameraReady: Boolean = false,
        val phase: Phase = Phase.Edit,
        /** A one-line result: saved where, or what failed. */
        val note: String? = null,
    ) {
        val canCollect: Boolean get() = description.isNotBlank() && phase !is Phase.Collecting
    }

    private val _state = MutableStateFlow(State(cameraReady = source.cameraReady()))
    val state: StateFlow<State> = _state.asStateFlow()
    private val _outcomes = MutableSharedFlow<HapticEvent>(extraBufferCapacity = 4)
    /** The report is there or saved, or that failed, to be felt. */
    val outcomes: SharedFlow<HapticEvent> = _outcomes.asSharedFlow()
    private var job: Job? = null

    fun kind(k: ReportKind) = _state.update { it.copy(kind = k) }
    fun title(t: String) = _state.update { it.copy(title = t.take(200)) }
    fun description(t: String) = _state.update { it.copy(description = t.take(4000)) }
    fun steps(t: String) = _state.update { it.copy(steps = t.take(2000)) }
    fun withCamera(on: Boolean) = _state.update { it.copy(withCamera = on) }
    fun refreshCamera() = _state.update { it.copy(cameraReady = source.cameraReady()) }

    /** Collects and redacts; the preview follows. */
    fun collect() {
        val s = _state.value
        if (!s.canCollect) return
        _state.update { it.copy(phase = Phase.Collecting, note = null) }
        job = viewModelScope.launch {
            val phase = try {
                val inputs = source.collect(s.kind, s.title, s.description, s.steps, s.withCamera && s.cameraReady)
                val report = withContext(work) { ProblemReport.assemble(inputs, source.redaction()) }
                Phase.Preview(report, ProblemReport.fileName(clock()))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) {
                // UnsatisfiedLinkError included: without the redaction rules nothing may be shared.
                AppLog.e(TAG, "report failed", e)
                Phase.Failed(tr("Could not put the report together: {0}", e.javaClass.simpleName))
            }
            _state.update { it.copy(phase = phase) }
            _outcomes.tryEmit(if (phase is Phase.Preview) HapticEvent.Success else HapticEvent.Error)
        }
    }

    /** From the preview (or a failure) back to the words. */
    fun edit() {
        job?.cancel()
        _state.update { it.copy(phase = Phase.Edit, note = null) }
    }

    fun save() = preview { r, name ->
        val where = source.saveToDownloads(r, name)
        _state.update { it.copy(note = tr("Saved to {0}. Attach it to the issue.", where)) }
        _outcomes.tryEmit(HapticEvent.Success)
    }

    /** The share sheet intent, for the screen to start. */
    fun share(start: (Intent) -> Unit) = preview { r, name -> start(source.share(r, name)) }

    fun openGitHub() = preview { r, _ -> source.openUrl(r.url) }

    private fun preview(block: suspend (ProblemReport.Report, String) -> Unit) {
        val p = _state.value.phase as? Phase.Preview ?: return
        viewModelScope.launch {
            try {
                block(p.report, p.fileName)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                AppLog.w(TAG, "report action failed", e)
                _state.update { it.copy(note = tr("That did not work: {0}", e.message?.let(::trError) ?: e.javaClass.simpleName)) }
                _outcomes.tryEmit(HapticEvent.Error)
            }
        }
    }

    private companion object {
        const val TAG = "DttReport"
    }
}
