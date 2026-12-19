package dtt.a800s.ui.update

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.UpdateSource
import dtt.a800s.camera.UpdateState
import dtt.a800s.camera.UpdateStatus
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.home.HomeViewModel
import dtt.a800s.ui.home.meterStroke
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class UpdateUi(
    val status: UpdateStatus? = null,
    val pkg: UpdatePackage? = null,
    val sending: Float? = null,
    val error: String? = null,
)

/** Update board (API §11): copy the signed package to the camera while it records, then install. */
class UpdateViewModel(
    private val repo: CameraRepository,
    private val updates: UpdateSource,
    session: CameraSession,
) : ViewModel() {
    private val _ui = MutableStateFlow(UpdateUi())
    val ui: StateFlow<UpdateUi> = _ui.asStateFlow()

    init {
        viewModelScope.launch { session.connection.collect { if (it is ConnectionState.Connected) refresh() } }
        // The camera reports update progress in its state; keep the status current from it.
        viewModelScope.launch {
            session.state.collect { s: CameraState? ->
                val u = s?.update ?: return@collect
                _ui.update { it.copy(status = it.status?.copy(state = u.state, progressPct = u.progressPct) ?: it.status) }
                if (u.state == UpdateState.IDLE) refresh()
            }
        }
    }

    private suspend fun refresh() {
        try {
            val st = repo.updateStatus()
            val p = runCatching { updates.latest() }.getOrNull()?.takeIf { HomeViewModel.newer(it.version, st.currentVersion) }
            _ui.update { it.copy(status = st, pkg = p) }
        } catch (e: CameraApiException) {
            _ui.update { it.copy(error = "Couldn't read update status (${e.code})") }
        }
    }

    fun send() {
        val p = _ui.value.pkg ?: return
        viewModelScope.launch {
            _ui.update { it.copy(sending = 0f, error = null) }
            try {
                repo.uploadUpdate(p).collect { t -> _ui.update { it.copy(sending = t.bytes.toFloat() / (t.totalBytes ?: p.sizeBytes).coerceAtLeast(1)) } }
                _ui.update { it.copy(sending = null) }
                refresh()
            } catch (e: CameraApiException) {
                _ui.update { it.copy(sending = null, error = if (e.code == "heat") "The camera is too hot to update. Try when it has cooled." else "Copy failed (${e.code})") }
            }
        }
    }

    fun install() {
        val sha = _ui.value.status?.stagedSha256 ?: return
        viewModelScope.launch {
            try {
                repo.installUpdate(sha)
            } catch (e: CameraApiException) {
                _ui.update { it.copy(error = if (e.code == "busy") "An event clip is being saved. Try again in a minute." else "Install failed (${e.code})") }
            }
        }
    }
}

/**
 * Update board: a loading blob while something runs, the step's headline, the copy as a big MB
 * figure over a wavy progress bar, and the five steps with done / current / next circles. The
 * board shows the copy in progress; the same layout covers "available", "ready to install" and the
 * camera's own install and restart.
 *
 * Copy differs from the board where the board claims what the camera doesn't report: step 4 doesn't
 * name a slot and step 5 doesn't promise a rollback (slot B isn't independent yet, PLAN §4).
 */
