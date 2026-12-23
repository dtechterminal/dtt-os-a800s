package dtt.a800s.ui.pair

import android.Manifest
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicSecureTextField
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.InputTransformation
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.maxLengthTrim
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.OffsetMapping
import androidx.compose.ui.text.input.TransformedText
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.R
import dtt.a800s.connection.WifiSharingWords
import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.camera.logic.PairingRules
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.common.rememberLocalNetworkGate
import dtt.a800s.ui.haptics.HapticChanges
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt

/*
 * Pair → Scan (or the typed code) → Android's chooser (PairAllow) → Approve on the camera →
 * PairDone (UI-12), drawn as the Pair, PairCode and PairDone boards. The boards show Draft 3's
 * typed six-digit code; UI-12 made the camera's QR code the main path and the code the fallback,
 * so the step cards, the scanner and the Approve step are in the same language. PairAllow is
 * Android's own Companion Device Manager sheet over this screen.
 */
@Composable
fun PairScreen(vm: PairingViewModel, ui: PendingAssociationUi, fake: FakeCameraRepository?, onDone: () -> Unit) {
    val step by vm.step.collectAsStateWithLifecycle()
    val haptics = rememberHaptics()
    var lanDenied by remember { mutableStateOf(false) }
    val lan = rememberLocalNetworkGate { lanDenied = true }
    AssociationUiHost(ui)
    HapticChanges(vm.step, eventFor = ::pairHaptic)
    Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.surface)) {
        when (val s = step) {
            is PairStep.Intro -> Intro(s, fake, lanDenied, vm.keepsOtherWifi, onScan = { lan(vm::scan) }, onCode = { lan(vm::enterCodeInstead) })
            is PairStep.Scan -> Scan(s, fake, onText = { if (vm.onScanned(it)) haptics.perform(HapticEvent.Success) }, onCode = vm::enterCodeInstead, onCancel = vm::cancel)
            is PairStep.Finding -> Waiting(
                tr("Looking for your camera"),
                if (s.exact) tr("Allow the connection when Android asks.") else tr("Choose it when Android asks. Only cameras named DTT-A800S are shown."),
            )
            is PairStep.Joining -> Waiting(tr("Connecting to {0}", s.ssid), tr("This takes a few seconds."))
            is PairStep.EnterCode -> EnterCode(s, fake, vm::submitCode, vm::cancel, onKey = { haptics.perform(HapticEvent.Key) })
            is PairStep.Approval -> Approval(s, fake, vm::cancel)
            is PairStep.Done -> Done(s, vm.keepsOtherWifi, onDone)
            is PairStep.Failed -> Page(top = 24.dp, bottom = { BigButton(tr("Try again"), vm::retry) }) {
                Hero(spinning = false)
                CenterTitle(s.title)
                CenterText(s.message)
            }
        }
    }
}

/**
 * What a step of pairing feels like: Error each time one says that something is wrong (wrong code,
 * denied, timed out, an unusable QR code), a tick when the camera waits for Approve, Success when
 * paired. A recognised QR code has its Success where it is scanned.
 */
internal fun pairHaptic(before: PairStep, now: PairStep): HapticEvent? = when (now) {
    is PairStep.Failed -> HapticEvent.Error
    is PairStep.EnterCode -> if (now.error != null) HapticEvent.Error else null
    is PairStep.Scan -> if (now.error != null) HapticEvent.Error else null
    // This step comes again each second with the time left.
    is PairStep.Approval -> if (before !is PairStep.Approval) HapticEvent.Tick else null
    is PairStep.Done -> HapticEvent.Success
    is PairStep.Intro, is PairStep.Finding, is PairStep.Joining -> null
}

/**
 * A pairing page: [top] dp below the status bar (the boards' padding minus their 28 dp bar),
 * 22 dp sides, 14 dp gaps, and [bottom] pinned to the foot when the content is short.
 */
