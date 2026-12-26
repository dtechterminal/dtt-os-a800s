package dtt.a800s.ui.settings

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.selectable
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.Feature
import dtt.a800s.camera.SettingSpec
import dtt.a800s.i18n.cameraText
import dtt.a800s.camera.logic.CardSpace
import dtt.a800s.i18n.tr
import dtt.a800s.media.MediaPicture
import dtt.a800s.media.RearMedia
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.LazySubScreen
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.common.SettingGate
import dtt.a800s.ui.common.UserGate
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.nav.NavAddonPanel
import dtt.a800s.ui.pair.AssociationUiHost
import dtt.a800s.ui.theme.Txt

/**
 * One page of Settings: the camera's settings that belong to it ([SettingsPages]) with the app's own
 * rows on the same subject. Each page has its own view model; the camera's settings are shared
 * between them, so a page shows them at once. [speedcams]: on [SettingsPage.SPEEDCAMS] only.
 */
@Composable
fun SettingsPageScreen(page: SettingsPage, vm: SettingsViewModel, speedcams: SpeedcamsViewModel?, nav: SettingsNav) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    // S9: camera settings, format, reset and unpair need the phone's biometric or screen lock
    // (which settings: SettingGate, the one switch for harmless ones).
    val gate = rememberUserGate()
    val set: (SettingSpec, String) -> Unit = { spec, value ->
        if (SettingGate.needsCheck(spec.id)) gate.check(tr("Change {0}", cameraText(spec.label))) { vm.set(spec.id, value) } else vm.set(spec.id, value)
    }
    var choosing by remember { mutableStateOf<SettingSpec?>(null) }
    val haptics = rememberHaptics()
    HapticOutcomes(vm.outcomes)
    if (speedcams != null) HapticOutcomes(speedcams.outcomes)

    // The card's space has a screen of its own, which shows what is used.
    val groups = SettingsPages.on(page, ui.groups).filter { g -> g.specs.none { CardSpace.owns(it.id) } }
    val doc = ui.doc
    val before = mutableListOf<Item>()
    val after = mutableListOf<Item>()
    // The headings of the app's own rows, where the page has camera settings too.
    var beforeTitle: String? = null
    var afterTitle: String? = null
    when (page) {
        SettingsPage.RECORDING -> if (Feature.FILES in ui.features) {
            after += Item.Nav(BoardIcons.Storage, tr("Card space"), tr("What clips take, and room for event and parking clips"), nav.cardSpace)
        }
        SettingsPage.SCREEN -> if (Feature.START_PICTURE in ui.features) {
            after += Item.Nav(BoardIcons.Photo, tr("Start picture"), tr("Your own picture while the camera starts"), nav.startPicture)
        }
        SettingsPage.NAVIGATION -> if (Feature.NAV in ui.features) {
            after += Item.Nav(BoardIcons.Download, tr("Maps"), tr("For the camera's map screen and for routes"), nav.maps)
        }
        SettingsPage.VIDEO -> if (SettingsPages.on(SettingsPage.VIDEO_ADVANCED, ui.groups).isNotEmpty()) {
            afterTitle = tr("Fine tuning")
            after += Item.Nav(BoardIcons.Tiles, SettingsPage.VIDEO_ADVANCED.title, SettingsPage.VIDEO_ADVANCED.about) { nav.page(SettingsPage.VIDEO_ADVANCED) }
        }
        SettingsPage.SOUND -> if (Feature.VOICE in ui.features) {
            afterTitle = tr("Voice")
            after += Item.Nav(DttIcons.Speaker, tr("Camera voice"), tr("Spoken warnings from the camera's own speaker, in your language"), nav.voice)
        }
        SettingsPage.CONNECTING -> before += connectingRows(vm, ui, nav)
        SettingsPage.PRIVACY -> {
            if (Feature.CLIENTS in ui.features) before += Item.Nav(BoardIcons.Shield, tr("Paired phones"), tr("Who the camera accepts; remove a lost phone"), nav.phones)
            before += mapTilesRow(vm)
            if (groups.isNotEmpty()) beforeTitle = tr("Phones and maps")
        }
        SettingsPage.APP -> before += listOf(languageRow()) + appRows(vm, nav)
        SettingsPage.ERASE -> before += eraseRows(vm, ui, gate)
        else -> Unit
    }
    val navigation = if (page == SettingsPage.NAVIGATION) nav.addon.state.collectAsStateWithLifecycle().value else null
    if (page == SettingsPage.NAVIGATION) LaunchedEffect(ui.connected) { if (ui.connected) nav.addon.refresh() }
    // The pages that are the camera's own; the others work without it.
    val needsCamera = page !in setOf(SettingsPage.CONNECTING, SettingsPage.PRIVACY, SettingsPage.APP)

    LazySubScreen(page.title, nav.back) {
        ui.message?.let { m ->
            item(key = "message") {
                Row(Modifier.padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                    Txt(m, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
                    PressTextButton(onClick = vm::messageShown) { Text(tr("OK")) }
                }
            }
        }
        val offline = ui.offline
        if (needsCamera && offline != null) {
            item(key = "camera-offline-note") {
                OfflineCard(
                    offline, Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                    extra = if (page == SettingsPage.ERASE) tr("Restart, format and reset need the camera.") else offlineExtra(ui),
                )
            }
        } else if (needsCamera && page != SettingsPage.ERASE && doc == null) {
            item(key = "camera-offline") {
                Txt(
                    if (ui.connected) tr("Reading the camera's settings…") else tr("Connecting to the camera…"), style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp),
                )
            }
        }
        // Navigation is not part of the camera's software: installed here first.
        val noNavigation = page == SettingsPage.NAVIGATION && navigation?.installed == false
        if (page == SettingsPage.NAVIGATION && navigation != null && Feature.NAV in ui.features && offline == null) {
            item(key = "addon") { NavAddonPanel(nav.addon, navigation, Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
        }
        if (before.isNotEmpty()) item(key = "own") { Section(beforeTitle, before, BlobTone.Secondary) { r, sh, b -> PlainRow(r, sh, b, BlobTone.Secondary) } }
        if (page == SettingsPage.SPEEDCAMS && speedcams != null) {
            // The camera's own speedcam_* settings, then the list.
            item(key = "speedcams") {
                val cams by speedcams.ui.collectAsStateWithLifecycle()
                SpeedcamSection(
                    cams, groups.flatMap { it.specs }, haptics,
                    settingRow = { spec, shape, blob ->
                        val value = doc?.values?.get(spec.id)
                        val pending = spec.id in ui.pending || !ui.connected
                        if (SpeedcamSettings.isLevel(spec)) {
                            LevelRow(spec, value, pending, shape, blob) { v -> set(spec, v) }
                        } else {
                            SettingRow(spec, value, pending = pending, shape = shape, blob = blob, tone = BlobTone.Primary, onSet = { v -> set(spec, v) }, onChoose = { choosing = spec })
                        }
                    },
                    onCheckNow = speedcams::checkNow, onSources = nav.licences, onIncludeOther = speedcams::setIncludeOther,
                    onVoice = speedcams::chooseVoice, onCountries = nav.speedcamCountries,
                    onImport = speedcams::importFile, onRemoveFile = speedcams::removeFile,
                )
            }
        } else if (!noNavigation) {
            groups.forEach { g ->
                val tone = toneFor(g.title)
                item(key = "group-${g.title}") {
                    // A heading that only says the page's title again is left out.
                    Section(cameraText(g.title).takeUnless { it.equals(page.title, ignoreCase = true) }, g.specs.map { Item.Setting(it) }, tone) { row, shape, blob ->
                        val spec = (row as Item.Setting).spec
                        SettingRow(
                            spec, doc?.values?.get(spec.id), pending = spec.id in ui.pending, shape = shape, blob = blob, tone = tone,
                            onSet = { v -> set(spec, v) }, onChoose = { choosing = spec },
                        )
                    }
                }
            }
        }
        if (after.isNotEmpty()) item(key = "own-after") {
            Section(afterTitle.takeIf { t -> groups.isNotEmpty() && groups.none { cameraText(it.title) == t } }, after, BlobTone.Primary) { r, sh, b -> PlainRow(r, sh, b, BlobTone.Primary) }
        }
        item(key = "end") { Spacer(Modifier.height(20.dp)) }
    }

    choosing?.let { spec ->
        val doc = ui.doc
        AlertDialog(
            onDismissRequest = { choosing = null },
            title = { Text(cameraText(spec.label)) },
            text = {
                androidx.compose.foundation.layout.Column {
                    spec.options.forEach { o ->
                        Row(
                            Modifier.heightIn(min = 48.dp).selectable(selected = doc?.values?.get(spec.id) == o.value, role = Role.RadioButton) {
                                haptics.perform(HapticEvent.Press); set(spec, o.value); choosing = null
                            },
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            RadioButton(selected = doc?.values?.get(spec.id) == o.value, onClick = null)
                            Text(cameraText(o.label), Modifier.padding(start = 12.dp))
                        }
                    }
                }
            },
            confirmButton = { PressTextButton(onClick = { choosing = null }) { Text(tr("Cancel")) } },
        )
    }
}

/** How this phone finds the camera. */
@Composable
private fun connectingRows(vm: SettingsViewModel, ui: SettingsUi, nav: SettingsNav): List<Item> {
    val context = LocalContext.current
    val car by vm.prefs.connectWithCar.collectAsStateWithLifecycle()
    var removingCar by remember { mutableStateOf(false) }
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
    val connectWithCar: (Boolean) -> Unit = { on ->
        if (on && Build.VERSION.SDK_INT >= 31 &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.BLUETOOTH_CONNECT) != PackageManager.PERMISSION_GRANTED
        ) {
            btPermission.launch(Manifest.permission.BLUETOOTH_CONNECT)
        } else {
            vm.prefs.setConnectWithCar(on)
        }
    }
    if (removingCar) {
        AlertDialog(
            onDismissRequest = { removingCar = false },
            title = { Text(ui.car?.let { tr("Remove {0}?", it.name) } ?: tr("Remove the car?")) },
            text = { Text(tr("Any car's Bluetooth starts the connection again. The camera stays paired.")) },
            confirmButton = { PressTextButton(onClick = { removingCar = false; vm.removeCar() }) { Text(tr("Remove")) } },
            dismissButton = { PressTextButton(onClick = { removingCar = false }) { Text(tr("Cancel")) } },
        )
    }
    return buildList {
        add(Item.Toggle(BoardIcons.Car, tr("Connect when the car connects"), tr("Car Bluetooth or Android Auto"), car, onChange = connectWithCar))
        // UI-6, Android 13+: one chosen car (its own CDM association) instead of any car kit.
        if (car && ui.carChoiceSupported) {
            val chosen = ui.car
            add(
                if (chosen == null) Item.Nav(
                    BoardIcons.Car, tr("Choose your car's Bluetooth"),
                    if (ui.carChoosing) tr("Waiting for Android…") else tr("Only that car starts the connection. Android asks you once."),
                ) { vm.chooseCar() }
                else Item.Nav(BoardIcons.Car, tr("Car: {0}", chosen.name), tr("Starts the connection when it connects. Tap to remove.")) { removingCar = true },
            )
        }
        if (car && ui.carStartMissing) {
            // Without a CDM association Android blocks the car triggers' background start.
            add(
                Item.Nav(
                    BoardIcons.Link, tr("Let the car start the connection"),
                    if (ui.carStartAsking) tr("Waiting for Android…") else tr("Android asks you once. Have the camera on and nearby."),
                ) { vm.allowCarStart() },
            )
        }
        add(Item.Badge(BoardIcons.Tiles, tr("Quick Settings tile and widget"), tr("Connect by hand at any time"), tr("Always on##tile"), nav.system))
    }
}

