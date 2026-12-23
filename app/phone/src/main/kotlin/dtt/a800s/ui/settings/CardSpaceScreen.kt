package dtt.a800s.ui.settings

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularWavyProgressIndicator
import androidx.compose.material3.LinearProgressIndicator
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
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.FilesSummary
import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.logic.CardSpace
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobShapes
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSection
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Chevron
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.common.SubScreen
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Txt
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** What is on the card, by kind. [files] null: not read yet. */
data class CardUseUi(val files: List<FilesSummary>? = null, val totalBytes: Long = 0, val freeBytes: Long = 0, val error: String? = null)

/** Reads how much each kind of clip takes; the settings themselves are [SettingsViewModel]'s. */
class CardSpaceViewModel(private val repo: CameraRepository, session: CameraSession) : ViewModel() {
    private val _ui = MutableStateFlow(CardUseUi())
    val ui: StateFlow<CardUseUi> = _ui.asStateFlow()

    init {
        viewModelScope.launch {
            combine(session.connection.map { it is ConnectionState.Connected }.distinctUntilChanged(), session.state) { up, s -> up to s?.sd }.collect { (up, sd) ->
                if (sd != null) _ui.update { it.copy(totalBytes = sd.totalBytes, freeBytes = sd.freeBytes) }
                if (up && _ui.value.files == null) read()
            }
        }
    }

    /** The camera lists its folders for this, so it is asked when the page opens and after a change, not on a timer. */
    suspend fun read() {
        try {
            val files = repo.filesSummary()
            _ui.update { it.copy(files = files, error = null) }
        } catch (e: CameraApiException) {
            _ui.update { it.copy(error = e.message ?: e.code) }
        }
    }
}