@Composable
private fun Page(top: androidx.compose.ui.unit.Dp, onBack: (() -> Unit)? = null, bottom: @Composable ColumnScope.() -> Unit = {}, content: @Composable ColumnScope.() -> Unit) {
    BoxWithConstraints(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
        val minH = maxHeight
        Column(
            Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).heightIn(min = minH).padding(bottom = 20.dp),
            verticalArrangement = Arrangement.SpaceBetween,
        ) {
            Column {
                if (onBack != null) {
                    Row(Modifier.fillMaxWidth().heightIn(min = 56.dp).padding(horizontal = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                        IconButton(onClick = rememberHaptics().onClick(action = onBack), modifier = Modifier.size(48.dp)) { Icon(BoardIcons.Back, contentDescription = tr("Back"), modifier = Modifier.size(22.dp)) }
                    }
                }
                Column(Modifier.fillMaxWidth().padding(start = 22.dp, end = 22.dp, top = top), verticalArrangement = Arrangement.spacedBy(14.dp), content = content)
            }
            Column(Modifier.fillMaxWidth().padding(start = 22.dp, end = 22.dp, top = 14.dp), verticalArrangement = Arrangement.spacedBy(4.dp), content = bottom)
        }
    }
}

/** The dash cam on an indigo cookie (Pair board, 196 dp); the cookie turns while it looks for the camera. */
@Composable
private fun Hero(spinning: Boolean, paired: Boolean = false) {
    val angle = if (spinning) {
        val t = rememberInfiniteTransition(label = "find")
        t.animateFloat(0f, 360f, infiniteRepeatable(tween(6400, easing = LinearEasing), RepeatMode.Restart), label = "spin").value
    } else 0f
    val fixed = LocalFixedColors.current
    Box(Modifier.fillMaxWidth().height(196.dp), contentAlignment = Alignment.Center) {
        if (!paired) {
            Box(Modifier.size(184.dp).rotate(angle).clip(BlobShapes.Cookie).background(MaterialTheme.colorScheme.primaryContainer)
                .semantics { if (spinning) contentDescription = tr("Looking for the camera") })
        }
        Image(painterResource(R.drawable.art_dashcam), contentDescription = tr("The A800S dash cam"), modifier = Modifier.width(214.dp).aspectRatio(320f / 214f))
        if (paired) {
            // PairDone: a green cookie with a tick, 62 dp right of centre, 4 dp from the top.
            Box(
                Modifier.align(Alignment.TopCenter).offset(x = 62.dp + 32.dp, y = 4.dp).size(64.dp).clip(BlobShapes.Cookie).background(fixed.goodContainer),
                contentAlignment = Alignment.Center,
            ) { Icon(BoardIcons.Check, contentDescription = null, tint = fixed.onGoodContainer, modifier = Modifier.size(30.dp)) }
        }
    }
}

@Composable
private fun CenterTitle(text: String) = Txt(
    text, Dt.style(32f, 500, width = 112, lineHeight = 1.1f), Modifier.fillMaxWidth().semantics { heading() },
    color = MaterialTheme.colorScheme.onSurface, textAlign = TextAlign.Center,
)

@Composable
private fun CenterText(text: String, modifier: Modifier = Modifier) = Txt(
    text, Dt.style(14.5f), modifier.fillMaxWidth(), color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center,
)

@Composable
private fun PageTitle(text: String) = Txt(text, BoardText.bigTitle, Modifier.semantics { heading() }, color = MaterialTheme.colorScheme.onSurface)

@Composable
private fun Para(text: String, modifier: Modifier = Modifier) = Txt(text, Dt.style(14.5f), modifier, color = MaterialTheme.colorScheme.onSurfaceVariant)

@Composable
private fun Note(text: String, error: Boolean = false) = Txt(
    text, Dt.style(13f), Modifier.semantics { liveRegion = LiveRegionMode.Polite },
    color = if (error) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
)