@Composable
private fun mapTilesRow(vm: SettingsViewModel): Item {
    val tiles by vm.prefs.mapTiles.collectAsStateWithLifecycle()
    return Item.Toggle(
        BoardIcons.Route, tr("Map tiles from OpenStreetMap"),
        if (tiles) tr("Trip and clip maps load map pictures from openstreetmap.org, which tells it roughly where you drove, and lettering and symbols from versatiles.org")
        else tr("Routes are drawn on a plain background; nothing is fetched"),
        tiles, onChange = vm.prefs::setMapTiles,
    )
}

/** The app itself: how it looks here and in the car, and whose work it uses. */
@Composable
private fun appRows(vm: SettingsViewModel, nav: SettingsNav): List<Item> {
    val context = LocalContext.current
    val haptics = rememberHaptics()
    val dark by vm.prefs.darkTheme.collectAsStateWithLifecycle()
    var picture by remember { mutableStateOf(MediaPicture.current(context)) }
    var choosingPicture by remember { mutableStateOf(false) }
    if (choosingPicture) {
        AlertDialog(
            onDismissRequest = { choosingPicture = false },
            title = { Text(tr("Media card picture")) },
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
            confirmButton = { PressTextButton(onClick = { choosingPicture = false }) { Text(tr("Cancel")) } },
        )
    }
    return listOf(
        Item.Toggle(DttIcons.Moon, tr("Dark theme"), tr("Always dark, also when the phone is light"), dark, onChange = vm.prefs::setDarkTheme),
        // Android Auto shows both: "A800S rear" (this app, the media card) and "A800S live"
        // (the dtt.a800s.live package, the live view). Only the card's picture is a choice.
        Item.Nav(BoardIcons.Car, tr("Android Auto media card picture"), when (picture) {
            RearMedia.Picture.FIT -> tr("Fit 16:9: the whole picture, smaller, on a blurred backdrop")
            RearMedia.Picture.CROP_4_3 -> tr("4:3 crop: the middle of the picture, as wide as the card")
            RearMedia.Picture.SQUARE -> tr("Square fill: the middle of the picture filling the card")
        }) { choosingPicture = true },
        Item.Nav(DttIcons.Info, tr("Licences and data sources"), tr("Speed-camera and map data credits, fonts and libraries"), nav.licences),
    )
}