/** *Card space*: how much of the card event and parking clips may take, and what happens when that is full. */
@Composable
fun CardSpaceScreen(vm: SettingsViewModel, space: CardSpaceViewModel, back: () -> Unit) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val use by space.ui.collectAsStateWithLifecycle()
    val gate = rememberUserGate()
    var choosing by remember { mutableStateOf<SettingSpec?>(null) }
    var deleting by remember { mutableStateOf<Pair<SettingSpec, String>?>(null) }
    val doc = ui.doc
    val values = doc?.values.orEmpty()
    val files = use.files
    val offered = doc != null && CardSpace.offered(doc.schema)
    // A change was taken: the camera may be deleting now.
    val shares = values.filterKeys(CardSpace::owns)
    LaunchedEffect(shares, ui.pending.isEmpty()) { if (files != null && ui.pending.isEmpty()) space.read() }
    val set: (SettingSpec, String) -> Unit = { spec, v -> gate.check(tr("Change the card's space")) { vm.set(spec.id, v) } }

    SubScreen(tr("Card space"), back) {
        ui.message?.let { m ->
            Row(Modifier.padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                Txt(m, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
                PressTextButton(onClick = vm::messageShown) { Text(tr("OK")) }
            }
        }
        ui.offline?.let { OfflineCard(it, Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
        use.error?.let { Note(tr("Couldn't read the card: {0}", it)) }
        if (files == null) {
            if (ui.connected && use.error == null) CircularWavyProgressIndicator(Modifier.padding(20.dp))
        } else {
            Note(tr("{0} free of {1}.", Format.bytes(use.freeBytes), Format.bytes(use.totalBytes)))
            val normal = CardSpace.use(ClipCategory.NORMAL, files, use.totalBytes)
            Heading(tr("Normal clips"))
            BoardGroup(Modifier.padding(horizontal = 16.dp)) {
                BoardRow(
                    Format.bytes(normal.bytes), groupShape(0, 1), leading = { BlobIcon(BoardIcons.Videocam, BlobShapes.Cookie, BlobTone.Primary) },
                    subtitle = if (offered) tr("They have the rest of the card, and the oldest are overwritten") else null,
                )
            }
            for (kind in CardSpace.Kind.entries) {
                Heading(if (kind == CardSpace.Kind.EVENT) tr("Event clips") else tr("Parking clips"))
                KindGroup(kind, CardSpace.use(kind.category, files, use.totalBytes, values), if (offered) doc.schema else emptyList(), values, enabled = ui.connected && ui.pending.isEmpty()) { choosing = it }
            }
        }
        when {
            doc == null -> Unit
            offered -> Note(
                tr("Recording never stops for this. A clip that finds no space of its own is saved as a normal clip, which is overwritten later.") + " " +
                    tr("If the card is about to fill up anyway, the oldest parking and event clips go first, except those you keep."),
            )
            else -> Note(tr("This camera has no setting for this: its recorder decides by itself which clips it overwrites. The camera's original recorder can't be told."))
        }
        Spacer(Modifier.height(20.dp))
    }

    choosing?.let { spec ->
        ShareChoice(spec, values, onDismiss = { choosing = null }) { v ->
            choosing = null
            val kind = CardSpace.Kind.entries.first { spec.id == it.percentId || spec.id == it.fullId }
            when {
                v == values[spec.id] -> Unit
                CardSpace.deletes(kind, spec.id, v, values, files.orEmpty(), use.totalBytes) -> deleting = spec to v
                else -> set(spec, v)
            }
        }
    }
    deleting?.let { (spec, v) ->
        AlertDialog(
            onDismissRequest = { deleting = null },
            title = { Text(tr("Delete the oldest clips?")) },
            text = { Text(tr("There are more of these clips on the card than fit in that space. The camera deletes the oldest ones, starting now.")) },
            confirmButton = { PressTextButton(onClick = { deleting = null; set(spec, v) }) { Text(tr("Delete")) } },
            dismissButton = { PressTextButton(onClick = { deleting = null }) { Text(tr("Cancel")) } },
        )
    }
}

@Composable
private fun KindGroup(kind: CardSpace.Kind, use: CardSpace.Use, schema: List<SettingSpec>, values: Map<String, String>, enabled: Boolean, onChoose: (SettingSpec) -> Unit) {
    val event = kind == CardSpace.Kind.EVENT
    val percent = schema.firstOrNull { it.id == kind.percentId }
    // Without a share there is nothing to be full.
    val full = schema.firstOrNull { it.id == kind.fullId }.takeIf { use.shareBytes != null }
    val rows = 1 + listOfNotNull(percent, full).size
    val clips = trn(use.clips, "{0} clip", "{0} clips")
    BoardGroup(Modifier.padding(horizontal = 16.dp)) {
        val share = use.shareBytes
        BoardRow(
            if (share == null) Format.bytes(use.bytes) else tr("{0} of {1}", Format.bytes(use.bytes), Format.bytes(share)),
            groupShape(0, rows),
            subtitle = use.freeBytes?.let { tr("{0} · {1} free", clips, Format.bytes(it)) } ?: clips,
            leading = { BlobIcon(if (event) BoardIcons.Bolt else BoardIcons.Parking, BlobShapes.Clover, if (event) BlobTone.Tertiary else BlobTone.Secondary) },
            below = if (share == null || share <= 0) null else {
                { LinearProgressIndicator(progress = { (use.bytes.toFloat() / share).coerceIn(0f, 1f) }, modifier = Modifier.fillMaxWidth()) }
            },
        )
        if (percent != null) {
            BoardRow(
                tr("Space for them"), groupShape(1, rows), subtitle = optionText(percent, values[percent.id]), enabled = enabled,
                onClick = { onChoose(percent) }, trailing = { Chevron() },
            )
        }
        if (full != null) {
            BoardRow(
                tr("When it is full"), groupShape(2, rows), subtitle = optionText(full, values[full.id]), enabled = enabled,
                onClick = { onChoose(full) }, trailing = { Chevron() },
            )
        }
    }
}

/** An option in the app's words; what a newer camera adds shows in the camera's. */
private fun optionText(spec: SettingSpec, value: String?): String = when {
    value == null -> "–"
    value == "0" && spec.id == CardSpace.Kind.EVENT.percentId -> tr("No limit: never deleted")
    value == "0" && spec.id == CardSpace.Kind.PARKING.percentId -> tr("Shared with normal clips: the oldest are overwritten")
    value.toIntOrNull() != null -> tr("{0} % of the card", value)
    value == CardSpace.OVERWRITE -> tr("Overwrite the oldest")
    value == CardSpace.KEEP -> tr("Keep them: new ones become normal clips")
    else -> spec.options.firstOrNull { it.value == value }?.label ?: value
}

@Composable
private fun ShareChoice(spec: SettingSpec, values: Map<String, String>, onDismiss: () -> Unit, onPick: (String) -> Unit) {
    val haptics = rememberHaptics()
    val blocked = spec.options.any { !CardSpace.allowed(spec.id, it.value, values) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = {
            Text(
                when (spec.id) {
                    CardSpace.Kind.EVENT.percentId -> tr("Space for event clips")
                    CardSpace.Kind.PARKING.percentId -> tr("Space for parking clips")
                    else -> tr("When it is full")
                },
            )
        },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                spec.options.forEach { o ->
                    val on = values[spec.id] == o.value
                    val can = on || CardSpace.allowed(spec.id, o.value, values)
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(selected = on, enabled = can, role = Role.RadioButton) { haptics.perform(HapticEvent.Press); onPick(o.value) },
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        RadioButton(selected = on, onClick = null, enabled = can)
                        Text(
                            optionText(spec, o.value), Modifier.padding(start = 12.dp),
                            color = MaterialTheme.colorScheme.onSurface.copy(alpha = if (can) 1f else 0.38f),
                        )
                    }
                }
                if (blocked) {
                    Text(
                        tr("Together the two take at most {0} %. Parking clips can only be kept when event clips have a space of their own.", CardSpace.MAX_SUM),
                        Modifier.padding(top = 8.dp), style = BoardText.rowSub,
                    )
                }
            }
        },
        confirmButton = { PressTextButton(onClick = onDismiss) { Text(tr("Cancel")) } },
    )
}

@Composable
private fun Heading(text: String) = BoardSection(text, Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 12.dp))

@Composable
internal fun Note(text: String, side: Dp = 20.dp) =
    Txt(text, style = BoardText.rowSub, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(horizontal = side, vertical = 8.dp))
