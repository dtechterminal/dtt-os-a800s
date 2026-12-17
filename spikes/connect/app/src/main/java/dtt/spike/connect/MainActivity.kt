@file:OptIn(ExperimentalMaterial3Api::class)

package dtt.spike.connect

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.OutlinedSecureTextField
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.LifecycleEventObserver
import dtt.spike.connect.logic.Attempt
import dtt.spike.connect.logic.CAMERA_SSID_PATTERN
import dtt.spike.connect.logic.JV
import dtt.spike.connect.logic.Outcome
import dtt.spike.connect.logic.Security
import dtt.spike.connect.logic.SsidMatch
import dtt.spike.connect.logic.Steps
import dtt.spike.connect.logic.WifiMath

class MainActivity : ComponentActivity() {
    private val vm: SpikeViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        lifecycle.addObserver(LifecycleEventObserver { _, event -> vm.onLifecycle(event.name) })
        setContent {
            val dark = isSystemInDarkTheme()
            val ctx = LocalContext.current
            val scheme = when {
                Build.VERSION.SDK_INT >= 31 && dark -> dynamicDarkColorScheme(ctx)
                Build.VERSION.SDK_INT >= 31 -> dynamicLightColorScheme(ctx)
                dark -> darkColorScheme()
                else -> lightColorScheme()
            }
            MaterialTheme(colorScheme = scheme) {
                SpikeScreen(vm, onShare = ::share, onCopy = ::copy)
            }
        }
    }

    private fun share(text: String) {
        val send = Intent(Intent.ACTION_SEND)
            .setType("text/plain")
            .putExtra(Intent.EXTRA_SUBJECT, "A800S connection spike: ${Build.MANUFACTURER} ${Build.MODEL}")
            .putExtra(Intent.EXTRA_TEXT, text)
        startActivity(Intent.createChooser(send, "Share report"))
    }

    private fun copy(text: String) {
        getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText("A800S connection spike report", text))
        if (Build.VERSION.SDK_INT < 33) Toast.makeText(this, "Report copied", Toast.LENGTH_SHORT).show()
    }
}

private data class StepDef(val id: String, val title: String, val what: String, val run: (SpikeViewModel) -> Unit)

private val STEPS = listOf(
    StepDef(
        Steps.BASELINE, "2. Baseline: SSID-only request, not paired",
        "Does this phone ask the user for an app-only Wi-Fi request? When the system dialog appears, " +
            "tap Cancel. Do not connect: an approval would be remembered and spoil steps 6–7.",
    ) { it.runBaseline() },
    StepDef(
        Steps.PAIR, "3. Pair with Companion Device Manager",
        "Opens the system pairing dialog filtered by the name pattern (Location must be on). Choose " +
            "the test AP and allow. The association stores the AP's BSSID.",
    ) { },
    StepDef(
        Steps.PINNED, "4. Request pinned to the paired AP (SSID + BSSID)",
        "The D10 path. Don't touch the phone. If a dialog appears anyway, approve it and record that it " +
            "appeared. Then checks the gateway, the internet on the default network, and the hold.",
    ) { it.runPinned() },
    StepDef(
        Steps.REPEAT, "5. Release and re-request, 3 times",
        "Measures the time to connect again after a release, and whether any repeat prompts.",
    ) { it.runRepeat() },
    StepDef(
        Steps.SSID1, "6. SSID-only request after pairing (1st)",
        "AOSP applies the CDM bypass only to BSSID-pinned requests. If a dialog appears, choose the AP " +
            "and tap Connect.",
    ) { it.runSsidOnly(Steps.SSID1) },
    StepDef(
        Steps.SSID2, "7. SSID-only request again (2nd)",
        "Checks the system's remembered approval from step 6 (Android 13+ matches it by SSID and security).",
    ) { it.runSsidOnly(Steps.SSID2) },
    StepDef(
        Steps.BACKGROUND, "8. Optional: background hold, 60 s",
        "Pinned request; once it says 'holding', press Home and come back after about a minute. Shows " +
            "whether the app-only link survives while the app is in the background.",
    ) { it.runBackground() },
)

