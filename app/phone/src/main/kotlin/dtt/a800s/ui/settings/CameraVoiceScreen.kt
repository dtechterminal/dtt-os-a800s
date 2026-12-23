package dtt.a800s.ui.settings

import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.selectable
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.logic.VoiceChoice
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics

/** UI-13 *Camera voice*: the voice the camera speaks its warnings in. */
@Composable
fun CameraVoiceScreen(vm: CameraVoiceViewModel, back: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val haptics = rememberHaptics()
    val gate = rememberUserGate()
    LaunchedEffect(vm) {
        vm.outcomes.collect { haptics.perform(if (it == VoiceOutcome.DONE) HapticEvent.Success else HapticEvent.Error) }
    }

    SubScreen(tr("Camera voice"), back) {
        Text(
            tr("The camera speaks warnings, like a lost rear camera or a full card, through its own speaker. Your phone, your music and the car's speakers are never used."),
            Modifier.padding(horizontal = 20.dp),
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        ui.message?.let { m ->
            Row(Modifier.padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(m, Modifier.weight(1f), color = MaterialTheme.colorScheme.error)
                PressTextButton(onClick = vm::messageShown) { Text(tr("OK")) }
            }
        }
        when {
            !ui.connected -> Text(
                tr("Connect to the camera to change its voice."),
                Modifier.padding(horizontal = 20.dp), color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            !ui.supported -> Text(
                tr("This camera's software can't change its voice yet."),
                Modifier.padding(horizontal = 20.dp), color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            ui.status == null -> CircularWavyProgressIndicator(Modifier.padding(20.dp))
            else -> {
                val status = ui.status!!
                CardGroup {
                    ToggleRow(
                        DttIcons.Speaker, tr("Match the app's language"),
                        tr("English is built into the camera; other languages come from this app"),
                        ui.followApp, enabled = !ui.busy,
                    ) { on -> vm.setFollowApp(on) }
                }
                SectionTitle(tr("Voices"))
                CardGroup {
                    VoiceRow(
                        tr("{0} (built in)", status.builtin.label),
                        if (status.builtin.id == null) tr("Arrives with the camera's next software update") else tr("Stored on the camera"),
                        selected = ui.selected == VoiceChoice.BUILTIN, enabled = !ui.busy,
                    ) { haptics.perform(HapticEvent.Press); gate.check(tr("Change the camera's voice")) { vm.choose(VoiceChoice.BUILTIN) } }
                    ui.carried.forEach { p ->
                        VoiceRow(
                            p.label, tr("From this app; sent to the camera when chosen"),
                            selected = ui.selected == p.id, enabled = !ui.busy,
                        ) { haptics.perform(HapticEvent.Press); gate.check(tr("Change the camera's voice")) { vm.choose(p.id) } }
                    }
                }
                if (ui.carried.isEmpty()) {
                    Text(
                        tr("This version of the app carries no other voices."),
                        Modifier.padding(horizontal = 20.dp, vertical = 8.dp), color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                if (ui.busy) CircularWavyProgressIndicator(Modifier.padding(20.dp))
            }
        }
    }
}

@Composable
private fun VoiceRow(title: String, sub: String, selected: Boolean, enabled: Boolean, onClick: () -> Unit) {
    InfoRow(
        null, title, sub,
        modifier = Modifier.heightIn(min = 56.dp).selectable(selected = selected, enabled = enabled, role = Role.RadioButton, onClick = onClick),
    ) { RadioButton(selected = selected, onClick = null, enabled = enabled) }
}
