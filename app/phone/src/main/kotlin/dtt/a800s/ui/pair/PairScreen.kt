package dtt.a800s.ui.pair

import android.Manifest
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.InputTransformation
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.maxLengthTrim
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedSecureTextField
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.camera.logic.PairingRules
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics

/** Pair → Scan (or the typed code) → PairAllow → Approve on the camera → PairDone (UI-12). */
@Composable
fun PairScreen(vm: PairingViewModel, ui: PendingAssociationUi, fake: FakeCameraRepository?, onDone: () -> Unit) {
    val step by vm.step.collectAsStateWithLifecycle()
    val haptics = rememberHaptics()
    val chooser = rememberLauncherForActivityResult(ActivityResultContracts.StartIntentSenderForResult(), ui::onChooserResult)
    DisposableEffect(ui, chooser) {
        ui.launcher = { chooser.launch(it) }
        onDispose { ui.launcher = null }
    }
    // Wrong code, denied, timed out or an unusable QR code: one Error each time the step says so.
    // Paired is AppNav's Success (onDone), not repeated here.
    LaunchedEffect(step) {
        val failed = when (val s = step) {
            is PairStep.Failed -> true
            is PairStep.EnterCode -> s.error != null
            is PairStep.Scan -> s.error != null
            else -> false
        }
        if (failed) haptics.perform(HapticEvent.Error)
    }
    Surface(Modifier.fillMaxSize()) {
        Column(
            Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().verticalScroll(rememberScrollState()).padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Spacer(Modifier.height(24.dp))
            when (val s = step) {
                is PairStep.Intro -> Intro(s, fake, onScan = vm::scan, onCode = vm::enterCodeInstead)
                is PairStep.Scan -> Scan(s, fake, onText = { if (vm.onScanned(it)) haptics.perform(HapticEvent.Success) }, onCode = vm::enterCodeInstead, onCancel = vm::cancel)
                is PairStep.Finding -> Waiting(
                    "Looking for your camera",
                    if (s.exact) "Allow the connection when Android asks." else "Choose it when Android asks. Only cameras named DTT-A800S are shown.",
                )
                is PairStep.Joining -> Waiting("Connecting to ${s.ssid}", "This takes a few seconds.")
                is PairStep.EnterCode -> EnterCode(s, fake, vm::submitCode, vm::cancel, onKey = { haptics.perform(HapticEvent.Key) })
                is PairStep.Approval -> Approval(s, fake, vm::cancel)
                is PairStep.Done -> Done(s, onDone)
                is PairStep.Failed -> {
                    Title(s.title)
                    Text(s.message, style = MaterialTheme.typography.bodyLarge)
                    Button(onClick = vm::retry, modifier = Modifier.heightIn(min = 56.dp)) { Text("Try again") }
                }
            }
        }
    }
    ui.simulatedAsk?.let { name ->
        // Stands in for the system CDM dialog in the simulated build (PairAllow board).
        AlertDialog(
            onDismissRequest = { ui.answer(false) },
            icon = { Icon(DttIcons.Wifi, contentDescription = null) },
            title = { Text("Allow DTT to connect to $name?") },
            text = { Text("Simulated camera. On a phone, Android shows this question itself.") },
            confirmButton = { TextButton(onClick = { ui.answer(true) }) { Text("Allow") } },
            dismissButton = { TextButton(onClick = { ui.answer(false) }) { Text("Don't allow") } },
        )
    }
}

@Composable
private fun Title(text: String) = Text(text, style = MaterialTheme.typography.headlineMedium, modifier = Modifier.semantics { heading() })