@Composable
private fun SpikeScreen(vm: SpikeViewModel, onShare: (String) -> Unit, onCopy: (String) -> Unit) {
    @Suppress("UNUSED_VARIABLE")
    val tick = vm.rev // recompose whenever the session changes
    val chooser = rememberLauncherForActivityResult(ActivityResultContracts.StartIntentSenderForResult()) {
        vm.onChooserResult(it.resultCode, it.data)
    }
    Scaffold(topBar = { TopAppBar(title = { Text("A800S connection spike") }) }) { padding ->
        Column(
            Modifier
                .padding(padding)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            SetupCard(vm)
            DeviceCard(vm)
            for (s in STEPS) {
                StepCard(vm, s) {
                    if (s.id == Steps.PAIR) {
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Button(enabled = vm.running == null, onClick = {
                                vm.associate { sender -> chooser.launch(IntentSenderRequest.Builder(sender).build()) }
                            }) { Text("Pair") }
                            OutlinedButton(enabled = vm.running == null, onClick = vm::removeAssociations) {
                                Text("Remove pairings")
                            }
                        }
                    } else {
                        Button(enabled = vm.running == null, onClick = { s.run(vm) }) { Text("Run") }
                    }
                }
            }
            ReportCard(vm, onShare, onCopy)
            LogCard(vm)
        }
    }
}

@Composable
private fun SectionCard(title: String, content: @Composable () -> Unit) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            content()
        }
    }
}

@Composable
private fun SetupCard(vm: SpikeViewModel) {
    SectionCard("Test access point") {
        Text(
            "Use a 5 GHz AP that is NOT the Wi-Fi this phone is on (a second router, travel router or " +
                "another phone's 5 GHz hotspot). Keep the phone on its own Wi-Fi.",
            style = MaterialTheme.typography.bodySmall,
        )
        OutlinedTextField(vm.ssid, vm::onSsidChange, Modifier.fillMaxWidth(), label = { Text("SSID (exact)") }, singleLine = true)
        SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
            Security.entries.forEachIndexed { i, sec ->
                SegmentedButton(
                    selected = vm.security == sec,
                    onClick = { vm.security = sec },
                    shape = SegmentedButtonDefaults.itemShape(i, Security.entries.size),
                ) { Text(sec.name) }
            }
        }
        if (vm.security != Security.OPEN) {
            OutlinedSecureTextField(
                state = vm.passphraseState,
                modifier = Modifier.fillMaxWidth(),
                label = { Text("Passphrase (never included in the report)") },
            )
        }
        OutlinedTextField(
            vm.cdmPattern, vm::onPatternChange, Modifier.fillMaxWidth(),
            label = { Text("CDM name pattern (regex)") }, singleLine = true,
            supportingText = {
                Text(
                    SsidMatch.patternProblem(vm.cdmPattern)
                        ?: (if (SsidMatch.isAnchored(vm.cdmPattern)) "" else "Not anchored: CDM matches it anywhere in the SSID. ") +
                        "Camera: $CAMERA_SSID_PATTERN",
                )
            },
        )
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Switch(vm.singleDevice, { vm.singleDevice = it })
            Text("Single-device pairing dialog (setSingleDevice)")
        }
        OutlinedTextField(
            vm.gatewayUrl, { vm.gatewayUrl = it }, Modifier.fillMaxWidth(),
            label = { Text("Gateway URL (blank: http://<DHCP gateway>/)") }, singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
        )
        OutlinedTextField(
            vm.neutralUrl, { vm.neutralUrl = it }, Modifier.fillMaxWidth(),
            label = { Text("Neutral internet check URL") }, singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
        )
        OutlinedTextField(
            vm.holdSeconds, { vm.holdSeconds = it.filter(Char::isDigit) }, Modifier.fillMaxWidth(),
            label = { Text("Hold the link for (seconds)") }, singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
        )
    }
}

