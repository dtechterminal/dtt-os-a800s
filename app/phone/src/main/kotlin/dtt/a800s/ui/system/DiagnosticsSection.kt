package dtt.a800s.ui.system

import android.content.Context
import android.os.Build
import android.os.PowerManager
import android.text.format.DateUtils
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.diag.ExitReasons
import dtt.a800s.diag.ExitRecord
import dtt.a800s.diag.ProfileStore
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trOf
import dtt.a800s.live.LiveDiagnostics
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.theme.Dt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.util.Locale
import kotlin.math.roundToInt

/**
 * System › Diagnostics: the last live session's figures (latency, frames the player dropped, and
 * the compositor's jank where the view is a SurfaceView on Android 17 QPR2), the phone's heat,
 * why the app's last runs ended (Android 11+), and the Android 17 profiling results with Share
 * and Delete; and Report a problem ([ReportScreen]). Everything stays on the phone until the owner
 * shares it.
 */
@Composable
fun DiagnosticsSection(profiles: ProfileStore, files: DeviceFiles, onReport: () -> Unit = {}) {
    val context = LocalContext.current
    val live by LiveDiagnostics.last.collectAsStateWithLifecycle()
    val exits by produceState<List<ExitRecord>?>(null) { value = withContext(Dispatchers.IO) { ExitReasons.read(context) } }
    val saved by profiles.files.collectAsStateWithLifecycle()
    Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        BoardSection(tr("Diagnostics"))
        BoardGroup {
            BoardRow(
                tr("Report a problem"), groupShape(0, 1),
                subtitle = tr("Opens a GitHub issue with redacted logs from the app and the camera; you see everything first"),
                onClick = onReport, onClickLabel = tr("Report"),
                leading = { BlobIcon(BoardIcons.Upload, BlobShapes.Burst, BlobTone.Secondary) },
            )
        }
        BoardGroup {
            val session = live
            val liveText = if (session == null) {
                tr("No live view yet in this run of the app")
            } else {
                buildString {
                    append(session.where).append(": ")
                    val l = session.latency
                    if (l == null) append(tr("no frames")) else append(
                        tr("latency {0} ms (p95 {1} ms) over {2} frames, {3} dropped by the app", l.p50Ms.roundToInt(), l.p95Ms.roundToInt(), l.frames, l.dropped),
                    )
                    append("\n").append(tr("Frame drops on screen: {0}", session.jank?.line() ?: session.jankNote))
                }
            }
            BoardRow(
                tr("Last live view"), groupShape(0, 2), subtitle = liveText,
                leading = { BlobIcon(BoardIcons.Videocam, BlobShapes.Cookie, BlobTone.Secondary) },
            )
            BoardRow(
                tr("Phone heat"), groupShape(1, 2), subtitle = phoneHeat(context),
                leading = { BlobIcon(BoardIcons.Heat, BlobShapes.Clover, BlobTone.Secondary) },
            )
        }
        BoardSection(tr("Why the app last stopped"))
        val list = exits
        BoardGroup {
            when {
                Build.VERSION.SDK_INT < Build.VERSION_CODES.R -> InfoLine(tr("Needs Android 11 or later"), 0, 1)
                list == null -> InfoLine(tr("Reading…"), 0, 1)
                list.isEmpty() -> InfoLine(tr("Nothing recorded yet"), 0, 1)
                else -> list.forEachIndexed { i, e ->
                    BoardRow(
                        trOf(e.label), groupShape(i, list.size),
                        subtitle = DateUtils.getRelativeTimeSpanString(e.atMs).toString() +
                            (e.description?.takeIf { it.isNotBlank() }?.let { " · $it" } ?: "") +
                            (if (e.pssKb > 0) " · ${e.pssKb / 1024} MB" else ""),
                    )
                }
            }
        }
        BoardSection(tr("Performance profiles"))
        BoardGroup {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN) {
                InfoLine(tr("Android 17 records these when the app runs out of memory, starts slowly or misbehaves"), 0, 1)
            } else {
                val total = saved.sumOf { it.length() }
                val summary = if (saved.isEmpty()) {
                    tr("None yet. Android records one when the app runs out of memory, starts cold, uses too much CPU or misbehaves; the last 3 are kept (50 MB at most).")
                } else {
                    tr("{0} kept, {1} MB · newest {2}", saved.size, total / 1024 / 1024, DateUtils.getRelativeTimeSpanString(saved.first().lastModified()))
                }
                BoardRow(tr("Profiles"), groupShape(0, if (saved.isEmpty()) 1 else 3), subtitle = summary, leading = { BlobIcon(BoardIcons.Logs, BlobShapes.Pent, BlobTone.Secondary) })
                if (saved.isNotEmpty()) {
                    BoardRow(
                        tr("Share profiles"), groupShape(1, 3), subtitle = tr("Through the share sheet; nothing is uploaded by the app"),
                        onClick = { context.startActivity(files.share(saved, "application/gzip")) }, onClickLabel = tr("Share"),
                        leading = { BlobIcon(BoardIcons.Share, BlobShapes.Sunny, BlobTone.Secondary) },
                    )
                    BoardRow(
                        tr("Delete profiles"), groupShape(2, 3), onClick = profiles::clear, onClickLabel = tr("Delete"),
                        leading = { BlobIcon(BoardIcons.Delete, BlobShapes.Burst, BlobTone.Secondary) },
                    )
                }
            }
        }
    }
}

@Composable
private fun InfoLine(text: String, index: Int, count: Int) {
    BoardRow(text, groupShape(index, count), titleStyle = Dt.style(14f, 500))
}

private fun phoneHeat(context: Context): String {
    val pm = context.getSystemService(PowerManager::class.java) ?: return tr("Unknown")
    val status = when (pm.currentThermalStatus) {
        PowerManager.THERMAL_STATUS_NONE -> tr("Normal")
        PowerManager.THERMAL_STATUS_LIGHT -> tr("Warm")
        PowerManager.THERMAL_STATUS_MODERATE -> tr("Warm (moderate)")
        PowerManager.THERMAL_STATUS_SEVERE -> tr("Hot: live view is reduced")
        PowerManager.THERMAL_STATUS_CRITICAL -> tr("Very hot: live view pauses")
        PowerManager.THERMAL_STATUS_EMERGENCY, PowerManager.THERMAL_STATUS_SHUTDOWN -> tr("Critical: live view pauses")
        else -> tr("Unknown")
    }
    return tr("{0} · recording on the camera is never affected", status)
}
