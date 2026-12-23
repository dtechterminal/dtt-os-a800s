package dtt.a800s.ui.system

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.logic.ProblemReport
import dtt.a800s.camera.logic.ReportKind
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trOf
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardSwitch
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticOutcomes
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Txt

/**
 * Report a problem (docs/DIAGNOSTICS.md): what happened → collect and redact → preview of every
 * file and of the issue → Save zip, Share zip, Open the GitHub form. The issue is public; the
 * screen says so before anything leaves the phone.
 */
@Composable
fun ReportScreen(vm: ReportViewModel, onBack: () -> Unit) {
    val s by vm.state.collectAsStateWithLifecycle()
    HapticOutcomes(vm.outcomes)
    LifecycleResumeEffect(Unit) {
        vm.refreshCamera()
        onPauseOrDispose {}
    }
    val back = { if (s.phase is ReportViewModel.Phase.Preview) vm.edit() else onBack() }
    BackHandler(enabled = s.phase is ReportViewModel.Phase.Preview) { vm.edit() }
    SubScreen(tr("Report a problem"), back) {
        Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            PublicNotice()
            when (val p = s.phase) {
                ReportViewModel.Phase.Edit -> EditPart(vm, s)
                ReportViewModel.Phase.Collecting -> Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    CircularProgressIndicator()
                    Txt(if (s.withCamera && s.cameraReady) tr("Collecting logs and the camera's bundle (up to a minute)…") else tr("Collecting logs…"), style = BoardText.body)
                }
                is ReportViewModel.Phase.Failed -> {
                    Txt(p.message, style = BoardText.body, color = MaterialTheme.colorScheme.error)
                    OutlinedButton(onClick = rememberHaptics().onClick(action = vm::edit)) { Text(tr("Back")) }
                }
                is ReportViewModel.Phase.Preview -> PreviewPart(vm, p.report, s.note)
            }
        }
    }
}

@Composable
private fun PublicNotice() {
    Surface(color = MaterialTheme.colorScheme.errorContainer, shape = RoundedCornerShape(18.dp), modifier = Modifier.fillMaxWidth()) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Txt(tr("GitHub issues are public"), style = BoardText.rowTitle, color = MaterialTheme.colorScheme.onErrorContainer)
            Txt(
                tr(
                    "Anyone can read what you post. The app removes GPS positions, Wi-Fi names and passwords, MAC addresses, " +
                        "serial numbers, phone numbers and e-mail addresses, and shows you every file before you share it. " +
                        "Nothing is uploaded by the app: you post the issue and attach the zip yourself.",
                ),
                style = BoardText.rowSub, color = MaterialTheme.colorScheme.onErrorContainer,
            )
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun EditPart(vm: ReportViewModel, s: ReportViewModel.State) {
    val haptics = rememberHaptics()
    BoardSection(tr("What is it about?"))
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        ReportKind.entries.forEach { k -> FilterChip(selected = s.kind == k, onClick = { if (s.kind != k) haptics.perform(HapticEvent.Tick); vm.kind(k) }, label = { Text(trOf(k.title)) }) }
    }
    // What is typed runs its own way: English in a right-to-left layout too.
    val typed = LocalTextStyle.current.copy(textDirection = TextDirection.Content)
    OutlinedTextField(s.title, vm::title, Modifier.fillMaxWidth(), textStyle = typed, label = { Text(tr("Short title")) }, singleLine = true)
    OutlinedTextField(
        s.description, vm::description, Modifier.fillMaxWidth(), textStyle = typed, minLines = 4,
        label = { Text(tr("What happened?")) }, supportingText = { Text(tr("What you did, what you expected, what you saw. When, roughly.")) },
    )
    OutlinedTextField(s.steps, vm::steps, Modifier.fillMaxWidth(), textStyle = typed, minLines = 2, label = { Text(tr("Steps to reproduce (optional)")) })
    BoardGroup {
        BoardRow(
            tr("Include the camera's logs"), groupShape(0, 1),
            subtitle = if (s.cameraReady) tr("The last boots' logs, status and versions, redacted on the camera") else tr("Connect to the camera to include them"),
            leading = { BlobIcon(BoardIcons.Videocam, BlobShapes.Cookie, BlobTone.Secondary) },
            toggled = s.withCamera && s.cameraReady, enabled = s.cameraReady, onToggle = vm::withCamera,
            trailing = { BoardSwitch(s.withCamera && s.cameraReady, null, enabled = s.cameraReady) },
        )
    }
    Button(onClick = haptics.onClick(action = vm::collect), enabled = s.canCollect, modifier = Modifier.fillMaxWidth()) { Text(tr("Collect and preview")) }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PreviewPart(vm: ReportViewModel, r: ProblemReport.Report, note: String?) {
    val context = LocalContext.current
    val haptics = rememberHaptics()
    note?.let { Txt(it, style = BoardText.body, color = MaterialTheme.colorScheme.primary) }
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Button(onClick = haptics.onClick(action = vm::openGitHub)) { Text(tr("Open GitHub issue")) }
        FilledTonalButton(onClick = haptics.onClick(action = vm::save)) { Text(tr("Save zip to Downloads")) }
        OutlinedButton(onClick = haptics.onClick { vm.share { context.startActivity(it) } }) { Text(tr("Share zip")) }
    }
    Txt(
        tr(
            "Open GitHub issue fills in the form with the text below (the newest log lines that fit). Then attach the zip " +
                "from Downloads. Check both first: you can still edit the issue on GitHub before posting.",
        ),
        style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
    BoardSection(tr("The issue"))
    Expandable(r.fields.title, "Title, description, versions and log excerpt", r.parts.first { it.name == ProblemReport.ISSUE }.text, startOpen = true)
    BoardSection(tr("Files in the zip ({0}, {1} KB)", r.parts.size, r.bytes / 1024))
    r.parts.filter { it.name != ProblemReport.ISSUE }.forEach { part ->
        Expandable(part.name, "${part.bytes / 1024} KB", part.text)
    }
    if (r.notes.isNotEmpty()) {
        BoardSection(tr("Notes"))
        r.notes.forEach { Txt(it, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant) }
    }
}

/** A file in the preview: tap to read it (the first [PREVIEW_CHARS] characters; all of it is in the zip). */
@Composable
private fun Expandable(title: String, sub: String, text: String, startOpen: Boolean = false) {
    var open by rememberSaveable(title) { mutableStateOf(startOpen) }
    BoardRow(
        title, groupShape(0, 1), subtitle = sub, onClick = { open = !open }, onClickLabel = if (open) tr("Hide") else tr("Show"),
        leading = { BlobIcon(BoardIcons.Logs, BlobShapes.Pent, BlobTone.Secondary) },
        below = if (!open) null else {
            {
                val shown = if (text.length > PREVIEW_CHARS) text.take(PREVIEW_CHARS) + "\n" + tr("… {0} more characters in the zip", text.length - PREVIEW_CHARS) else text
                Text(
                    shown, style = MONO, color = MaterialTheme.colorScheme.onSurface,
                    modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(top = 8.dp),
                )
            }
        },
    )
}

private const val PREVIEW_CHARS = 40_000
private val MONO = TextStyle(fontFamily = FontFamily.Monospace, fontSize = 11.sp, lineHeight = 15.sp)
