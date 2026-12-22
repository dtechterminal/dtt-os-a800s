package dtt.a800s.ui.settings

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Slider
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.unit.sp
import dtt.a800s.R
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardSwitch
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.Chevron
import dtt.a800s.ui.common.GoodBadge
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.common.Segmented
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.toggle
import dtt.a800s.ui.home.homeTitle
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import kotlin.math.roundToInt
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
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
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.InfoRow
import dtt.a800s.ui.common.LazySubScreen
import dtt.a800s.ui.common.SettingGate
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.pair.AssociationUiHost

class SettingsNav(
    val back: () -> Unit, val system: () -> Unit, val update: () -> Unit, val health: () -> Unit, val phones: () -> Unit, val voice: () -> Unit,
    val licences: () -> Unit,
)

@Composable
fun SettingsScreen(vm: SettingsViewModel, speedcams: SpeedcamsViewModel, nav: SettingsNav) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val cams by speedcams.ui.collectAsStateWithLifecycle()
    // S9: camera settings, format, reset and unpair need the phone's biometric or screen lock
    // (which settings: SettingGate, the one switch for harmless ones).
    val gate = rememberUserGate()
    val set: (String, String, String) -> Unit = { id, label, value ->
        if (SettingGate.needsCheck(id)) gate.check("Change $label") { vm.set(id, value) } else vm.set(id, value)
    }
    val dark by vm.prefs.darkTheme.collectAsStateWithLifecycle()
    val car by vm.prefs.connectWithCar.collectAsStateWithLifecycle()
    val tiles by vm.prefs.mapTiles.collectAsStateWithLifecycle()
    var choosing by remember { mutableStateOf<SettingSpec?>(null) }
    var confirm by remember { mutableStateOf<CameraAction?>(null) }
    var unpair by remember { mutableStateOf(false) }
    var removingCar by remember { mutableStateOf(false) }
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

    val haptics = rememberHaptics()
    HapticOutcomes(vm.outcomes)
    HapticOutcomes(speedcams.outcomes)
    val connectWithCar: (Boolean) -> Unit = { on ->
        if (on && Build.VERSION.SDK_INT >= 31 &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.BLUETOOTH_CONNECT) != PackageManager.PERMISSION_GRANTED
        ) {
            btPermission.launch(Manifest.permission.BLUETOOTH_CONNECT)
        } else {
            vm.prefs.setConnectWithCar(on)
        }
    }
    // The phone's own connection rows; the board puts them at the top of "Connections".
    val phoneConnections: List<Item> = buildList {
        add(Item.Toggle(BoardIcons.Car, "Connect when the car connects", "Car Bluetooth or Android Auto", car, onChange = connectWithCar))
        // UI-6, Android 13+: one chosen car (its own CDM association) instead of any car kit.
        if (car && ui.carChoiceSupported) {
            val chosen = ui.car
            add(
                if (chosen == null) Item.Nav(
                    BoardIcons.Car, "Choose your car's Bluetooth",
                    if (ui.carChoosing) "Waiting for Android…" else "Only that car starts the connection. Android asks you once.",
                ) { vm.chooseCar() }
                else Item.Nav(BoardIcons.Car, "Car: ${chosen.name}", "Starts the connection when it connects. Tap to remove.") { removingCar = true },
            )
        }
        if (car && ui.carStartMissing) {
            // Without a CDM association Android blocks the car triggers' background start.
            add(
                Item.Nav(
                    BoardIcons.Link, "Let the car start the connection",
                    if (ui.carStartAsking) "Waiting for Android…" else "Android asks you once. Have the camera on and nearby.",
                ) { vm.allowCarStart() },
            )
        }
        add(Item.Toggle(BoardIcons.Gauge, "Connect when driving is detected", "Needs Google Play services activity recognition, which this app doesn't use", false, enabled = false) {})
        add(Item.Badge(BoardIcons.Tiles, "Quick Settings tile and widget", "Connect by hand at any time", "Always on", nav.system))
    }
    val phoneRows: List<Item> = listOf(
        Item.Toggle(DttIcons.Moon, "Dark theme", "Always dark, also when the phone is light", dark, onChange = vm.prefs::setDarkTheme),
        Item.Toggle(
            BoardIcons.Route, "Map tiles from OpenStreetMap",
            if (tiles) "Trip and clip maps load map pictures from openstreetmap.org, which tells it roughly where you drove, and lettering and symbols from versatiles.org"
            else "Routes are drawn on a plain background; nothing is fetched",
            tiles, onChange = vm.prefs::setMapTiles,
        ),
        // Android Auto shows both: "A800S rear" (this app, the media card) and "A800S live"
        // (the dtt.a800s.live package, the live view). Only the card's picture is a choice.
        Item.Nav(BoardIcons.Car, "Android Auto media card picture", picture.label + when (picture) {
            RearMedia.Picture.FIT -> ": the whole picture, smaller, on a blurred backdrop"
            RearMedia.Picture.CROP_4_3 -> ": the middle of the picture, as wide as the card"
            RearMedia.Picture.SQUARE -> ": the middle of the picture filling the card"
        }) { choosingPicture = true },
        Item.Nav(DttIcons.Info, "Licences and data sources", "Speed-camera and map data credits, fonts and libraries", nav.licences),
    )
    val voiceRow = if (Feature.VOICE in ui.features) Item.Nav(DttIcons.Speaker, "Camera voice", "Spoken warnings from the camera's own speaker, in your language", nav.voice) else null
    val deviceRows: List<Item> = buildList {
        add(Item.Nav(BoardIcons.Chip, "Device health", "Heat, SD card, power, GPS", nav.health))
        // The app's own updates are there too, so the row shows with any camera.
        add(Item.Nav(BoardIcons.PhoneUpdate, "Software update", "This app and the camera, from DTT's releases", nav.update))
        if (Feature.CLIENTS in ui.features) add(Item.Nav(BoardIcons.Shield, "Paired phones", "Who the camera accepts; remove a lost phone", nav.phones))
        if (Feature.ACTIONS in ui.features) {
            add(Item.Nav(BoardIcons.Videocam, "Restart camera", null) { confirm = CameraAction.REBOOT })
            add(Item.Nav(BoardIcons.Storage, "Format card", "Erases everything on the card, also locked clips, and names it DTTOS") { confirm = CameraAction.FORMAT_SD })
            add(Item.Nav(BoardIcons.Delete, "Reset camera", "Back to factory settings. The Wi-Fi password changes and every phone must pair again") { confirm = CameraAction.FACTORY_RESET })
        }
        add(Item.Nav(BoardIcons.Link, "Unpair ${ui.cameraName ?: "camera"}", "The camera forgets this phone, and this phone forgets the camera") { unpair = true })
    }

    // Lazy: predictive back from a sub-screen composes this screen in the gesture's first frame.
    // Settings board: an empty top bar, the big title, the camera card, then the sections.
    LazySubScreen("", nav.back) {
        item(key = "title") {
            Txt("Settings", style = BoardText.bigTitle.copy(lineHeight = 30.sp * 1.35f), modifier = Modifier.padding(start = 20.dp, end = 20.dp, bottom = 6.dp).semantics { heading() })
        }
        item(key = "camera-card") { CameraCard(ui) }
        ui.message?.let { m ->
            item(key = "message") {
                Row(Modifier.padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                    Txt(m, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
                    PressTextButton(onClick = vm::messageShown) { Text("OK") }
                }
            }
        }
        // Camera settings come from the camera's own schema (API §10.1); the app hardcodes none.
        val doc = ui.doc
        var connectionsShown = false
        var voiceShown = false
        // A35: the camera groups need the link; say why it is down and offer what helps.
        ui.offline?.let { note ->
            item(key = "camera-offline-note") {
                OfflineCard(
                    note, Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                    extra = if (doc == null) "Camera settings show once the camera is connected." else "Below are the camera's settings as last read. Changes need the camera.",
                )
            }
        }
        if (doc == null) {
            if (ui.offline == null) item(key = "camera-offline") {
                Txt(
                    if (ui.connected) "Reading the camera's settings…" else "Connecting to the camera…", style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp),
                )
            }
        } else {
            ui.groups.map { (g, specs) -> g to specs.filterNot { SpeedcamSettings.owns(it.id) } }.filter { it.second.isNotEmpty() }.forEach { (group, specs) ->
                val extra = when {
                    group.equals("Connections", ignoreCase = true) -> phoneConnections.also { connectionsShown = true }
                    group.equals("Voice", ignoreCase = true) && voiceRow != null -> listOf(voiceRow).also { voiceShown = true }
                    else -> emptyList()
                }
                val tone = toneFor(group)
                val rows: List<Item> = if (group.equals("Voice", ignoreCase = true)) specs.map { Item.Setting(it) } + extra else extra + specs.map { Item.Setting(it) }
                item(key = "group-$group") {
                    Section(group, rows, tone) { row, shape, blob ->
                        when (row) {
                            is Item.Setting -> SettingRow(
                                row.spec, doc.values[row.spec.id], pending = row.spec.id in ui.pending, shape = shape, blob = blob, tone = tone,
                                onSet = { v -> set(row.spec.id, row.spec.label, v) }, onChoose = { choosing = row.spec },
                            )
                            else -> PlainRow(row, shape, blob, toneFor(if (row in extra && group.equals("Connections", true)) "Connections" else group))
                        }
                    }
                }
            }
        }
        // Speed cameras (feature speedcams): the camera's own speedcam_* settings, then the list.
        if (Feature.SPEEDCAMS in ui.features) {
            item(key = "speedcams") {
                val specs = doc?.schema.orEmpty().filter { SpeedcamSettings.owns(it.id) }
                SpeedcamSection(
                    cams, specs, haptics,
                    settingRow = { spec, shape, blob ->
                        val value = doc?.values?.get(spec.id)
                        val pending = spec.id in ui.pending || !ui.connected
                        if (SpeedcamSettings.isLevel(spec)) {
                            LevelRow(spec, value, pending, shape, blob) { v -> set(spec.id, spec.label, v) }
                        } else {
                            SettingRow(spec, value, pending = pending, shape = shape, blob = blob, tone = BlobTone.Primary,
                                onSet = { v -> set(spec.id, spec.label, v) }, onChoose = { choosing = spec })
                        }
                    },
                    onCheckNow = speedcams::checkNow, onSources = nav.licences, onIncludeOther = speedcams::setIncludeOther,
                    onVoice = speedcams::chooseVoice,
                )
            }
        }
        if (!connectionsShown) item(key = "connections") { Section("Connections", phoneConnections, BlobTone.Secondary) { r, sh, b -> PlainRow(r, sh, b, BlobTone.Secondary) } }
        item(key = "this-phone") { Section("This phone", phoneRows, BlobTone.Secondary) { r, sh, b -> PlainRow(r, sh, b, BlobTone.Secondary) } }
        item(key = "device") {
            val rows = if (voiceRow != null && !voiceShown) listOf(voiceRow) + deviceRows else deviceRows
            Section("Device", rows, BlobTone.Secondary) { r, sh, b -> PlainRow(r, sh, b, BlobTone.Secondary) }
        }
        item(key = "end") { Spacer(Modifier.height(20.dp)) }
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
                                haptics.perform(HapticEvent.Press); set(spec.id, spec.label, o.value); choosing = null
                            },
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            RadioButton(selected = doc?.values?.get(spec.id) == o.value, onClick = null)
                            Text(o.label, Modifier.padding(start = 12.dp))
                        }
                    }
                }
            },
            confirmButton = { PressTextButton(onClick = { choosing = null }) { Text("Cancel") } },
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
                                haptics.perform(HapticEvent.Press); MediaPicture.set(context, o); picture = o; choosingPicture = false
                            },
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            RadioButton(selected = picture == o, onClick = null)
                            Text(o.label, Modifier.padding(start = 12.dp))
                        }
                    }
                }
            },
            confirmButton = { PressTextButton(onClick = { choosingPicture = false }) { Text("Cancel") } },
        )
    }
    confirm?.let { a ->
        val q = ActionQuestion.of(a) ?: return@let
        AlertDialog(
            onDismissRequest = { confirm = null },
            title = { Text(q.title) },
            text = { Text(q.text) },
            confirmButton = {
                PressTextButton(onClick = {
                    confirm = null
                    if (q.gateReason != null) gate.check(q.gateReason) { vm.action(a) } else vm.action(a)
                }) { Text(q.button) }
            },
            dismissButton = { PressTextButton(onClick = { confirm = null }) { Text("Cancel") } },
        )
    }
    if (removingCar) {
        AlertDialog(
            onDismissRequest = { removingCar = false },
            title = { Text("Remove ${ui.car?.name ?: "the car"}?") },
            text = { Text("Any car's Bluetooth starts the connection again. The camera stays paired.") },
            confirmButton = { PressTextButton(onClick = { removingCar = false; vm.removeCar() }) { Text("Remove") } },
            dismissButton = { PressTextButton(onClick = { removingCar = false }) { Text("Cancel") } },
        )
    }
    if (unpair) {
        AlertDialog(
            onDismissRequest = { unpair = false },
            title = { Text("Unpair this camera?") },
            text = { Text("The camera stops accepting this phone, and this phone forgets the camera. You'll need the camera's QR code and Approve button to pair again.") },
            confirmButton = { PressTextButton(onClick = { unpair = false; gate.check("Unpair the camera") { vm.unpair() } }) { Text("Unpair") } },
            dismissButton = { PressTextButton(onClick = { unpair = false }) { Text("Cancel") } },
        )
    }
    when (ui.reset) {
        ResetStep.Idle -> Unit
        ResetStep.Working -> AlertDialog(
            onDismissRequest = {},
            title = { Text("Resetting") },
            text = { Text("Waiting for the camera…") },
            confirmButton = {},
        )
        ResetStep.Unconfirmed -> AlertDialog(
            onDismissRequest = vm::dismissReset,
            title = { Text("No answer from the camera") },
            text = { Text("It may have been reset. If this phone can't connect to it any more, pair again.") },
            confirmButton = { PressTextButton(onClick = vm::pairAfterReset) { Text("Pair again") } },
            dismissButton = { PressTextButton(onClick = vm::dismissReset) { Text("Not now") } },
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
                    PressTextButton(onClick = { gate.check("Forget the camera on this phone") { vm.forgetOnThisPhoneOnly() } }) { Text("Forget on this phone only") }
                    PressTextButton(onClick = vm::unpair) { Text("Try again") }
                }
            },
            dismissButton = { PressTextButton(onClick = vm::dismissUnpair) { Text("Cancel") } },
        )
    }
}