/** The quiet link under the main button (board: 14 sp 600, primary, 44 dp). */
@Composable
private fun TextLink(text: String, onClick: () -> Unit) {
    val press = rememberHaptics().onClick(action = onClick)
    Box(
        Modifier.fillMaxWidth().heightIn(min = 44.dp).clip(RoundedCornerShape(22.dp)).clickable(role = Role.Button, onClick = press),
        contentAlignment = Alignment.Center,
    ) { Txt(text, Dt.style(14f, 600), color = MaterialTheme.colorScheme.primary, textAlign = TextAlign.Center) }
}

@Composable
private fun Intro(s: PairStep.Intro, fake: FakeCameraRepository?, lanDenied: Boolean, keepsOtherWifi: Boolean, onScan: () -> Unit, onCode: () -> Unit) {
    Page(
        top = 24.dp,
        bottom = {
            BigButton(tr("Scan the QR code"), onScan, icon = BoardIcons.Photo)
            TextLink(tr("Enter the code instead"), onCode)
        },
    ) {
        Hero(spinning = false)
        CenterTitle(tr("Pair your A800S"))
        CenterText(s.reset ?: tr("Turn the camera on. Pairing happens once, over the camera's own Wi-Fi. No account, and nothing leaves the car."), Modifier.padding(bottom = 6.dp))
        BoardGroup {
            BoardRow(
                tr("Scan the code on the camera"), groupShape(0, 3), subtitle = tr("Press Pair a phone on it to show the code"),
                leading = { BlobIcon(BoardIcons.Monitor, BlobShapes.Cookie, BlobTone.Primary) },
            )
            BoardRow(
                tr("Android asks once"), groupShape(1, 3), subtitle = tr("Allow DTT Dashcam to manage the camera"),
                leading = { BlobIcon(BoardIcons.Shield, BlobShapes.Clover, BlobTone.Secondary) },
            )
            BoardRow(
                tr("After that, no prompts"), groupShape(2, 3),
                subtitle = if (keepsOtherWifi) tr("Connects when you start driving. Your phone keeps its internet.") else tr("Connects when you start driving."),
                leading = { BlobIcon(BoardIcons.Car, BlobShapes.Pent, BlobTone.Tertiary) },
            )
        }
        s.note?.let { Note(it, error = true) }
        WifiSharingWords.note(keepsOtherWifi)?.let { Note(it) }
        if (lanDenied) Note(tr("To talk to the camera over its Wi-Fi, allow DTT Dashcam to find and connect to nearby devices."), error = true)
        if (fake != null) {
            val d by fake.display.collectAsStateWithLifecycle()
            SimulatedHint(if (d.pairingOpen) "The simulated camera is in pairing mode." else "The simulated camera isn't in pairing mode.")
            if (!d.pairingOpen) TextLink("Press its Pair a phone button", fake::openPairingWindow)
        }
    }
}

@Composable
private fun Scan(s: PairStep.Scan, fake: FakeCameraRepository?, onText: (String) -> Unit, onCode: () -> Unit, onCancel: () -> Unit) {
    Page(top = 4.dp, onBack = onCancel, bottom = { TextLink(tr("Enter the code instead"), onCode) }) {
        PageTitle(tr("Scan the camera's QR code"))
        Para(tr("Point the phone at the code on the A800S display. It carries the camera's Wi-Fi details, so there is nothing to type."))
        QrScanner(
            onText = onText,
            modifier = Modifier.fillMaxWidth().aspectRatio(1f).clip(RoundedCornerShape(22.dp))
                .border(2.dp, MaterialTheme.colorScheme.primary, RoundedCornerShape(22.dp)),
            denied = {
                Para(tr("The app needs the camera only to read this code. You can enter the code and Wi-Fi passphrase from the camera display instead."))
            },
        )
        s.error?.let { Note(it, error = true) }
        if (fake != null) {
            val d by fake.display.collectAsStateWithLifecycle()
            val qr = d.qr
            if (qr != null) {
                SimulatedHint("The simulated camera shows a QR code. The phone's camera can't see it.")
                TextLink("Use the simulated camera's code") { onText(qr) }
            } else {
                SimulatedHint("The simulated camera isn't in pairing mode.")
                TextLink("Press its Pair a phone button", fake::openPairingWindow)
            }
        }
    }
}

