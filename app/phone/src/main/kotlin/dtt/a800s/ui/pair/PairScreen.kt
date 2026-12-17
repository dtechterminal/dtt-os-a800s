package dtt.a800s.ui.pair

import android.Manifest
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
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
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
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

/** Pair → PairAllow → PairCode → PairDone (pairing boards). */
@Composable
fun PairScreen(vm: PairingViewModel, ui: PendingAssociationUi, fake: FakeCameraRepository?, onDone: () -> Unit) {
    val step by vm.step.collectAsStateWithLifecycle()
    val chooser = rememberLauncherForActivityResult(ActivityResultContracts.StartIntentSenderForResult(), ui::onChooserResult)
    DisposableEffect(ui, chooser) {
        ui.launcher = { chooser.launch(it) }
        onDispose { ui.launcher = null }
    }
    Surface(Modifier.fillMaxSize()) {
        Column(
            Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().verticalScroll(rememberScrollState()).padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Spacer(Modifier.height(24.dp))
            when (val s = step) {
                is PairStep.Intro -> Intro(s, fake, onFind = { vm.start(ui) })
                PairStep.Finding -> Waiting("Looking for your camera", "Choose it when Android asks. Only cameras named DTT-A800S are shown.")
                is PairStep.Joining -> Waiting("Connecting to ${s.ssid}", "This takes a few seconds.")
                is PairStep.EnterCode -> EnterCode(s, fake, vm::submitCode, vm::cancel)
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
private fun Intro(s: PairStep.Intro, fake: FakeCameraRepository?, onFind: () -> Unit) {
    Icon(DttIcons.Camera, contentDescription = null, modifier = Modifier.size(56.dp), tint = MaterialTheme.colorScheme.primary)
    Title("Pair your A800S")
    Text("1. Hold the Wi-Fi button on the camera for 3 seconds.\n2. The camera shows a six-digit code.\n3. Tap Find camera and allow the connection.", style = MaterialTheme.typography.bodyLarge)
    s.note?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
    Button(onClick = onFind, modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp)) { Text("Find camera") }
    if (fake != null) {
        val d by fake.display.collectAsStateWithLifecycle()
        SimulatedHint(if (d.pairingOpen) "The simulated camera is in pairing mode." else "The simulated camera isn't in pairing mode.")
        if (!d.pairingOpen) OutlinedButton(onClick = fake::openPairingWindow, modifier = Modifier.heightIn(min = 48.dp)) { Text("Hold its Wi-Fi button") }
    }
}

@Composable
private fun Waiting(title: String, text: String) {
    CircularWavyProgressIndicator(Modifier.size(56.dp))
    Title(title)
    Text(text, style = MaterialTheme.typography.bodyLarge)
}

@Composable
private fun EnterCode(s: PairStep.EnterCode, fake: FakeCameraRepository?, onSubmit: (String) -> Unit, onCancel: () -> Unit) {
    var code by rememberSaveable { mutableStateOf("") }
    Title("Enter the code")
    Text("Type the six digits shown on the ${s.ssid.substringAfter("DTT-")} display. A new code appears after a wrong try.", style = MaterialTheme.typography.bodyLarge)
    OutlinedTextField(
        value = code,
        onValueChange = { code = PairingRules.normalizeCode(it) },
        label = { Text("Pairing code") },
        singleLine = true,
        isError = s.error != null,
        supportingText = { Text(s.error ?: "${s.attemptsLeft} tries left", modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) },
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword, imeAction = ImeAction.Done),
        keyboardActions = KeyboardActions(onDone = { onSubmit(code) }),
        textStyle = MaterialTheme.typography.headlineSmall,
        modifier = Modifier.fillMaxWidth(),
    )
    Button(
        onClick = { onSubmit(code); code = "" },
        enabled = !s.busy && PairingRules.isCompleteCode(code),
        modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp),
    ) { if (s.busy) CircularWavyProgressIndicator(Modifier.size(24.dp)) else Text("Pair") }
    TextButton(onClick = onCancel, modifier = Modifier.heightIn(min = 48.dp)) { Text("Cancel") }
    if (fake != null) {
        val d by fake.display.collectAsStateWithLifecycle()
        d.code?.let { SimulatedHint("The simulated camera shows $it") }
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