/** One row of a section: a camera setting from the schema, or one of the app's own rows. */
private sealed interface Item {
    data class Setting(val spec: SettingSpec) : Item
    data class Toggle(val icon: ImageVector, val title: String, val sub: String?, val checked: Boolean, val enabled: Boolean = true, val onChange: (Boolean) -> Unit) : Item
    data class Nav(val icon: ImageVector, val title: String, val sub: String?, val onClick: () -> Unit) : Item
    data class Badge(val icon: ImageVector, val title: String, val sub: String?, val badge: String, val onClick: () -> Unit) : Item
}

private val SHAPES = listOf(BlobShapes.Cookie, BlobShapes.Clover, BlobShapes.Pent, BlobShapes.Burst, BlobShapes.Sunny)

/** The board's tone per section: events tertiary, heat amber, connections and the app's own rows neutral, the rest primary. */
private fun toneFor(group: String): BlobTone = group.lowercase().let { g ->
    when {
        "event" in g -> BlobTone.Tertiary
        "heat" in g -> BlobTone.Heat
        "connect" in g || "wi-fi" in g || "web" in g || "phone" in g || "device" in g -> BlobTone.Secondary
        else -> BlobTone.Primary
    }
}

/** A decorative icon for a camera setting, from words in its label (ids are opaque, API §10.1). */
private fun iconFor(spec: SettingSpec): ImageVector {
    val l = spec.label.lowercase()
    return when {
        "front" in l -> BoardIcons.Videocam
        "rear" in l -> BoardIcons.Photo
        "clip" in l || "loop" in l || "length" in l -> BoardIcons.Timer
        "before" in l || "after" in l -> BoardIcons.History
        "sensitiv" in l || "impact" in l || "g-sensor" in l -> BoardIcons.Bolt
        "sync" in l || "nas" in l -> BoardIcons.Nas
        "ssh" in l || "login" in l -> BoardIcons.Terminal
        "heat" in l || "hot" in l -> BoardIcons.Heat
        "minimal" in l -> BoardIcons.Eye
        "screen" in l || "display" in l -> BoardIcons.Monitor
        "sound" in l || "mic" in l || "audio" in l -> BoardIcons.Mic
        "speed" in l -> BoardIcons.Gauge
        "voice" in l || "volume" in l || "prompt" in l || "warn" in l -> DttIcons.Speaker
        "park" in l -> BoardIcons.Parking
        "wi-fi" in l || "wifi" in l -> BoardIcons.Wifi
        else -> BoardIcons.Tiles
    }
}