@Composable
private fun Intro(s: PairStep.Intro, fake: FakeCameraRepository?, onScan: () -> Unit, onCode: () -> Unit) {
    Icon(DttIcons.Camera, contentDescription = null, modifier = Modifier.size(56.dp), tint = MaterialTheme.colorScheme.primary)
    Title("Pair your A800S")
    Text(
        "1. Press Pair phone on the camera (or hold its Wi-Fi button for 3 seconds).\n" +
            "2. The camera shows a QR code.\n" +
            "3. Scan it, allow the connection, then press Approve on the camera.",
        style = MaterialTheme.typography.bodyLarge,
    )
    s.note?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
    Button(onClick = onScan, modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp)) { Text("Scan the QR code") }
    TextButton(onClick = onCode, modifier = Modifier.heightIn(min = 48.dp)) { Text("Enter the code instead") }
    if (fake != null) {
        val d by fake.display.collectAsStateWithLifecycle()
        SimulatedHint(if (d.pairingOpen) "The simulated camera is in pairing mode." else "The simulated camera isn't in pairing mode.")
        if (!d.pairingOpen) OutlinedButton(onClick = fake::openPairingWindow, modifier = Modifier.heightIn(min = 48.dp)) { Text("Press its Pair phone button") }
    }
}

@Composable
private fun Scan(s: PairStep.Scan, fake: FakeCameraRepository?, onText: (String) -> Unit, onCode: () -> Unit, onCancel: () -> Unit) {
    Title("Scan the camera's QR code")
    Text("Point the phone at the code on the camera display.", style = MaterialTheme.typography.bodyLarge)
    QrScanner(
        onText = onText,
        modifier = Modifier.fillMaxWidth().aspectRatio(1f).clip(MaterialTheme.shapes.extraLarge),
        denied = {
            Text(
                "The app needs the camera only to read this code. You can enter the code and Wi-Fi passphrase from the camera display instead.",
                style = MaterialTheme.typography.bodyMedium,
            )
        },
    )
    s.error?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
    OutlinedButton(onClick = onCode, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) { Text("Enter the code instead") }
    TextButton(onClick = onCancel, modifier = Modifier.heightIn(min = 48.dp)) { Text("Cancel") }
    if (fake != null) {
        val d by fake.display.collectAsStateWithLifecycle()
        val qr = d.qr
        if (qr != null) {
            SimulatedHint("The simulated camera shows a QR code. The emulator's camera can't see it.")
            OutlinedButton(onClick = { onText(qr) }, modifier = Modifier.heightIn(min = 48.dp)) { Text("Use the simulated camera's code") }
        } else {
            SimulatedHint("The simulated camera isn't in pairing mode.")
            OutlinedButton(onClick = fake::openPairingWindow, modifier = Modifier.heightIn(min = 48.dp)) { Text("Press its Pair phone button") }
        }
    }
}

@Composable
private fun Waiting(title: String, text: String) {
    CircularWavyProgressIndicator(Modifier.size(56.dp))
    Title(title)
    Text(text, style = MaterialTheme.typography.bodyLarge)
}

@Composable
private fun EnterCode(s: PairStep.EnterCode, fake: FakeCameraRepository?, onSubmit: (String, String) -> Unit, onCancel: () -> Unit, onKey: () -> Unit) {
    var code by rememberSaveable { mutableStateOf("") }
    // Not saveable: the passphrase stays out of the saved instance state.
    val passphrase = remember { TextFieldState() }
    val ready = PairingRules.isCompleteCode(code) && (!s.needsPassphrase || PairingRules.isPassphrase(passphrase.text.toString().trim()))
    val submit = { if (ready && !s.busy) { onSubmit(code, passphrase.text.toString()); code = "" } }
    Title("Enter the code")
    Text(
        (s.ssid?.let { "Type the six digits shown on the ${PairingRules.suffix(it)} display." } ?: "Type the six digits shown on the camera display.") +
            (if (s.needsPassphrase) " The display also shows the Wi-Fi passphrase." else "") + " A new code appears after a wrong try.",
        style = MaterialTheme.typography.bodyLarge,
    )
    OutlinedTextField(
        value = code,
        onValueChange = { v ->
            val n = PairingRules.normalizeCode(v)
            if (n.length > code.length) onKey()
            code = n
        },
        label = { Text("Pairing code") },
        singleLine = true,
        enabled = !s.busy,
        isError = s.error != null,
        supportingText = { Text(s.error ?: "${s.attemptsLeft} tries left", modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) },
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword, imeAction = if (s.needsPassphrase) ImeAction.Next else ImeAction.Done),
        keyboardActions = KeyboardActions(onDone = { submit() }),
        textStyle = MaterialTheme.typography.headlineSmall,
        modifier = Modifier.fillMaxWidth(),
    )
    if (s.needsPassphrase) {
        OutlinedSecureTextField(
            state = passphrase,
            label = { Text("Wi-Fi passphrase") },
            enabled = !s.busy,
            inputTransformation = InputTransformation.maxLengthTrim(63),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
            onKeyboardAction = { submit() },
            modifier = Modifier.fillMaxWidth(),
        )
    }
    s.progress?.let { Text(it, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
    Button(
        onClick = submit,
        enabled = !s.busy && ready,
        modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp),
    ) { if (s.busy) CircularWavyProgressIndicator(Modifier.size(24.dp)) else Text("Pair") }
    TextButton(onClick = onCancel, modifier = Modifier.heightIn(min = 48.dp)) { Text("Cancel") }
    if (fake != null) {
        val d by fake.display.collectAsStateWithLifecycle()
        d.code?.let { SimulatedHint("The simulated camera shows $it" + if (s.needsPassphrase) " and the passphrase ${fake.passphrase}" else "") }
    }
}

