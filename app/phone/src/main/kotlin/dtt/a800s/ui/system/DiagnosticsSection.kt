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
        BoardSection("Diagnostics")
        BoardGroup {
            BoardRow(
                "Report a problem", groupShape(0, 1),
                subtitle = "Opens a GitHub issue with redacted logs from the app and the camera; you see everything first",
                onClick = onReport, onClickLabel = "Report",
                leading = { BlobIcon(BoardIcons.Upload, BlobShapes.Burst, BlobTone.Secondary) },
            )
        }
        BoardGroup {
            val session = live
            val liveText = if (session == null) {
                "No live view yet in this run of the app"
            } else {
                buildString {
                    append(session.where).append(": ")
                    val l = session.latency
                    if (l == null) append("no frames") else append(
                        String.format(Locale.ROOT, "latency %.0f ms (p95 %.0f ms) over %d frames, %d dropped by the app", l.p50Ms, l.p95Ms, l.frames, l.dropped),
                    )
                    append("\nFrame drops on screen: ").append(session.jank?.line() ?: session.jankNote)
                }
            }
            BoardRow(
                "Last live view", groupShape(0, 2), subtitle = liveText,
                leading = { BlobIcon(BoardIcons.Videocam, BlobShapes.Cookie, BlobTone.Secondary) },
            )
            BoardRow(
                "Phone heat", groupShape(1, 2), subtitle = phoneHeat(context),
                leading = { BlobIcon(BoardIcons.Heat, BlobShapes.Clover, BlobTone.Secondary) },
            )
        }
        BoardSection("Why the app last stopped")
        val list = exits
        BoardGroup {
            when {
                Build.VERSION.SDK_INT < Build.VERSION_CODES.R -> InfoLine("Needs Android 11 or later", 0, 1)
                list == null -> InfoLine("Reading…", 0, 1)
                list.isEmpty() -> InfoLine("Nothing recorded yet", 0, 1)
                else -> list.forEachIndexed { i, e ->
                    BoardRow(
                        e.label, groupShape(i, list.size),
                        subtitle = DateUtils.getRelativeTimeSpanString(e.atMs).toString() +
                            (e.description?.takeIf { it.isNotBlank() }?.let { " · $it" } ?: "") +
                            (if (e.pssKb > 0) " · ${e.pssKb / 1024} MB" else ""),
                    )
                }
            }
        }
        BoardSection("Performance profiles")
        BoardGroup {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN) {
                InfoLine("Android 17 records these when the app runs out of memory, starts slowly or misbehaves", 0, 1)
            } else {
                val total = saved.sumOf { it.length() }
                val summary = if (saved.isEmpty()) {
                    "None yet. Android records one when the app runs out of memory, starts cold, uses too much CPU or misbehaves; the last 3 are kept (50 MB at most)."
                } else {
                    "${saved.size} kept, ${total / 1024 / 1024} MB · newest ${DateUtils.getRelativeTimeSpanString(saved.first().lastModified())}"
                }
                BoardRow("Profiles", groupShape(0, if (saved.isEmpty()) 1 else 3), subtitle = summary, leading = { BlobIcon(BoardIcons.Logs, BlobShapes.Pent, BlobTone.Secondary) })
                if (saved.isNotEmpty()) {
                    BoardRow(
                        "Share profiles", groupShape(1, 3), subtitle = "Through the share sheet; nothing is uploaded by the app",
                        onClick = { context.startActivity(files.share(saved, "application/gzip")) }, onClickLabel = "Share",
                        leading = { BlobIcon(BoardIcons.Share, BlobShapes.Sunny, BlobTone.Secondary) },
                    )
                    BoardRow(
                        "Delete profiles", groupShape(2, 3), onClick = profiles::clear, onClickLabel = "Delete",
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
    val pm = context.getSystemService(PowerManager::class.java) ?: return "Unknown"
    val status = when (pm.currentThermalStatus) {
        PowerManager.THERMAL_STATUS_NONE -> "Normal"
        PowerManager.THERMAL_STATUS_LIGHT -> "Warm"
        PowerManager.THERMAL_STATUS_MODERATE -> "Warm (moderate)"
        PowerManager.THERMAL_STATUS_SEVERE -> "Hot: live view is reduced"
        PowerManager.THERMAL_STATUS_CRITICAL -> "Very hot: live view pauses"
        PowerManager.THERMAL_STATUS_EMERGENCY, PowerManager.THERMAL_STATUS_SHUTDOWN -> "Critical: live view pauses"
        else -> "Unknown"
    }
    return "$status · recording on the camera is never affected"
}
