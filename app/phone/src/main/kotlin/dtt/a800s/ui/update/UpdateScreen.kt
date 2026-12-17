package dtt.a800s.ui.update

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Button
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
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
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.home.HomeViewModel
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

@Composable
fun UpdateScreen(vm: UpdateViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val st = ui.status
    SubScreen("Software update", onBack) {
        Column(Modifier.fillMaxWidth().padding(24.dp), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(16.dp)) {
            val busy = ui.sending != null || st?.state in setOf(UpdateState.RECEIVING, UpdateState.VERIFYING, UpdateState.INSTALLING, UpdateState.RESTARTING)
            Box(Modifier.size(160.dp), contentAlignment = Alignment.Center) {
                val pct = ui.sending ?: st?.progressPct?.let { it / 100f }
                if (busy && pct != null) {
                    CircularWavyProgressIndicator(progress = { pct }, modifier = Modifier.size(160.dp))
                    Text(Format.percent((pct * 100).toInt()), style = MaterialTheme.typography.headlineMedium)
                } else if (busy) {
                    CircularWavyProgressIndicator(Modifier.size(160.dp))
                }
            }
            val headline = when {
                ui.sending != null -> "Copying to the camera"
                st == null -> "Checking…"
                st.state == UpdateState.VERIFYING -> "The camera is checking the signature"
                st.state == UpdateState.VERIFIED -> "Ready to install ${st.stagedVersion}"
                st.state == UpdateState.INSTALLING -> "Installing"
                st.state == UpdateState.RESTARTING -> "Restarting the camera"
                st.state == UpdateState.FAILED -> "Update failed" + (st.code?.let { " ($it)" } ?: "")
                ui.pkg != null -> "Version ${ui.pkg?.version} is available"
                else -> "Up to date"
            }
            Text(headline, style = MaterialTheme.typography.headlineSmall)
            Text(
                when (st?.state) {
                    UpdateState.VERIFIED -> "Recording stops for about a minute while the camera restarts."
                    UpdateState.INSTALLING, UpdateState.RESTARTING -> "Keep the camera powered."
                    else -> "Recording continues while the update copies."
                },
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            ui.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            when {
                st?.state == UpdateState.VERIFIED -> Button(onClick = vm::install, modifier = Modifier.heightIn(min = 56.dp)) { Text("Install and restart") }
                ui.pkg != null && !busy -> Button(onClick = vm::send, modifier = Modifier.heightIn(min = 56.dp)) { Text("Copy to camera") }
            }
        }
        CardGroup {
            st?.let { InfoRow(null, "On the camera", "${it.currentVersion} · counter ${it.currentCounter}") }
            ui.pkg?.let { InfoRow(null, "Package", "${it.version} · ${Format.bytes(it.sizeBytes)} · release key ${it.releaseKeyId}" + if (it.signatureValid) " · signature OK" else " · BAD SIGNATURE") }
        }
    }
}