@Composable
private fun Section(title: String, rows: List<Item>, tone: BlobTone, row: @Composable (Item, androidx.compose.ui.graphics.Shape, androidx.compose.ui.graphics.Shape) -> Unit) {
    if (rows.isEmpty()) return
    Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp)) {
        BoardSection(title, Modifier.padding(bottom = 12.dp))
        BoardGroup {
            rows.forEachIndexed { i, r -> row(r, groupShape(i, rows.size), SHAPES[i % SHAPES.size]) }
        }
    }
}

/** The camera card: dash cam art, the camera's name and the Connected badge. */
@Composable
private fun CameraCard(ui: SettingsUi) {
    val s = MaterialTheme.colorScheme
    Row(
        Modifier.padding(start = 16.dp, end = 16.dp, top = 8.dp).fillMaxWidth().clip(RoundedCornerShape(28.dp)).background(s.surfaceContainerLow)
            .padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Image(painterResource(R.drawable.art_dashcam), contentDescription = "The A800S dash cam", modifier = Modifier.width(104.dp))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            val name = ui.cameraName
            Txt(name?.let { homeTitle(it) } ?: "Camera", style = Dt.style(18f, 600), maxLines = 1)
            if (name != null && homeTitle(name) != name) Txt(name, style = BoardText.rowSub, color = s.onSurfaceVariant, maxLines = 1)
        }
        if (ui.connected) GoodBadge("Connected") else Badge("Not connected", s.secondaryContainer, s.onSecondaryContainer)
    }
}

