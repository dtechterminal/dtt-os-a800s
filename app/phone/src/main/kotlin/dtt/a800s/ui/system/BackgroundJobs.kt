package dtt.a800s.ui.system

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import dtt.a800s.diagnostics.JobDiagnostics
import dtt.a800s.diagnostics.JobWait
import dtt.a800s.diagnostics.JobWaitWords
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * System → Background jobs: why the speed-camera list check is waiting (no network, battery,
 * quota, …) and since when, as JobScheduler reports it ([JobDiagnostics]). Read-only; a tap reads again.
 */
@Composable
fun BackgroundJobsSection(modifier: Modifier = Modifier) {
    val context = LocalContext.current
    val diagnostics = remember { JobDiagnostics(context.applicationContext) }
    var reads by remember { mutableIntStateOf(0) }
    val jobs by produceState<List<JobWait>?>(null, reads) {
        value = withContext(Dispatchers.IO) { runCatching { diagnostics.speedcamSync() }.getOrDefault(emptyList()) }
    }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(12.dp)) {
        BoardSection(tr("Background jobs"))
        BoardGroup {
            val list = jobs
            if (list == null) {
                BoardRow(tr("Reading…"), groupShape(0, 1))
            } else {
                list.forEachIndexed { i, w ->
                    BoardRow(
                        w.title, groupShape(i, list.size), subtitle = JobWaitWords.describe(w),
                        onClick = { reads++ }, onClickLabel = tr("Read again"),
                        leading = { BlobIcon(BoardIcons.History, if (i == 0) BlobShapes.Pent else BlobShapes.Sunny, BlobTone.Secondary) },
                        trailing = { Txt(tr("Read again"), style = Dt.style(14f, 600), color = MaterialTheme.colorScheme.primary) },
                    )
                }
            }
        }
    }
}