@Composable
fun UpdateScreen(vm: UpdateViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val st = ui.status
    val pkg = ui.pkg
    val s = MaterialTheme.colorScheme
    val busy = ui.sending != null || st?.state in setOf(UpdateState.RECEIVING, UpdateState.VERIFYING, UpdateState.INSTALLING, UpdateState.RESTARTING)
    val version = pkg?.version ?: st?.stagedVersion
    // 1 downloaded, 2 signature, 3 send, 4 install, 5 restart; the step under way (0: none).
    val step = when {
        ui.sending != null || st?.state == UpdateState.RECEIVING || st?.state == UpdateState.VERIFYING -> 3
        st?.state == UpdateState.VERIFIED -> 4
        st?.state == UpdateState.INSTALLING -> 4
        st?.state == UpdateState.RESTARTING -> 5
        pkg != null -> 3
        else -> 0
    }
    SubScreen("Update", onBack) {
        Column(Modifier.fillMaxWidth().padding(start = 24.dp, end = 24.dp, top = 16.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(22.dp)) {
            Column(Modifier.fillMaxWidth().padding(top = 8.dp), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(16.dp)) {
                if (busy) {
                    Spinner(Modifier.size(84.dp), s.primary)
                } else {
                    Box(Modifier.size(84.dp).clip(BlobShapes.Sunny).background(if (st?.state == UpdateState.FAILED) s.errorContainer else s.primary), contentAlignment = Alignment.Center) {
                        Icon(
                            if (st?.state == UpdateState.FAILED) BoardIcons.Close else if (pkg == null && step == 0) BoardIcons.Check else BoardIcons.PhoneUpdate,
                            contentDescription = null, tint = if (st?.state == UpdateState.FAILED) s.onErrorContainer else s.onPrimary, modifier = Modifier.size(36.dp),
                        )
                    }
                }
                val headline = when {
                    ui.sending != null || st?.state == UpdateState.RECEIVING -> "Sending to camera"
                    st == null -> "Checking…"
                    st.state == UpdateState.VERIFYING -> "The camera is checking it"
                    st.state == UpdateState.VERIFIED -> "Ready to install"
                    st.state == UpdateState.INSTALLING -> "Installing"
                    st.state == UpdateState.RESTARTING -> "Restarting the camera"
                    st.state == UpdateState.FAILED -> "Update failed" + (st.code?.let { " ($it)" } ?: "")
                    pkg != null -> "DTT OS ${pkg.version} is ready"
                    else -> "Up to date"
                }
                Txt(headline, style = Dt.style(28f, 500, width = 112, lineHeight = 1.2f), textAlign = TextAlign.Center, modifier = Modifier.semantics { heading() })
            }
            Progress(ui, st, pkg, version, busy)
            ui.error?.let { Txt(it, style = BoardText.rowSub, color = s.error) }
            when {
                st?.state == UpdateState.VERIFIED -> {
                    BigButton("Install and restart", vm::install, icon = BoardIcons.PhoneUpdate)
                }
                pkg != null && !busy && pkg.signatureValid -> BigButton("Send to camera", vm::send, icon = BoardIcons.Upload)
            }
            if (step > 0) Steps(step, pkg, st)
            else st?.let { Txt("DTT OS ${it.currentVersion} · counter ${it.currentCounter}", style = BoardText.rowSub, color = s.onSurfaceVariant, textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth()) }
        }
    }
}

/** The board's `.ld` loader: the cookie blob turning once every 6.4 s. */
@Composable
private fun Spinner(modifier: Modifier, color: Color) {
    val turn by rememberInfiniteTransition(label = "loader").animateFloat(
        0f, 360f, infiniteRepeatable(tween(6_400, easing = LinearEasing), RepeatMode.Restart), label = "turn",
    )
    Box(modifier.semantics { contentDescription = "Working" }.rotate(turn).clip(BlobShapes.Cookie).background(color))
}

/** The big "3.6 of 6.2 MB" over the wavy bar while copying; the camera's percentage while it works. */
@Composable
private fun Progress(ui: UpdateUi, st: UpdateStatus?, pkg: UpdatePackage?, version: String?, busy: Boolean) {
    val s = MaterialTheme.colorScheme
    val frac = ui.sending ?: st?.progressPct?.takeIf { busy }?.let { it / 100f }
    val note = when (st?.state) {
        UpdateState.VERIFIED -> "Recording stops for about a minute while the camera restarts."
        UpdateState.INSTALLING, UpdateState.RESTARTING -> "Keep the camera powered."
        else -> if (busy) "keep the camera powered" else "Recording continues while it copies."
    }
    if (frac == null) {
        if (version != null || st?.state == UpdateState.VERIFIED) {
            Txt(listOfNotNull(version?.let { "DTT OS $it" }, pkg?.let { Format.bytes(it.sizeBytes) }, note).joinToString(" · "), style = BoardText.rowSub, color = s.onSurfaceVariant)
        }
        return
    }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            val size = pkg?.sizeBytes
            val big = if (size != null) String.format(LocalConfiguration.current.locales[0], "%.1f", frac * size / 1_000_000.0) else "${(frac * 100).toInt()}"
            val small = if (size != null) "of ${Format.bytes(size)}" else "%"
            Txt(big, style = Dt.style(56f, 750, width = 122, lineHeight = 1f, tracking = -0.01f, tabular = true), modifier = Modifier.alignByBaseline())
            Txt(small, style = Dt.style(16f, 600), color = s.onSurfaceVariant, modifier = Modifier.alignByBaseline())
        }
        LinearWavyProgressIndicator(
            progress = { frac },
            modifier = Modifier.fillMaxWidth().height(14.dp),
            color = s.primary,
            trackColor = s.secondaryContainer,
            stroke = meterStroke(),
            trackStroke = meterStroke(),
            gapSize = 4.dp,
            stopSize = 4.dp,
            amplitude = { 0.6f },
            wavelength = 30.dp,
        )
        Txt(listOfNotNull(version?.let { "DTT OS $it" }, note).joinToString(" · "), style = BoardText.rowSub, color = s.onSurfaceVariant)
    }
}

