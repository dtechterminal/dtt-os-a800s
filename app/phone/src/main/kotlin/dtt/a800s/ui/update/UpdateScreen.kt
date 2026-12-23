package dtt.a800s.ui.update

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.Feature
import dtt.a800s.camera.UpdateState
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.haptics.HapticChanges
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.home.meterStroke
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.platform.LocalContext
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSwitch
import dtt.a800s.ui.common.SectionTitle
import dtt.a800s.update.AndroidAppSide
import dtt.a800s.update.AppJob
import dtt.a800s.update.AppTarget
import dtt.a800s.update.CameraEligibility
import dtt.a800s.update.CameraJob
import dtt.a800s.update.CameraUpdateRules
import dtt.a800s.update.UpdateCards
import dtt.a800s.update.UpdateProgress
import dtt.a800s.update.UpdateRecord
import dtt.a800s.update.UpdateWords
import dtt.a800s.update.Updates
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn

data class UpdateUi(
    val record: UpdateRecord = UpdateRecord(),
    val progress: UpdateProgress = UpdateProgress(),
    val connected: Boolean = false,
    /** The connected camera takes updates over the API (`hello.features` has `update`). */
    val cameraTakesUpdates: Boolean = false,
    val paired: Boolean = false,
)

/** Settings › Software update: this app and the camera, from the GitHub releases ([Updates]). */
class UpdateViewModel(
    private val updates: Updates,
    session: CameraSession,
    val targets: List<AppTarget>,
) : ViewModel() {
    val ui: StateFlow<UpdateUi> = combine(updates.record, updates.progress, session.connection, session.features, session.paired) { r, p, c, f, paired ->
        UpdateUi(r, p, c is ConnectionState.Connected, Feature.UPDATE in f, paired != null)
    }.stateIn(viewModelScope, SharingStarted.Eagerly, UpdateUi(updates.record.value, updates.progress.value))

    fun checkNow() = updates.checkNow()
    fun installCamera() = updates.installCamera()
    fun installApps() = updates.installApps()
    fun dismissResult() = updates.dismissCameraResult()
    fun setMobileData(on: Boolean) = updates.setAllowMobileData(on)
}

/** 1 on the phone, 2 to the camera, 3 install, 4 restart and confirm; the step under way (0: none). */
private fun stepOf(stage: CameraJob.Stage?): Int = when (stage) {
    CameraJob.Stage.DOWNLOADING -> 1
    CameraJob.Stage.DOWNLOADED, CameraJob.Stage.UPLOADING -> 2
    CameraJob.Stage.READY, CameraJob.Stage.INSTALLING -> 3
    CameraJob.Stage.RESTARTING -> 4
    CameraJob.Stage.DONE -> 5
    null, CameraJob.Stage.ROLLED_BACK, CameraJob.Stage.FAILED -> 0
}

/**
 * What the update does while the user looks at it: its end, something new that went wrong, and a tick
 * for each step the camera's update comes further and for a check that is done.
 */
internal fun updateHaptic(before: UpdateUi, now: UpdateUi): HapticEvent? {
    val was = before.record.camera?.stage
    val stage = now.record.camera?.stage
    val failedApps = { ui: UpdateUi -> ui.record.apps.filter { it.stage == AppJob.Stage.FAILED }.map { it.release.packageName } }
    return when {
        stage != was && stage == CameraJob.Stage.DONE -> HapticEvent.Success
        stage != was && (stage == CameraJob.Stage.FAILED || stage == CameraJob.Stage.ROLLED_BACK) -> HapticEvent.Error
        (failedApps(now) - failedApps(before).toSet()).isNotEmpty() -> HapticEvent.Error
        now.progress.message != null && now.progress.message != before.progress.message -> HapticEvent.Error
        was != null && stepOf(stage) > stepOf(was) && stepOf(was) > 0 -> HapticEvent.Tick
        before.progress.checking && !now.progress.checking -> HapticEvent.Tick
        else -> null
    }
}

/**
 * Update board: the camera's update first (a loading blob while something runs, the step's
 * headline, the transfer as a big MB figure over a wavy progress bar, the four steps), then this
 * app, then the release check and the data setting. Installing on the camera is always the
 * user's tap, and the screen says that the camera restarts.
 */
