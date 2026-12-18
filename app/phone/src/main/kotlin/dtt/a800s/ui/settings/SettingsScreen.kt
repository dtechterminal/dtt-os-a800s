package dtt.a800s.ui.settings

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.Feature
import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.SettingType
import dtt.a800s.media.MediaPicture
import dtt.a800s.media.RearMedia
import dtt.a800s.ui.common.CardGroup
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.LazySubScreen
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.pair.AssociationUiHost

class SettingsNav(val back: () -> Unit, val system: () -> Unit, val update: () -> Unit, val health: () -> Unit, val phones: () -> Unit, val voice: () -> Unit)

@Composable
fun SettingsScreen(vm: SettingsViewModel, nav: SettingsNav) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    // S9: camera settings, format, reset and unpair need the phone's biometric or screen lock.
    val gate = rememberUserGate()
    val set: (String, String, String) -> Unit = { id, label, value -> gate.check("Change $label") { vm.set(id, value) } }
    val dark by vm.prefs.darkTheme.collectAsStateWithLifecycle()
    val car by vm.prefs.connectWithCar.collectAsStateWithLifecycle()
    val tiles by vm.prefs.mapTiles.collectAsStateWithLifecycle()
    var choosing by remember { mutableStateOf<SettingSpec?>(null) }
    var confirm by remember { mutableStateOf<CameraAction?>(null) }
    var unpair by remember { mutableStateOf(false) }
    val context = LocalContext.current
    var picture by remember { mutableStateOf(MediaPicture.current(context)) }
    var choosingPicture by remember { mutableStateOf(false) }
    val btPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        vm.prefs.setConnectWithCar(granted)
    }
    // "Let the car start the connection" (UI-6): the CDM chooser, and the check on return from
    // Android's settings, where the association can be removed.
    AssociationUiHost(vm.associationUi)
    LifecycleResumeEffect(vm) {
        vm.refreshCarStart()
        onPauseOrDispose {}
    }

    // Lazy: predictive back from a sub-screen composes this screen in the gesture's first frame.
    LazySubScreen("Settings", nav.back) {
        ui.message?.let { m ->
            item(key = "message") {
                Row(Modifier.padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(m, Modifier.weight(1f), color = MaterialTheme.colorScheme.onSurfaceVariant)
                    TextButton(onClick = vm::messageShown) { Text("OK") }
                }
            }
        }
        // Camera settings come from the camera's own schema (API §10.1); the app hardcodes none.
        val doc = ui.doc
        if (doc == null) {
            item(key = "camera-offline") {
                Column {
                    SectionTitle("Camera")
                    Text("Connect to the camera to change its settings.", Modifier.padding(horizontal = 20.dp), color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
        } else {
            ui.groups.forEach { (group, specs) ->
                item(key = "group-$group") {
                    Column {
                        SectionTitle(group)
                        CardGroup {
                            specs.forEach { spec -> SettingRow(spec, doc.values[spec.id], pending = spec.id in ui.pending, onSet = { set(spec.id, spec.label, it) }, onChoose = { choosing = spec }) }
                        }
                    }
                }
            }
        }

        item(key = "this-phone") {
            Column {
                SectionTitle("This phone")
                CardGroup {
                    ToggleRow(DttIcons.Bluetooth, "Connect when I get in the car", "When the phone joins the car's Bluetooth or Android Auto", car) { on ->
                        if (on && Build.VERSION.SDK_INT >= 31 &&
                            ContextCompat.checkSelfPermission(context, Manifest.permission.BLUETOOTH_CONNECT) != PackageManager.PERMISSION_GRANTED
                        ) {
                            btPermission.launch(Manifest.permission.BLUETOOTH_CONNECT)
                        } else {
                            vm.prefs.setConnectWithCar(on)
                        }
                    }
                    if (car && ui.carStartMissing) {
                        // Without a CDM association Android blocks the car triggers' background start.
                        NavRow(
                            DttIcons.Wifi, "Let the car start the connection",
                            if (ui.carStartAsking) "Waiting for Android…" else "Android asks you once. Have the camera on and nearby.",
                        ) { vm.allowCarStart() }
                    }
                    InfoRow(DttIcons.Car, "Connect when driving starts", "Needs Google Play services activity recognition, which this app doesn't use") {
                        Switch(checked = false, onCheckedChange = null, enabled = false)
                    }
                    ToggleRow(DttIcons.Moon, "Dark theme", "Always dark, also when the phone is light", dark, onChange = vm.prefs::setDarkTheme)
                    ToggleRow(
                        DttIcons.Gps, "Map tiles from OpenStreetMap",
                        if (tiles) "Trip and clip maps load map pictures from openstreetmap.org, which tells it roughly where you drove"
                        else "Routes are drawn on a plain background; nothing is fetched",
                        tiles, onChange = vm.prefs::setMapTiles,
                    )
                    NavRow(DttIcons.Bell, "Notification, tile and widget", "Quick ways to reach the camera", nav.system)
                    // Android Auto shows both: "A800S rear" (this app, the media card) and "A800S live"
                    // (the dtt.a800s.live package, the live view). Only the card's picture is a choice.
                    NavRow(DttIcons.Car, "Android Auto media card picture", picture.label + when (picture) {
                        RearMedia.Picture.FIT -> ": the whole picture, smaller, on a blurred backdrop"
                        RearMedia.Picture.CROP_4_3 -> ": the middle of the picture, as wide as the card"
                        RearMedia.Picture.SQUARE -> ": the middle of the picture filling the card"
                    }) { choosingPicture = true }
                }
            }
        }

        item(key = "camera") {
            Column {
                SectionTitle("Camera")
                CardGroup {
                    NavRow(DttIcons.Info, "Health", "Storage, heat, power, GPS", nav.health)
                    if (Feature.UPDATE in ui.features) NavRow(DttIcons.Update, "Software update", null, nav.update)
                    if (Feature.ACTIONS in ui.features) {
                        NavRow(DttIcons.Camera, "Restart camera", null) { vm.action(CameraAction.REBOOT) }
                        NavRow(DttIcons.Storage, "Format card", "Erases every clip, also locked ones") { confirm = CameraAction.FORMAT_SD }
                        NavRow(DttIcons.Delete, "Reset camera", "Back to factory settings; every phone must pair again") { confirm = CameraAction.FACTORY_RESET }
                    }
                    if (Feature.VOICE in ui.features) NavRow(DttIcons.Speaker, "Camera voice", "Spoken warnings from the camera's own speaker, in your language", nav.voice)
                    if (Feature.CLIENTS in ui.features) NavRow(DttIcons.Shield, "Paired phones", "Who the camera accepts; remove a lost phone", nav.phones)
                    NavRow(DttIcons.Link, "Unpair ${ui.cameraName ?: "camera"}", "The camera forgets this phone, and this phone forgets the camera") { unpair = true }
                }
            }
        }
    }

    choosing?.let { spec ->
        val doc = ui.doc
        AlertDialog(
            onDismissRequest = { choosing = null },
            title = { Text(spec.label) },
            text = {
                androidx.compose.foundation.layout.Column {
                    spec.options.forEach { o ->
                        Row(
                            Modifier.heightIn(min = 48.dp).selectable(selected = doc?.values?.get(spec.id) == o.value, role = Role.RadioButton) {
                                set(spec.id, spec.label, o.value); choosing = null
                            },
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            RadioButton(selected = doc?.values?.get(spec.id) == o.value, onClick = null)
                            Text(o.label, Modifier.padding(start = 12.dp))
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { choosing = null }) { Text("Cancel") } },
        )
    }
    if (choosingPicture) {
        AlertDialog(
            onDismissRequest = { choosingPicture = false },
            title = { Text("Media card picture") },
            text = {
                androidx.compose.foundation.layout.Column {
                    RearMedia.Picture.entries.forEach { o ->
                        Row(
                            Modifier.heightIn(min = 48.dp).selectable(selected = picture == o, role = Role.RadioButton) {
                                MediaPicture.set(context, o); picture = o; choosingPicture = false
                            },
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            RadioButton(selected = picture == o, onClick = null)
                            Text(o.label, Modifier.padding(start = 12.dp))
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { choosingPicture = false }) { Text("Cancel") } },
        )
    }
    confirm?.let { a ->
        AlertDialog(
            onDismissRequest = { confirm = null },
            title = { Text(if (a == CameraAction.FORMAT_SD) "Format the card?" else "Reset the camera?") },
            text = { Text(if (a == CameraAction.FORMAT_SD) "Every clip on the card is erased, including locked ones." else "Settings and pairings are erased. Clips stay on the card.") },
            confirmButton = {
                TextButton(onClick = {
                    confirm = null
                    gate.check(if (a == CameraAction.FORMAT_SD) "Format the camera's card" else "Reset the camera") { vm.action(a) }
                }) { Text(if (a == CameraAction.FORMAT_SD) "Format" else "Reset") }
            },
            dismissButton = { TextButton(onClick = { confirm = null }) { Text("Cancel") } },
        )
    }
    if (unpair) {
        AlertDialog(
            onDismissRequest = { unpair = false },
            title = { Text("Unpair this camera?") },
            text = { Text("The camera stops accepting this phone, and this phone forgets the camera. You'll need the camera's QR code and Approve button to pair again.") },
            confirmButton = { TextButton(onClick = { unpair = false; gate.check("Unpair the camera") { vm.unpair() } }) { Text("Unpair") } },
            dismissButton = { TextButton(onClick = { unpair = false }) { Text("Cancel") } },
        )
    }
    when (val step = ui.unpair) {
        UnpairStep.Idle -> Unit
        UnpairStep.Working -> AlertDialog(
            onDismissRequest = {},
            title = { Text("Unpairing") },
            text = { Text("Telling the camera to forget this phone…") },
            confirmButton = {},
        )
        is UnpairStep.Failed -> AlertDialog(
            onDismissRequest = vm::dismissUnpair,
            title = { Text("Couldn't unpair") },
            text = {
                Text(
                    step.reason + "\n\nThe pairing is still on this phone. You can forget the camera on this phone only: " +
                        "the camera will still accept this phone's key until it is removed there (Reset camera removes every phone).",
                )
            },
            confirmButton = {
                Row {
                    TextButton(onClick = { gate.check("Forget the camera on this phone") { vm.forgetOnThisPhoneOnly() } }) { Text("Forget on this phone only") }
                    TextButton(onClick = vm::unpair) { Text("Try again") }
                }
            },
            dismissButton = { TextButton(onClick = vm::dismissUnpair) { Text("Cancel") } },
        )
    }
}

@Composable
private fun SettingRow(spec: SettingSpec, value: String?, pending: Boolean, onSet: (String) -> Unit, onChoose: () -> Unit) {
    when (spec.type) {
        SettingType.BOOL -> ToggleRow(null, spec.label, spec.help, value == "true", enabled = !pending) { onSet(it.toString()) }
        SettingType.ENUM -> {
            val label = spec.options.firstOrNull { it.value == value }?.label ?: value
            NavRow(null, spec.label, label, onChoose)
        }
        SettingType.INT -> {
            val v = value?.toIntOrNull()
            InfoRow(null, spec.label, spec.help) {
                Stepper(spec.label, v, spec.min, spec.max, enabled = !pending, onSet = { onSet(it.toString()) })
            }
        }
        // Strings (names, Wi-Fi credentials) and unknown types are shown, not edited, in this skeleton.
        SettingType.STRING, SettingType.UNKNOWN -> InfoRow(null, spec.label, value)
    }
}

/** − value + for whole-number settings: tonal round buttons with the current value between them. */
@Composable
private fun Stepper(label: String, value: Int?, min: Int?, max: Int?, enabled: Boolean, onSet: (Int) -> Unit) {
    val lo = min ?: Int.MIN_VALUE
    val hi = max ?: Int.MAX_VALUE
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = Modifier.semantics(mergeDescendants = false) {
            stateDescription = value?.let { v -> if (min != null && max != null) "$v of $min to $max" else "$v" } ?: "Unknown"
        },
    ) {
        FilledTonalIconButton(onClick = { value?.let { onSet((it - 1).coerceIn(lo, hi)) } }, enabled = enabled && value != null && value > lo) {
            Icon(DttIcons.Minus, contentDescription = "Lower $label")
        }
        Text(
            value?.toString() ?: "–",
            style = MaterialTheme.typography.titleLarge,
            fontWeight = FontWeight.SemiBold,
            textAlign = TextAlign.Center,
            modifier = Modifier.widthIn(min = 40.dp).padding(horizontal = 4.dp),
        )
        FilledTonalIconButton(onClick = { value?.let { onSet((it + 1).coerceIn(lo, hi)) } }, enabled = enabled && value != null && value < hi) {
            Icon(DttIcons.Plus, contentDescription = "Raise $label")
        }
    }
}

@Composable
internal fun ToggleRow(
    icon: androidx.compose.ui.graphics.vector.ImageVector?,
    title: String,
    sub: String?,
    checked: Boolean,
    enabled: Boolean = true,
    onChange: (Boolean) -> Unit,
) {
    val haptics = rememberHaptics()
    val change: (Boolean) -> Unit = { haptics.perform(if (it) HapticEvent.ToggleOn else HapticEvent.ToggleOff); onChange(it) }
    InfoRow(icon, title, sub, modifier = Modifier.toggleable(value = checked, enabled = enabled, role = Role.Switch, onValueChange = change)) {
        Switch(checked = checked, onCheckedChange = null, enabled = enabled)
    }
}

@Composable
internal fun NavRow(icon: androidx.compose.ui.graphics.vector.ImageVector?, title: String, sub: String?, onClick: () -> Unit) {
    InfoRow(icon, title, sub, modifier = Modifier.clickable(onClick = onClick)) { Icon(DttIcons.ChevronRight, contentDescription = null) }
}