/** Finding and joining: the Pair board's hero with the cookie turning (PairAllow's sheet comes over it). */
@Composable
private fun Waiting(title: String, text: String) {
    Page(top = 24.dp) {
        Hero(spinning = true)
        CenterTitle(title)
        CenterText(text)
    }
}

/** The A800S display drawn as on the PairCode board: 252 dp body, 228 × 130 screen, four buttons. */
@Composable
private fun CameraDisplay(top: String, big: String, bottom: String?, bigDescription: String? = null) {
    Column(
        Modifier.width(252.dp).clip(RoundedCornerShape(16.dp)).background(Color(0xFF18191C))
            .border(1.dp, MaterialTheme.colorScheme.outlineVariant, RoundedCornerShape(16.dp))
            .padding(start = 12.dp, end = 12.dp, top = 12.dp, bottom = 16.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Column(
            Modifier.width(228.dp).height(130.dp).clip(RoundedCornerShape(4.dp)).background(Color(0xFF0D0E13)),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterVertically),
        ) {
            Txt(top, Dt.style(9f), color = Color(0xFFE4E1E9))
            Txt(
                big, Dt.style(28f, 700, width = 125, tracking = 0.1f), color = Color.White,
                modifier = if (bigDescription != null) Modifier.semantics { contentDescription = bigDescription } else Modifier,
            )
            if (bottom != null) Txt(bottom, Dt.style(9f), color = Color(0xFFC7C5D0))
        }
        Row(horizontalArrangement = Arrangement.spacedBy(22.dp)) {
            repeat(4) { Box(Modifier.size(width = 30.dp, height = 6.dp).clip(RoundedCornerShape(3.dp)).background(Color(0xFF3D4046))) }
        }
    }
}

/** "482913" shown as "482 913". */
private object CodeGrouping : VisualTransformation {
    override fun filter(text: AnnotatedString): TransformedText {
        val t = text.text
        val out = if (t.length > 3) t.substring(0, 3) + " " + t.substring(3) else t
        return TransformedText(AnnotatedString(out), object : OffsetMapping {
            override fun originalToTransformed(offset: Int) = if (offset > 3) offset + 1 else offset
            override fun transformedToOriginal(offset: Int) = if (offset > 3) offset - 1 else offset.coerceAtMost(t.length)
        })
    }
}

@Composable
private fun FieldLabel(text: String) = Txt(text, Dt.style(13f, 600), color = MaterialTheme.colorScheme.primary)