/** What stops the camera, erases something or ends the pairing; each asks first. */
@Composable
private fun eraseRows(vm: SettingsViewModel, ui: SettingsUi, gate: UserGate): List<Item> {
    var confirm by remember { mutableStateOf<CameraAction?>(null) }
    var unpair by remember { mutableStateOf(false) }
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
            dismissButton = { PressTextButton(onClick = { confirm = null }) { Text(tr("Cancel")) } },
        )
    }
    if (unpair) {
        AlertDialog(
            onDismissRequest = { unpair = false },
            title = { Text(tr("Unpair this camera?")) },
            text = { Text(tr("The camera stops accepting this phone, and this phone forgets the camera. You'll need the camera's QR code and Allow button to pair again.")) },
            confirmButton = { PressTextButton(onClick = { unpair = false; gate.check(tr("Unpair the camera")) { vm.unpair() } }) { Text(tr("Unpair")) } },
            dismissButton = { PressTextButton(onClick = { unpair = false }) { Text(tr("Cancel")) } },
        )
    }
    when (ui.reset) {
        ResetStep.Idle -> Unit
        ResetStep.Working -> AlertDialog(
            onDismissRequest = {},
            title = { Text(tr("Resetting")) },
            text = { Text(tr("Waiting for the camera…")) },
            confirmButton = {},
        )
        ResetStep.Unconfirmed -> AlertDialog(
            onDismissRequest = vm::dismissReset,
            title = { Text(tr("No answer from the camera")) },
            text = { Text(tr("It may have been reset. If this phone can't connect to it any more, pair again.")) },
            confirmButton = { PressTextButton(onClick = vm::pairAfterReset) { Text(tr("Pair again")) } },
            dismissButton = { PressTextButton(onClick = vm::dismissReset) { Text(tr("Not now")) } },
        )
    }
    when (val step = ui.unpair) {
        UnpairStep.Idle -> Unit
        UnpairStep.Working -> AlertDialog(
            onDismissRequest = {},
            title = { Text(tr("Unpairing")) },
            text = { Text(tr("Telling the camera to forget this phone…")) },
            confirmButton = {},
        )
        is UnpairStep.Failed -> AlertDialog(
            onDismissRequest = vm::dismissUnpair,
            title = { Text(tr("Couldn't unpair")) },
            text = {
                Text(
                    step.reason + "\n\n" +
                        tr("The pairing is still on this phone. You can forget the camera on this phone only: the camera will still accept this phone's key until it is removed there (Reset camera removes every phone)."),
                )
            },
            confirmButton = {
                Row {
                    PressTextButton(onClick = { gate.check(tr("Forget the camera on this phone")) { vm.forgetOnThisPhoneOnly() } }) { Text(tr("Forget on this phone only")) }
                    PressTextButton(onClick = vm::unpair) { Text(tr("Try again")) }
                }
            },
            dismissButton = { PressTextButton(onClick = vm::dismissUnpair) { Text(tr("Cancel")) } },
        )
    }
    return buildList {
        if (Feature.ACTIONS in ui.features) {
            add(Item.Nav(BoardIcons.Videocam, tr("Restart camera"), null) { confirm = CameraAction.REBOOT })
            add(Item.Nav(BoardIcons.Storage, tr("Format card"), tr("Erases everything on the card, also locked clips, and names it DTTOS")) { confirm = CameraAction.FORMAT_SD })
            add(Item.Nav(BoardIcons.Delete, tr("Reset camera"), tr("Back to factory settings. The Wi-Fi password changes and every phone must pair again")) { confirm = CameraAction.FACTORY_RESET })
        }
        add(Item.Nav(BoardIcons.Link, ui.cameraName?.let { tr("Unpair {0}", it) } ?: tr("Unpair camera"), tr("The camera forgets this phone, and this phone forgets the camera")) { unpair = true })
    }
}