@Composable
fun UpdateScreen(vm: UpdateViewModel, onBack: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val r = ui.record
    val p = ui.progress
    val job = r.camera
    val s = MaterialTheme.colorScheme
    val context = LocalContext.current
    val camRelease = job?.release ?: r.index?.camera
    val tooOld = camRelease?.let { c -> r.cameraCounter?.let { CameraUpdateRules.eligibility(it, c) as? CameraEligibility.TooOld } }
        ?.takeIf { job == null || job.stage in setOf(CameraJob.Stage.DOWNLOADING, CameraJob.Stage.DOWNLOADED) }
    val busy = job?.stage in setOf(CameraJob.Stage.UPLOADING, CameraJob.Stage.INSTALLING, CameraJob.Stage.RESTARTING) ||
        (job?.stage == CameraJob.Stage.DOWNLOADING && p.cameraDownload != null)
    val failed = job?.stage == CameraJob.Stage.FAILED || job?.stage == CameraJob.Stage.ROLLED_BACK
    val step = stepOf(job?.stage)
    HapticChanges(vm.ui, eventFor = ::updateHaptic)
    SubScreen(tr("Software update"), onBack) {
        Column(Modifier.fillMaxWidth().padding(start = 24.dp, end = 24.dp, top = 16.dp, bottom = 8.dp), verticalArrangement = Arrangement.spacedBy(22.dp)) {
            Column(Modifier.fillMaxWidth().padding(top = 8.dp), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(16.dp)) {
                if (busy) {
                    Spinner(Modifier.size(84.dp), s.primary)
                } else {
                    val bad = failed || tooOld != null
                    Box(Modifier.size(84.dp).clip(BlobShapes.Sunny).background(if (bad) s.errorContainer else s.primary), contentAlignment = Alignment.Center) {
                        Icon(
                            if (bad) BoardIcons.Close else if (job == null || job.stage == CameraJob.Stage.DONE) BoardIcons.Check else BoardIcons.PhoneUpdate,
                            contentDescription = null, tint = if (bad) s.onErrorContainer else s.onPrimary, modifier = Modifier.size(36.dp),
                        )
                    }
                }
                val v = camRelease?.version
                val headline = when (job?.stage) {
                    null -> when {
                        tooOld != null -> tr("Update the camera another way")
                        !ui.paired -> tr("No camera paired")
                        r.cameraVersion != null -> tr("Camera up to date")
                        else -> tr("Camera update")
                    }
                    CameraJob.Stage.DOWNLOADING -> tr("Downloading DTT Dashcam {0}", v)
                    CameraJob.Stage.DOWNLOADED -> if (tooOld != null) tr("Update the camera another way") else tr("DTT Dashcam {0} is ready", v)
                    CameraJob.Stage.UPLOADING -> tr("Sending to camera")
                    CameraJob.Stage.READY -> tr("Ready to install")
                    CameraJob.Stage.INSTALLING -> tr("Installing")
                    CameraJob.Stage.RESTARTING -> tr("Restarting the camera")
                    else -> UpdateWords.cameraResult(job).first
                }
                Txt(headline, style = Dt.style(28f, 500, width = 112, lineHeight = 1.2f), textAlign = TextAlign.Center, modifier = Modifier.semantics { heading() })
            }
            val frac = when (job?.stage) {
                CameraJob.Stage.DOWNLOADING -> p.cameraDownload
                CameraJob.Stage.UPLOADING -> p.cameraUpload
                CameraJob.Stage.INSTALLING -> p.cameraStatus?.takeIf { it.state == UpdateState.INSTALLING }?.progressPct?.let { it / 100f }
                else -> null
            }
            val line = when {
                tooOld != null -> UpdateWords.tooOld(tooOld.currentCounter, tooOld.minCounter)
                job != null -> UpdateCards.cameraLine(job, r, p)
                ui.paired && r.cameraVersion != null && !ui.cameraTakesUpdates && ui.connected -> tr("This camera's software doesn't take updates from the app.")
                else -> null
            }
            Progress(frac, if (job?.stage == CameraJob.Stage.INSTALLING) null else camRelease?.size, v = camRelease?.version, note = line)
            p.message?.let { Txt(it, style = BoardText.rowSub, color = s.error) }
            when (job?.stage) {
                CameraJob.Stage.READY -> BigButton(if (ui.connected) tr("Install now") else tr("Install when connected"), vm::installCamera, icon = BoardIcons.PhoneUpdate, enabled = ui.connected)
                CameraJob.Stage.DONE, CameraJob.Stage.ROLLED_BACK, CameraJob.Stage.FAILED -> BigButton(tr("OK"), vm::dismissResult, tonal = true)
                else -> Unit
            }
            if (job != null && step > 0 && !failed) Steps(step, job)
            val current = r.cameraVersion?.let { r.cameraCounter?.let { c -> tr("On the camera: DTT Dashcam {0} · counter {1}", it, c) } ?: tr("On the camera: DTT Dashcam {0}", it) }
            current?.let { Txt(it, style = BoardText.rowSub, color = s.onSurfaceVariant, textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth()) }
        }
        AppSection(ui, vm, onAllow = { context.startActivity(AndroidAppSide.unknownSourcesIntent(context)) })
        ReleaseSection(ui, vm)
    }
}