@Composable
private fun EnterCode(s: PairStep.EnterCode, fake: FakeCameraRepository?, onSubmit: (String, String) -> Unit, onCancel: () -> Unit, onKey: () -> Unit) {
    var code by rememberSaveable { mutableStateOf("") }
    // Not saveable: the passphrase stays out of the saved instance state.
    val passphrase = remember { TextFieldState() }
    val ready = PairingRules.isCompleteCode(code) && (!s.needsPassphrase || PairingRules.isPassphrase(passphrase.text.toString().trim()))
    val submit = { if (ready && !s.busy) { onSubmit(code, passphrase.text.toString()); code = "" } }
    val colors = MaterialTheme.colorScheme
    Page(
        top = 4.dp, onBack = onCancel,
        bottom = {
            BigButton(if (s.busy) tr("Pairing…") else tr("Pair"), submit, icon = if (s.busy) null else BoardIcons.Check, enabled = !s.busy && ready)
        },
    ) {
        PageTitle(tr("Enter the code on the camera"))
        Para(
            listOfNotNull(
                tr("The {0} display is showing a 6-digit code. It proves this phone is in the car.", s.ssid?.let(PairingRules::suffix) ?: "A800S"),
                if (s.needsPassphrase) tr("The display also shows the Wi-Fi passphrase.") else null,
            ).joinToString(" "),
        )
        Box(Modifier.fillMaxWidth().padding(vertical = 8.dp), contentAlignment = Alignment.Center) {
            CameraDisplay(tr("Pair a phone: enter this code in the app"), "••• •••", s.ssid)
        }
        FieldLabel(tr("Pairing code"))
        BasicTextField(
            value = code,
            onValueChange = { v ->
                val n = PairingRules.normalizeCode(v)
                if (n.length > code.length) onKey()
                code = n
            },
            enabled = !s.busy,
            singleLine = true,
            // Left to right in every language: a right-to-left line would swap the two groups of digits.
            textStyle = Dt.style(36f, 700, width = 122, tracking = 0.14f).copy(color = colors.onSurface, textAlign = TextAlign.Center, textDirection = TextDirection.Ltr),
            cursorBrush = SolidColor(colors.primary),
            visualTransformation = CodeGrouping,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword, imeAction = if (s.needsPassphrase) ImeAction.Next else ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { submit() }),
            modifier = Modifier.fillMaxWidth().semantics { contentDescription = tr("Pairing code") },
            decorationBox = { inner ->
                Box(
                    Modifier.fillMaxWidth().height(76.dp).clip(RoundedCornerShape(22.dp)).background(colors.surfaceContainerLowest)
                        .border(2.dp, if (s.error != null) colors.error else colors.primary, RoundedCornerShape(22.dp)),
                    contentAlignment = Alignment.Center,
                ) {
                    if (code.isEmpty()) Txt("000 000", Dt.style(36f, 700, width = 122, tracking = 0.14f), color = colors.outline)
                    inner()
                }
            },
        )
        if (s.needsPassphrase) {
            FieldLabel(tr("Wi-Fi passphrase"))
            val focus = remember { MutableInteractionSource() }
            val focused by focus.collectIsFocusedAsState()
            BasicSecureTextField(
                state = passphrase,
                enabled = !s.busy,
                inputTransformation = InputTransformation.maxLengthTrim(63),
                textStyle = Dt.style(18f, 500).copy(color = colors.onSurface, textDirection = TextDirection.Ltr),
                cursorBrush = SolidColor(colors.primary),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
                onKeyboardAction = { submit() },
                interactionSource = focus,
                modifier = Modifier.fillMaxWidth().semantics { contentDescription = tr("Wi-Fi passphrase") },
                decorator = { inner ->
                    Box(
                        Modifier.fillMaxWidth().height(56.dp).clip(RoundedCornerShape(18.dp)).background(colors.surfaceContainerLowest)
                            .border(if (focused) 2.dp else 1.dp, if (focused) colors.primary else colors.outline, RoundedCornerShape(18.dp))
                            .padding(horizontal = 18.dp),
                        contentAlignment = Alignment.CenterStart,
                    ) { inner() }
                },
            )
        }
        Note(
            s.error ?: s.progress ?: trn(s.attemptsLeft, "{0} try left. No code on the display? Press Menu on the camera, then Pair a phone.", "{0} tries left. No code on the display? Press Menu on the camera, then Pair a phone."),
            error = s.error != null,
        )
        if (s.busy) CircularWavyProgressIndicator(Modifier.size(32.dp).align(Alignment.CenterHorizontally))
        if (fake != null) {
            val d by fake.display.collectAsStateWithLifecycle()
            d.code?.let { SimulatedHint("The simulated camera shows $it" + if (s.needsPassphrase) " and the passphrase ${fake.passphrase}" else "") }
        }
    }
}