/** The five steps: done (primary with a check), current (primaryContainer, ringed), next (grey number). */
@Composable
private fun Steps(current: Int, pkg: UpdatePackage?, st: UpdateStatus?) {
    val s = MaterialTheme.colorScheme
    val mono = Dt.style(12f).copy(fontFamily = FontFamily.Monospace)
    data class Step(val title: String, val sub: String?, val subStyle: androidx.compose.ui.text.TextStyle? = null)
    val steps = listOf(
        Step("Downloaded on your phone", pkg?.let { "DTT OS ${it.version} · ${Format.bytes(it.sizeBytes)}" }),
        Step(
            if (pkg?.signatureValid == false) "Signature not valid" else "Signature verified",
            pkg?.let { "ed25519 · ${it.releaseKeyId.take(4)}…${it.releaseKeyId.takeLast(4)} · counter ${it.counter}" },
            mono,
        ),
        Step("Sending to camera", if (st?.state == UpdateState.VERIFYING) "the camera checks the signature" else "over the app-only Wi-Fi link"),
        Step("Install", "the camera keeps recording until the restart"),
        Step("Restart and confirm", if (pkg?.restart == "service") "only the camera's services restart" else "the camera restarts"),
    )
    val line = s.outlineVariant
    Box(
        Modifier.drawBehind {
            // The board's rail: 2 dp at x 13, from the first circle's middle to the last one's.
            drawRect(line, Offset(13.dp.toPx(), 14.dp.toPx()), Size(2.dp.toPx(), size.height - 40.dp.toPx()))
        },
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(20.dp)) {
            steps.forEachIndexed { i, step ->
                val n = i + 1
                val done = n < current
                val now = n == current
                Row(horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                    val (bg, fg) = when {
                        done -> s.primary to s.onPrimary
                        now -> s.primaryContainer to s.onPrimaryContainer
                        else -> s.surfaceContainerHighest to s.onSurfaceVariant
                    }
                    Box(
                        Modifier.size(28.dp).then(if (now) Modifier.border(2.dp, s.primary, CircleShape) else Modifier)
                            .clip(CircleShape).background(bg),
                        contentAlignment = Alignment.Center,
                    ) {
                        if (done) Icon(BoardIcons.Check, contentDescription = null, tint = fg, modifier = Modifier.size(16.dp))
                        else Txt("$n", style = Dt.style(13f, 700), color = fg)
                    }
                    Column(Modifier.semantics(mergeDescendants = true) { stateDescription = if (done) "Done" else if (now) "In progress" else "Next" }) {
                        Txt(step.title, style = Dt.style(15f, if (now) 700 else 500))
                        step.sub?.let { Txt(it, style = step.subStyle ?: BoardText.rowSub, color = s.onSurfaceVariant) }
                    }
                }
            }
        }
    }
}