@Composable
private fun AppSection(ui: UpdateUi, vm: UpdateViewModel, onAllow: () -> Unit) {
    val r = ui.record
    SectionTitle(tr("This phone"))
    Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        vm.targets.forEachIndexed { i, t ->
            val job = r.apps.firstOrNull { it.release.packageName == t.packageName }
            val shape = groupShape(i, vm.targets.size)
            val sub = job?.let { tr("{0} available", it.release.versionName) + " · " + UpdateCards.appLine(it, ui.progress) }
                ?: if (r.index != null) tr("Up to date") else null
            BoardRow(
                "${t.label} ${t.versionName}", shape, subtitle = sub,
                trailing = {
                    when (job?.stage) {
                        AppJob.Stage.NEEDS_PERMISSION -> androidx.compose.material3.FilledTonalButton(onClick = rememberHaptics().onClick(action = onAllow)) { Txt(tr("Allow"), style = BoardText.button) }
                        AppJob.Stage.READY, AppJob.Stage.NEEDS_USER -> androidx.compose.material3.FilledTonalButton(onClick = rememberHaptics().onClick(action = vm::installApps)) { Txt(tr("Install"), style = BoardText.button) }
                        else -> Unit
                    }
                },
            )
        }
    }
}

@Composable
private fun ReleaseSection(ui: UpdateUi, vm: UpdateViewModel) {
    val r = ui.record
    SectionTitle(tr("Releases"))
    Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        BoardRow(
            tr("Check for updates"), RoundedCornerShape(topStart = 22.dp, topEnd = 22.dp, bottomStart = 6.dp, bottomEnd = 6.dp),
            subtitle = listOfNotNull(UpdateCards.checkLine(r, ui.progress), ui.progress.note).joinToString("\n"),
            onClick = vm::checkNow, onClickLabel = tr("Check now"), enabled = !ui.progress.checking,
            trailing = { Txt(tr("Check now"), style = BoardText.button, color = MaterialTheme.colorScheme.primary) },
        )
        BoardRow(
            tr("Download updates on mobile data"), RoundedCornerShape(topStart = 6.dp, topEnd = 6.dp, bottomStart = 22.dp, bottomEnd = 22.dp),
            subtitle = if (r.allowMobileData) tr("Also on mobile data, unless Data Saver is on") else tr("Only on Wi-Fi and other unmetered networks"),
            toggled = r.allowMobileData, onToggle = vm::setMobileData,
            trailing = { BoardSwitch(r.allowMobileData, null) },
        )
    }
}

private fun groupShape(i: Int, n: Int) = RoundedCornerShape(
    topStart = if (i == 0) 22.dp else 6.dp, topEnd = if (i == 0) 22.dp else 6.dp,
    bottomStart = if (i == n - 1) 22.dp else 6.dp, bottomEnd = if (i == n - 1) 22.dp else 6.dp,
)

/** The board's `.ld` loader: the cookie blob turning once every 6.4 s. */
@Composable
private fun Spinner(modifier: Modifier, color: Color) {
    val turn by rememberInfiniteTransition(label = "loader").animateFloat(
        0f, 360f, infiniteRepeatable(tween(6_400, easing = LinearEasing), RepeatMode.Restart), label = "turn",
    )
    Box(modifier.semantics { contentDescription = tr("Working") }.rotate(turn).clip(BlobShapes.Cookie).background(color))
}

