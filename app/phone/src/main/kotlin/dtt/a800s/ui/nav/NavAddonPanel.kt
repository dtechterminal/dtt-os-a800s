package dtt.a800s.ui.nav

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dtt.a800s.i18n.tr
import dtt.a800s.nav.NavAddon
import dtt.a800s.nav.NavAddonState
import dtt.a800s.ui.common.BigButton
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.theme.Txt

/** Navigation on the camera: install it, how far that is, or remove it. Nothing until the camera has answered. */
@Composable
fun NavAddonPanel(addon: NavAddon, state: NavAddonState, modifier: Modifier = Modifier) {
    val s = MaterialTheme.colorScheme
    var removing by remember { mutableStateOf(false) }
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        state.message?.let { m ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                Txt(m, style = BoardText.rowSub, color = s.error, modifier = Modifier.weight(1f))
                PressTextButton(onClick = addon::messageShown) { Text(tr("OK")) }
            }
        }
        when (state.step) {
            NavAddonState.Step.DOWNLOADING -> Working(tr("Downloading navigation…"), state.progress)
            NavAddonState.Step.SENDING -> Working(tr("Sending navigation to the camera…"), state.progress)
            NavAddonState.Step.INSTALLING -> Working(tr("The camera is installing navigation. It goes on recording."), null)
            NavAddonState.Step.REMOVING -> Working(tr("Removing navigation from the camera…"), null)
            null -> when (state.installed) {
                false -> {
                    Txt(
                        tr("Navigation is extra software for the camera: a map on its screen, and turns shown and spoken on the way. The download is less than 1 MB."),
                        style = BoardText.body, color = s.onSurfaceVariant,
                    )
                    BigButton(tr("Install navigation"), addon::install, icon = BoardIcons.Download)
                }
                true -> Row(verticalAlignment = Alignment.CenterVertically) {
                    Txt(tr("Navigation is installed on the camera."), style = BoardText.rowSub, color = s.onSurfaceVariant, modifier = Modifier.weight(1f))
                    PressTextButton(onClick = { removing = true }) { Text(tr("Remove")) }
                }
                null -> Unit
            }
        }
    }
    if (removing) {
        AlertDialog(
            onDismissRequest = { removing = false },
            title = { Text(tr("Remove navigation from the camera?")) },
            text = { Text(tr("Its map screen and route guidance go. The maps on the memory card stay; remove them under Maps first if you want the space.")) },
            confirmButton = { PressTextButton(onClick = { removing = false; addon.remove() }) { Text(tr("Remove")) } },
            dismissButton = { PressTextButton(onClick = { removing = false }) { Text(tr("Cancel")) } },
        )
    }
}

@Composable
private fun Working(text: String, progress: Float?) {
    Txt(text, style = BoardText.body, color = MaterialTheme.colorScheme.onSurfaceVariant)
    if (progress == null) LinearWavyProgressIndicator(Modifier.fillMaxWidth())
    else LinearProgressIndicator(progress = { progress.coerceIn(0f, 1f) }, modifier = Modifier.fillMaxWidth())
}