@Composable
private fun Approval(s: PairStep.Approval, fake: FakeCameraRepository?, onCancel: () -> Unit) {
    Title("Press Approve on the camera")
    Text("Check that the camera shows the same number, then press Approve there.", style = MaterialTheme.typography.bodyLarge)
    Text(
        s.checkCode.ifEmpty { "––––" },
        style = MaterialTheme.typography.displayLarge,
        modifier = Modifier.semantics { contentDescription = "Check code ${s.checkCode.toList().joinToString(" ")}" },
    )
    Text(
        s.expiresInS?.let { "Waiting for the camera · ${it} s left" } ?: "Waiting for the camera…",
        style = MaterialTheme.typography.bodyMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
    Text("If the numbers differ, press Deny on the camera: another device may be in the middle.", style = MaterialTheme.typography.bodyMedium)
    TextButton(onClick = onCancel, modifier = Modifier.heightIn(min = 48.dp)) { Text("Cancel") }
    if (fake != null) {
        val d by fake.display.collectAsStateWithLifecycle()
        d.approval?.let { a ->
            SimulatedHint("The simulated camera asks: pair ${a.clientName}? It shows ${a.checkCode}.")
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(onClick = { fake.pressApprove() }, modifier = Modifier.heightIn(min = 48.dp)) { Text("Press Approve") }
                OutlinedButton(onClick = { fake.pressDeny() }, modifier = Modifier.heightIn(min = 48.dp)) { Text("Press Deny") }
            }
        }
    }
}

@Composable
private fun Done(s: PairStep.Done, onDone: () -> Unit) {
    val notify = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { onDone() }
    Icon(DttIcons.Check, contentDescription = null, modifier = Modifier.size(56.dp), tint = MaterialTheme.colorScheme.primary)
    Title("Paired with ${s.cameraName}")
    Text(
        "The app connects to the camera's own Wi-Fi when you open it. Mobile data keeps working for everything else.",
        style = MaterialTheme.typography.bodyLarge,
    )
    if (Build.VERSION.SDK_INT >= 33) {
        Text("Allow notifications to see impacts and to lock a clip from the notification.", style = MaterialTheme.typography.bodyMedium)
        Button(onClick = { notify.launch(Manifest.permission.POST_NOTIFICATIONS) }, modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp)) { Text("Allow notifications") }
        TextButton(onClick = onDone, modifier = Modifier.heightIn(min = 48.dp)) { Text("Not now") }
    } else {
        Button(onClick = onDone, modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp)) { Text("Done") }
    }
}

@Composable
private fun SimulatedHint(text: String) {
    Surface(color = MaterialTheme.colorScheme.secondaryContainer, shape = MaterialTheme.shapes.large) {
        Text(text, Modifier.fillMaxWidth().padding(16.dp), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSecondaryContainer)
    }
}