@Composable
private fun PlainRow(row: Item, shape: androidx.compose.ui.graphics.Shape, blob: androidx.compose.ui.graphics.Shape, tone: BlobTone) {
    when (row) {
        is Item.Toggle -> BoardRow(
            row.title, shape, subtitle = row.sub, leading = { BlobIcon(row.icon, blob, tone) },
            toggled = row.checked, enabled = row.enabled,
            onToggle = row.onChange,
            trailing = { BoardSwitch(row.checked, null, enabled = row.enabled) },
        )
        is Item.Nav -> BoardRow(row.title, shape, subtitle = row.sub, leading = { BlobIcon(row.icon, blob, tone) }, onClick = row.onClick, trailing = { Chevron() })
        is Item.Badge -> {
            val s = MaterialTheme.colorScheme
            BoardRow(row.title, shape, subtitle = row.sub, leading = { BlobIcon(row.icon, blob, tone) }, onClick = row.onClick, trailing = { Badge(row.badge, s.secondaryContainer, s.onSecondaryContainer) })
        }
        is Item.Setting -> Unit
    }
}

/**
 * A camera setting drawn the board's way by its type: a switch; a connected segmented choice for an
 * enum of up to three short options (clip length); a stepped slider for a small whole-number range
 * (impact sensitivity); otherwise a row that opens the options.
 */
