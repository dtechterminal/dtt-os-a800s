package dtt.a800s.ui.settings

import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.ClientInfo
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics

/** S9 *Paired phones*: who the camera accepts; remove one; *Forget all*. */
@Composable
fun PairedPhonesScreen(vm: PairedPhonesViewModel, back: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val haptics = rememberHaptics()
    val gate = rememberUserGate()
    var confirmRemove by remember { mutableStateOf<ClientInfo?>(null) }
    var confirmAll by remember { mutableStateOf(false) }
    LaunchedEffect(vm) {
        vm.outcomes.collect { haptics.perform(if (it == PhonesOutcome.DONE) HapticEvent.Success else HapticEvent.Error) }
    }

    SubScreen("Paired phones", back) {
        ui.message?.let { m ->
            Row(Modifier.padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(m, Modifier.weight(1f), color = MaterialTheme.colorScheme.onSurfaceVariant)
                TextButton(onClick = vm::messageShown) { Text("OK") }
            }
        }
        val clients = ui.clients
        when {
            clients == null && !ui.connected -> Text(
                "Connect to the camera to see the phones it accepts.",
                Modifier.padding(horizontal = 20.dp), color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            clients == null -> CircularWavyProgressIndicator(Modifier.padding(20.dp))
            else -> {
                SectionTitle("The camera accepts")
                CardGroup {
                    clients.forEach { c ->
                        InfoRow(
                            if (c.kind == "browser") DttIcons.Library else DttIcons.Link,
                            c.name + if (c.current) " (this phone)" else "",
                            describe(c),
                        ) {
                            if (!c.current) {
                                if (c.kid in ui.removing) {
                                    CircularWavyProgressIndicator()
                                } else {
                                    TextButton(
                                        onClick = { haptics.perform(HapticEvent.Press); confirmRemove = c },
                                        enabled = ui.connected && !ui.forgettingAll,
                                        modifier = Modifier.heightIn(min = 48.dp),
                                    ) { Text("Remove") }
                                }
                            }
                        }
                    }
                }
            }
        }
        SectionTitle("Lost a phone?")
        Text(
            if (ui.canRotate) {
                "Forget all removes every other phone and browser and changes the camera's Wi-Fi password. " +
                    "They must pair again. This phone stays paired."
            } else {
                "Forget all removes every other phone and browser. They must pair again; this phone stays paired. " +
                    "The Wi-Fi password stays the same. To change it too, choose Forget all on the camera (Phone, More, Phones, All)."
            },
            Modifier.padding(horizontal = 20.dp),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Button(
            onClick = { haptics.perform(HapticEvent.Press); confirmAll = true },
            enabled = ui.connected && !ui.forgettingAll,
            colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error, contentColor = MaterialTheme.colorScheme.onError),
            modifier = Modifier.padding(20.dp).fillMaxWidth().heightIn(min = 56.dp),
        ) { if (ui.forgettingAll) CircularWavyProgressIndicator() else Text("Forget all") }
    }

    confirmRemove?.let { c ->
        AlertDialog(
            onDismissRequest = { confirmRemove = null },
            title = { Text("Remove ${c.name}?") },
            text = { Text("The camera stops accepting it at once. It needs the camera's QR code and Approve button to pair again.") },
            confirmButton = {
                TextButton(onClick = { confirmRemove = null; gate.check("Remove ${c.name} from the camera") { vm.revoke(c) } }) { Text("Remove") }
            },
            dismissButton = { TextButton(onClick = { confirmRemove = null }) { Text("Cancel") } },
        )
    }
    if (confirmAll) {
        AlertDialog(
            onDismissRequest = { confirmAll = false },
            title = { Text("Forget all other phones?") },
            text = {
                Text(
                    if (ui.canRotate) "The camera's Wi-Fi password changes, and every other phone and browser must pair again."
                    else "Every other phone and browser must pair again. The camera's Wi-Fi password stays the same.",
                )
            },
            confirmButton = {
                TextButton(onClick = { confirmAll = false; gate.check("Forget all other phones") { vm.forgetAll() } }) { Text("Forget all") }
            },
            dismissButton = { TextButton(onClick = { confirmAll = false }) { Text("Cancel") } },
        )
    }
}

private fun describe(c: ClientInfo): String = buildList {
    add(if (c.kind == "browser") "Browser" else "Phone")
    c.createdAt?.let { add("paired ${Format.day(it.atZone(java.time.ZoneId.systemDefault()).toLocalDate())}") }
    if (!c.current) c.lastSeenAt?.let { add("last seen ${Format.day(it.atZone(java.time.ZoneId.systemDefault()).toLocalDate())}") }
}.joinToString(" · ")