@Composable
private fun DeviceCard(vm: SpikeViewModel) {
    SectionCard("1. Phone and Wi-Fi capabilities") {
        val s = vm.session
        Text("${s.model}, Android ${s.androidRelease} (API ${s.sdkInt})")
        Text(
            "STA+STA for local-only connections: " +
                (s.staLocalOnly?.let { if (it) "supported" else "not supported" } ?: "unknown (API < 31)"),
        )
        Mono(s.capabilities.toTextCompact())
        Button(enabled = vm.running == null, onClick = vm::runDevice) { Text("Read again") }
    }
}

@Composable
private fun StepCard(vm: SpikeViewModel, s: StepDef, actions: @Composable () -> Unit) {
    SectionCard(s.title) {
        Text(s.what, style = MaterialTheme.typography.bodySmall)
        actions()
        vm.stepStatus[s.id]?.let { Text("Status: $it", style = MaterialTheme.typography.bodyMedium) }
        for (a in vm.session.attemptsIn(s.id)) AttemptView(vm, a)
    }
}

@Composable
private fun AttemptView(vm: SpikeViewModel, a: Attempt) {
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        val time = a.msToAvailable?.let { "$it ms" } ?: a.msToUnavailable?.let { "after $it ms" } ?: ""
        Text("${a.label}: ${a.outcome.name.lowercase()} $time, dialog: ${a.dialogVerdict()}", style = MaterialTheme.typography.bodyMedium)
        if (a.outcome == Outcome.AVAILABLE) {
            val band = WifiMath.bandOf(a.freqMhz)?.let { "$it ch ${WifiMath.channelOf(a.freqMhz)}" } ?: "band ?"
            Mono(
                buildString {
                    append("link ").append(a.freqMhz ?: "?").append(" MHz ").append(band)
                    append(", gw ").append(a.gateway ?: "?").append('\n')
                    append("default before: ").append(a.defaultBefore).append('\n')
                    append("default during: ").append(a.defaultDuring).append('\n')
                    append("kept own default network: ").append(a.keptDefaultNetwork).append('\n')
                    a.probes.forEach { p ->
                        append(p.name).append(": ").append(p.code ?: p.error).append(" (").append(p.ms).append(" ms)\n")
                    }
                    a.lostDuringHoldAfterMs?.let { append("LOST during hold after $it ms\n") }
                    a.msToLostAfterRelease?.let { append("gone ").append(it).append(" ms after release\n") }
                }.trimEnd(),
            )
        }
        a.error?.let { Text("Error: $it", color = MaterialTheme.colorScheme.error) }
        a.notes.forEach { Text("Note: $it", style = MaterialTheme.typography.bodySmall) }
        if (a.outcome != Outcome.PENDING) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text("You saw:", style = MaterialTheme.typography.bodySmall)
                FilterChip(a.userSawDialog == true, { vm.answerDialog(a, true) }, label = { Text("a dialog") })
                FilterChip(a.userSawDialog == false, { vm.answerDialog(a, false) }, label = { Text("no dialog") })
            }
        }
    }
}

@Composable
private fun ReportCard(vm: SpikeViewModel, onShare: (String) -> Unit, onCopy: (String) -> Unit) {
    SectionCard("Report") {
        Text("Results table row:", style = MaterialTheme.typography.bodySmall)
        Mono(vm.session.markdownRow())
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(onClick = { onShare(vm.buildReport()) }) { Text("Share") }
            OutlinedButton(onClick = { onCopy(vm.buildReport()) }) { Text("Copy") }
        }
    }
}

@Composable
private fun LogCard(vm: SpikeViewModel) {
    SectionCard("Event log (latest 60)") {
        Mono(vm.session.events.takeLast(60).joinToString("\n"))
    }
}

@Composable
private fun Mono(text: String) {
    Text(text, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
}

private fun JV.toTextCompact(): String =
    (this as? JV.Obj)?.fields?.joinToString("\n") { (k, v) ->
        "$k: " + when (v) {
            is JV.Str -> v.v
            is JV.Bool -> if (v.v) "yes" else "no"
            is JV.Num -> v.v.toString()
            JV.Null -> "-"
            is JV.Arr -> if (v.items.isEmpty()) "(none)" else v.items.size.toString()
            is JV.Obj -> "…"
        }
    } ?: ""