@Composable
private fun SettingRow(
    spec: SettingSpec, value: String?, pending: Boolean, shape: androidx.compose.ui.graphics.Shape, blob: androidx.compose.ui.graphics.Shape, tone: BlobTone,
    onSet: (String) -> Unit, onChoose: () -> Unit,
) {
    val haptics = rememberHaptics()
    val icon: @Composable () -> Unit = { BlobIcon(iconFor(spec), blob, tone) }
    when (spec.type) {
        SettingType.BOOL -> {
            val on = value == "true"
            BoardRow(
                spec.label, shape, subtitle = spec.help, leading = icon, toggled = on, enabled = !pending,
                onToggle = { onSet(it.toString()) },
                trailing = { BoardSwitch(on, null, enabled = !pending) },
            )
        }
        SettingType.ENUM -> {
            val chosen = spec.options.firstOrNull { it.value == value }
            if (spec.options.size in 2..3 && spec.options.all { it.label.length <= 8 }) {
                BoardRow(spec.label, shape, subtitle = spec.help, leading = icon, below = {
                    Segmented(spec.options, chosen, { it.label }, { o -> onSet(o.value) }, enabled = !pending)
                })
            } else {
                BoardRow(spec.label, shape, subtitle = chosen?.label ?: value, leading = icon, onClick = onChoose, trailing = { Chevron() })
            }
        }
        SettingType.INT -> {
            val v = value?.toIntOrNull()
            val min = spec.min
            val max = spec.max
            if (v != null && min != null && max != null && max > min && max - min <= 10) {
                var drag by remember(v) { mutableFloatStateOf(v.toFloat()) }
                val shown = drag.roundToInt()
                BoardRow(
                    spec.label, shape, subtitle = listOfNotNull("$shown of $max", spec.help).joinToString(" · "), leading = icon,
                    below = {
                        Slider(
                            value = drag,
                            onValueChange = { n -> if (n.roundToInt() != drag.roundToInt()) haptics.perform(HapticEvent.Tick); drag = n },
                            onValueChangeFinished = {
                                val n = drag.roundToInt()
                                drag = v.toFloat()
                                if (n != v) onSet(n.toString())
                            },
                            valueRange = min.toFloat()..max.toFloat(),
                            steps = max - min - 1,
                            enabled = !pending,
                            modifier = Modifier.fillMaxWidth().semantics { contentDescription = spec.label },
                        )
                    },
                )
            } else {
                BoardRow(spec.label, shape, subtitle = spec.help, leading = icon, trailing = {
                    Stepper(spec.label, v, min, max, enabled = !pending, onSet = { onSet(it.toString()) })
                })
            }
        }
        // Strings (names, Wi-Fi credentials) and unknown types are shown, not edited.
        SettingType.STRING, SettingType.UNKNOWN -> BoardRow(spec.label, shape, subtitle = value, leading = icon)
    }
}

