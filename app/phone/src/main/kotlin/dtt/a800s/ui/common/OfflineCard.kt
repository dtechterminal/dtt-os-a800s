package dtt.a800s.ui.common

import android.content.Intent
import android.provider.Settings
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dtt.a800s.connection.OfflineNote
import dtt.a800s.i18n.tr
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.LocalFixedColors
import dtt.a800s.ui.theme.Txt

/** Where the offline note's buttons go: AppNav provides them for every screen. */
class OfflineActions(val pair: () -> Unit, val reconnect: () -> Unit)

val LocalOfflineActions = staticCompositionLocalOf { OfflineActions(pair = {}, reconnect = {}) }

/** Runs [note]'s action: the Wi-Fi panel, pairing, or a fresh connection attempt. */
@Composable
fun offlineAction(note: OfflineNote): () -> Unit {
    val context = LocalContext.current
    val actions = LocalOfflineActions.current
    return when (note.action) {
        OfflineNote.Action.WIFI_SETTINGS -> { { context.startActivity(Intent(Settings.Panel.ACTION_WIFI)) } }
        OfflineNote.Action.PAIR, OfflineNote.Action.PAIR_AGAIN -> actions.pair
        OfflineNote.Action.RECONNECT -> actions.reconnect
    }
}

/**
 * A35: what a camera-backed screen shows without a link, instead of a spinner that never ends:
 * "Not connected to the camera", why (Wi-Fi off, out of range, removed), and the one button that helps.
 * [extra] adds a line about what is still shown (an earlier list, files on the phone).
 */
@Composable
fun OfflineCard(note: OfflineNote, modifier: Modifier = Modifier, extra: String? = null) {
    val s = MaterialTheme.colorScheme
    Column(
        modifier.fillMaxWidth().clip(RoundedCornerShape(20.dp)).background(s.surfaceContainerHigh).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Txt(note.title, style = BoardText.rowTitle, color = s.onSurface)
        note.detail?.let { Txt(it, style = BoardText.rowSub, color = s.onSurfaceVariant) }
        extra?.let { Txt(it, style = BoardText.rowSub, color = s.onSurfaceVariant) }
        BigButton(note.action.label, offlineAction(note), Modifier.padding(top = 4.dp), tonal = true)
    }
}

/** [OfflineCard] in one line, where the screen needs its height for something else: what, and the button. */
@Composable
fun OfflineRow(note: OfflineNote, modifier: Modifier = Modifier) {
    val s = MaterialTheme.colorScheme
    Row(
        modifier.fillMaxWidth().clip(RoundedCornerShape(14.dp)).background(s.surfaceContainerHigh).padding(start = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Txt(note.title, style = BoardText.rowSub, color = s.onSurface, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
        Box(
            Modifier.heightIn(min = 48.dp).clickable(role = Role.Button, onClick = rememberHaptics().onClick(action = offlineAction(note))).padding(horizontal = 14.dp),
            contentAlignment = Alignment.Center,
        ) { Txt(note.action.label, style = Dt.style(13.5f, 600), color = s.primary, maxLines = 1) }
    }
}

/** The first connection attempt: a spinner that says what it waits for. */
@Composable
fun ConnectingNote(modifier: Modifier = Modifier, text: String = tr("Connecting to the camera…")) {
    Column(modifier.fillMaxWidth().padding(32.dp), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(12.dp)) {
        CircularWavyProgressIndicator()
        Txt(text, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center)
    }
}

/** [OfflineCard] over a picture (Live): white on the scrim, the action as a pill. */
@Composable
fun OfflinePictureNote(note: OfflineNote, modifier: Modifier = Modifier) {
    val fixed = LocalFixedColors.current
    val onAction = offlineAction(note)
    Column(
        modifier.clip(RoundedCornerShape(20.dp)).background(fixed.scrim).padding(16.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Txt(note.title, style = Dt.style(15f, 600), color = fixed.onScrim, textAlign = TextAlign.Center)
        note.detail?.let { Txt(it, style = BoardText.rowSub, color = fixed.onScrim, textAlign = TextAlign.Center) }
        Box(
            Modifier.padding(top = 4.dp).heightIn(min = 44.dp).clip(RoundedCornerShape(22.dp)).background(MaterialTheme.colorScheme.primary)
                .clickable(role = Role.Button, onClick = rememberHaptics().onClick(action = onAction)).padding(horizontal = 20.dp),
            contentAlignment = Alignment.Center,
        ) { Txt(note.action.label, style = BoardText.button, color = MaterialTheme.colorScheme.onPrimary) }
    }
}