/** The big "3.6 of 6.2 MB" over the wavy bar while a transfer runs; the camera's percentage while it installs. */
@Composable
private fun Progress(frac: Float?, size: Long?, v: String?, note: String?) {
    val s = MaterialTheme.colorScheme
    if (frac == null) {
        note?.let { Txt(it, style = BoardText.rowSub, color = s.onSurfaceVariant, textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth()) }
        return
    }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            val big = if (size != null) String.format(LocalConfiguration.current.locales[0], "%.1f", frac * size / 1_000_000.0) else "${(frac * 100).toInt()}"
            val small = if (size != null) tr("of {0}", Format.bytes(size)) else "%"
            Txt(big, style = Dt.style(56f, 750, width = 122, lineHeight = 1f, tracking = -0.01f, tabular = true), modifier = Modifier.alignByBaseline())
            Txt(small, style = Dt.style(16f, 600), color = s.onSurfaceVariant, modifier = Modifier.alignByBaseline())
        }
        LinearWavyProgressIndicator(
            progress = { frac.coerceIn(0f, 1f) },
            modifier = Modifier.fillMaxWidth().height(14.dp),
            color = s.primary,
            trackColor = s.secondaryContainer,
            stroke = meterStroke(),
            trackStroke = meterStroke(),
            gapSize = 4.dp,
            stopSize = 4.dp,
            amplitude = { 0.6f },
            wavelength = 30.dp,
        )
        Txt(listOfNotNull(v?.let { "DTT Dashcam $it" }, note).joinToString(" · "), style = BoardText.rowSub, color = s.onSurfaceVariant)
    }
}

/** The four steps: done (primary with a check), current (primaryContainer, ringed), next (grey number). */
@Composable
private fun Steps(current: Int, job: CameraJob) {
    val s = MaterialTheme.colorScheme
    val mono = Dt.style(12f).copy(fontFamily = FontFamily.Monospace)
    val c = job.release
    data class Step(val title: String, val sub: String?, val subStyle: androidx.compose.ui.text.TextStyle? = null)
    val steps = listOf(
        Step(tr("Downloaded on your phone"), tr("DTT Dashcam {0} · {1} · SHA-256 checked", c.version, Format.bytes(c.size))),
        Step(
            tr("Sent to the camera"),
            tr("the camera checks the signature · key {0}…{1} · counter {2}", c.releaseKeyId.take(4), c.releaseKeyId.takeLast(4), c.counter),
            mono,
        ),
        Step(tr("Install"), tr("when you tap Install now; the camera records until it restarts")),
        Step(tr("Restart and confirm"), if (c.scope == "service") tr("only the camera's services restart") else tr("about a minute without recording; the old version comes back if the new one doesn't start")),
    )
    val line = s.outlineVariant
    Box(
        Modifier.drawBehind {
            // The board's rail: 2 dp at x 13, from the first circle's middle to the last one's.
            drawRect(line, Offset(13.dp.toPx(), 14.dp.toPx()), Size(2.dp.toPx(), size.height - 40.dp.toPx()))
        },
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(20.dp)) {
            steps.forEachIndexed { i, step ->
                val n = i + 1
                val done = n < current
                val now = n == current
                Row(horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                    val (bg, fg) = when {
                        done -> s.primary to s.onPrimary
                        now -> s.primaryContainer to s.onPrimaryContainer
                        else -> s.surfaceContainerHighest to s.onSurfaceVariant
                    }
                    Box(
                        Modifier.size(28.dp).then(if (now) Modifier.border(2.dp, s.primary, CircleShape) else Modifier)
                            .clip(CircleShape).background(bg),
                        contentAlignment = Alignment.Center,
                    ) {
                        if (done) Icon(BoardIcons.Check, contentDescription = null, tint = fg, modifier = Modifier.size(16.dp))
                        else Txt("$n", style = Dt.style(13f, 700), color = fg)
                    }
                    Column(Modifier.semantics(mergeDescendants = true) { stateDescription = if (done) tr("Done") else if (now) tr("In progress") else tr("Next") }) {
                        Txt(step.title, style = Dt.style(15f, if (now) 700 else 500))
                        step.sub?.let { Txt(it, style = step.subStyle ?: BoardText.rowSub, color = s.onSurfaceVariant) }
                    }
                }
            }
        }
    }
}