/** − value + for whole-number settings with a wide range: tonal round buttons with the value between them. */
@Composable
private fun Stepper(label: String, value: Int?, min: Int?, max: Int?, enabled: Boolean, onSet: (Int) -> Unit) {
    val lo = min ?: Int.MIN_VALUE
    val hi = max ?: Int.MAX_VALUE
    val haptics = rememberHaptics()
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = Modifier.semantics(mergeDescendants = false) {
            stateDescription = value?.let { v -> if (min != null && max != null) "$v of $min to $max" else "$v" } ?: "Unknown"
        },
    ) {
        FilledTonalIconButton(onClick = haptics.onClick(HapticEvent.Tick) { value?.let { onSet((it - 1).coerceIn(lo, hi)) } }, enabled = enabled && value != null && value > lo) {
            Icon(DttIcons.Minus, contentDescription = "Lower $label")
        }
        Txt(
            value?.toString() ?: "–", style = Dt.style(20f, 600), textAlign = TextAlign.Center,
            modifier = Modifier.widthIn(min = 40.dp).padding(horizontal = 4.dp),
        )
        FilledTonalIconButton(onClick = haptics.onClick(HapticEvent.Tick) { value?.let { onSet((it + 1).coerceIn(lo, hi)) } }, enabled = enabled && value != null && value < hi) {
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
    val change: (Boolean) -> Unit = { haptics.toggle(it); onChange(it) }
    InfoRow(icon, title, sub, modifier = Modifier.toggleable(value = checked, enabled = enabled, role = Role.Switch, onValueChange = change)) {
        Switch(checked = checked, onCheckedChange = null, enabled = enabled)
    }
}

@Composable
internal fun NavRow(icon: androidx.compose.ui.graphics.vector.ImageVector?, title: String, sub: String?, onClick: () -> Unit) {
    InfoRow(icon, title, sub, modifier = Modifier.clickable(onClick = onClick)) { Icon(DttIcons.ChevronRight, contentDescription = null) }
}

/** The camera's speed-camera settings: ids `speedcam_*` (contract `dtt-speedcams`, group "Speed cameras"). */
internal object SpeedcamSettings {
    fun owns(id: String) = id.startsWith("speedcam_")

    /** An enum of whole numbers in rising order (`speedcam_volume`: "0", "10", … "100"): drawn as a stepped slider. */
    fun isLevel(spec: SettingSpec): Boolean {
        if (spec.type != SettingType.ENUM || spec.options.size < 4) return false
        val n = spec.options.map { it.value.toIntOrNull() ?: return false }
        return n.zipWithNext().all { (a, b) -> b > a }
    }
}

/** A stepped slider over an enum's options ([SpeedcamSettings.isLevel]); the label of the option shows as the value. */
@Composable
private fun LevelRow(spec: SettingSpec, value: String?, pending: Boolean, shape: androidx.compose.ui.graphics.Shape, blob: androidx.compose.ui.graphics.Shape, onSet: (String) -> Unit) {
    val haptics = rememberHaptics()
    val at = spec.options.indexOfFirst { it.value == value }.coerceAtLeast(0)
    var drag by remember(at) { mutableFloatStateOf(at.toFloat()) }
    val shown = spec.options[drag.roundToInt().coerceIn(0, spec.options.lastIndex)]
    BoardRow(
        spec.label, shape, subtitle = listOfNotNull(shown.label, spec.help).joinToString(" · "), leading = { BlobIcon(iconFor(spec), blob, BlobTone.Primary) },
        below = {
            Slider(
                value = drag,
                onValueChange = { n -> if (n.roundToInt() != drag.roundToInt()) haptics.perform(HapticEvent.Tick); drag = n },
                onValueChangeFinished = {
                    val n = drag.roundToInt().coerceIn(0, spec.options.lastIndex)
                    drag = at.toFloat()
                    if (n != at) onSet(spec.options[n].value)
                },
                valueRange = 0f..spec.options.lastIndex.toFloat(),
                steps = (spec.options.size - 2).coerceAtLeast(0),
                enabled = !pending,
                modifier = Modifier.fillMaxWidth().semantics { contentDescription = spec.label; stateDescription = shown.label },
            )
        },
    )
}

/**
 * Settings › Speed cameras: the camera's alert settings, the netbus.in list on the phone with
 * *Check now*, what the camera holds, and the data credits the licences ask for. Sync runs in
 * the background; this only shows its state, so nothing here waits on the network.
 */
@Composable
private fun SpeedcamSection(
    ui: SpeedcamsUi,
    specs: List<SettingSpec>,
    haptics: dtt.a800s.ui.haptics.Haptics,
    settingRow: @Composable (SettingSpec, androidx.compose.ui.graphics.Shape, androidx.compose.ui.graphics.Shape) -> Unit,
    onCheckNow: () -> Unit,
    onSources: () -> Unit,
    onIncludeOther: (Boolean) -> Unit,
    onVoice: (String) -> Unit,
) {
    val s = MaterialTheme.colorScheme
    val count = specs.size + 4 + if (ui.voice != null) 1 else 0
    var choosingVoice by remember { mutableStateOf(false) }
    Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp)) {
        BoardSection("Speed cameras", Modifier.padding(bottom = 12.dp))
        BoardGroup {
            specs.forEachIndexed { i, spec -> settingRow(spec, groupShape(i, count), SHAPES[i % SHAPES.size]) }
            var i = specs.size
            // A phone setting (which cameras the phone sends), so no S9 check.
            BoardRow(
                "Other cameras", groupShape(i, count), subtitle = ui.otherSub,
                leading = { BlobIcon(BoardIcons.Eye, SHAPES[i % SHAPES.size], BlobTone.Primary) },
                toggled = ui.includeOther,
                onToggle = onIncludeOther,
                trailing = { BoardSwitch(ui.includeOther, null) },
            )
            i++
            // A phone choice (which carried pack the phone sends), so no S9 check, as above.
            ui.voice?.let { v ->
                BoardRow(
                    "Alert voice", groupShape(i, count), subtitle = v.sub,
                    leading = { BlobIcon(DttIcons.Speaker, SHAPES[i % SHAPES.size], BlobTone.Primary) },
                    onClick = { choosingVoice = true }, onClickLabel = "Choose the alert voice", trailing = { Chevron() },
                )
                i++
            }
            BoardRow(
                ui.listTitle, groupShape(i, count), subtitle = ui.listSub,
                leading = { BlobIcon(BoardIcons.Download, SHAPES[i % SHAPES.size], BlobTone.Primary) },
                trailing = {
                    FilledTonalButton(onClick = { haptics.perform(HapticEvent.Press); onCheckNow() }, enabled = !ui.checking) {
                        Text(if (ui.checking) "Checking" else "Check now")
                    }
                },
            )
            i++
            BoardRow(
                "On the camera", groupShape(i, count), subtitle = ui.camera,
                leading = { BlobIcon(BoardIcons.Videocam, SHAPES[i % SHAPES.size], BlobTone.Primary) },
            )
            i++
            BoardRow(
                "Data sources", groupShape(i, count), subtitle = SpeedcamText.credits(ui.sources),
                leading = { BlobIcon(DttIcons.Info, SHAPES[i % SHAPES.size], BlobTone.Secondary) },
                onClick = onSources, onClickLabel = "Licences", trailing = { Chevron() },
            )
        }
        if (ui.listError || ui.cameraError) {
            Txt(
                "Alerts keep using the list already on the camera.", style = BoardText.rowSub, color = s.onSurfaceVariant,
                modifier = Modifier.padding(start = 4.dp, top = 6.dp),
            )
        }
    }
    val voice = ui.voice
    if (choosingVoice && voice != null) {
        AlertDialog(
            onDismissRequest = { choosingVoice = false },
            title = { Text("Alert voice") },
            text = {
                Column {
                    voice.options.forEach { o ->
                        Row(
                            Modifier.heightIn(min = 56.dp).selectable(selected = o.selected, role = Role.RadioButton) {
                                haptics.perform(HapticEvent.Press); onVoice(o.language); choosingVoice = false
                            },
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            RadioButton(selected = o.selected, onClick = null)
                            Column(Modifier.padding(start = 12.dp)) {
                                Text(o.label)
                                if (o.sub != o.label) Text(o.sub, style = MaterialTheme.typography.bodySmall, color = s.onSurfaceVariant)
                            }
                        }
                    }
                }
            },
            confirmButton = { PressTextButton(onClick = { choosingVoice = false }) { Text("Cancel") } },
        )
    }
}