/** The camera asks for a button press; both screens show the same 4-digit check code (UI-12). */
@Composable
private fun Approval(s: PairStep.Approval, fake: FakeCameraRepository?, onCancel: () -> Unit) {
    Page(top = 4.dp, onBack = onCancel, bottom = { TextLink(tr("Cancel"), onCancel) }) {
        PageTitle(tr("Press Allow on the camera"))
        Para(tr("Check that the camera shows the same number, then press Allow there."))
        Box(Modifier.fillMaxWidth().padding(vertical = 8.dp), contentAlignment = Alignment.Center) {
            CameraDisplay(
                tr("Pair this phone?"), s.checkCode.ifEmpty { "––––" }.toList().joinToString(" "), tr("Allow · Deny"),
                bigDescription = tr("Check code {0}", s.checkCode.toList().joinToString(" ")),
            )
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            CircularWavyProgressIndicator(Modifier.size(28.dp))
            Txt(
                s.expiresInS?.let { tr("Waiting for the camera · {0} s left", it) } ?: tr("Waiting for the camera…"),
                Dt.style(14.5f, 500), Modifier.semantics { liveRegion = LiveRegionMode.Polite }, color = MaterialTheme.colorScheme.onSurface,
            )
        }
        Note(tr("If the numbers differ, press Deny on the camera: another device may be in the middle."))
        if (fake != null) {
            val d by fake.display.collectAsStateWithLifecycle()
            d.approval?.let { a ->
                SimulatedHint("The simulated camera asks: pair ${a.clientName}? It shows ${a.checkCode}.")
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Box(Modifier.weight(1f)) { TextLink("Press Allow") { fake.pressApprove() } }
                    Box(Modifier.weight(1f)) { TextLink("Press Deny") { fake.pressDeny() } }
                }
            }
        }
    }
}

@Composable
private fun Done(s: PairStep.Done, keepsOtherWifi: Boolean, onDone: () -> Unit) {
    val notify = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { onDone() }
    val asksNotifications = Build.VERSION.SDK_INT >= 33
    Page(
        top = 28.dp,
        bottom = {
            if (asksNotifications) {
                Note(tr("Android then asks to show notifications: impacts, and Lock clip from the notification."))
                Spacer(Modifier.height(8.dp))
            }
            BigButton(tr("Open A800S"), { if (asksNotifications) notify.launch(Manifest.permission.POST_NOTIFICATIONS) else onDone() })
        },
    ) {
        Hero(spinning = false, paired = true)
        CenterTitle(tr("Paired"))
        CenterText(tr("A800S · {0}. This was the only time you had to confirm anything.", s.cameraName), Modifier.padding(bottom = 6.dp))
        BoardGroup {
            BoardRow(
                tr("Connects by itself"), groupShape(0, 3), subtitle = tr("When your car's Bluetooth or Android Auto connects, or from the Quick Settings tile"),
                leading = { BlobIcon(BoardIcons.Car, BlobShapes.Cookie, BlobTone.Primary) },
            )
            BoardRow(
                tr("Your phone keeps its internet"), groupShape(1, 3), subtitle = WifiSharingWords.pairingRow(keepsOtherWifi),
                leading = { BlobIcon(BoardIcons.Wifi, BlobShapes.Clover, BlobTone.Secondary) },
            )
            BoardRow(
                tr("At home"), groupShape(2, 3), subtitle = tr("The camera joins your home Wi-Fi and syncs event clips to your own NAS"),
                leading = { BlobIcon(BoardIcons.Nas, BlobShapes.Pent, BlobTone.Tertiary) },
            )
        }
    }
}

/** Simulated builds only: what the pretend camera is doing. */
@Composable
private fun SimulatedHint(text: String) {
    Txt(
        text, Dt.style(13f),
        Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(MaterialTheme.colorScheme.secondaryContainer).padding(14.dp),
        color = MaterialTheme.colorScheme.onSecondaryContainer,
    )
}
