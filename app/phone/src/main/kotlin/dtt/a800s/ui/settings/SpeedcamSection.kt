package dtt.a800s.ui.settings

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.selectable
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import dtt.a800s.camera.SettingSpec
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BlobIcon
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardGroup
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardRow
import dtt.a800s.ui.common.BoardSwitch
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.Chevron
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.theme.Txt
import java.io.InputStream

/**
 * Settings › Speed cameras: the camera's alert settings, the netbus.in list on the phone with
 * *Check now*, what the camera holds, and the data credits the licences ask for. Sync runs in
 * the background; this only shows its state, so nothing here waits on the network.
 */
@Composable
internal fun SpeedcamSection(
    ui: SpeedcamsUi,
    specs: List<SettingSpec>,
    haptics: dtt.a800s.ui.haptics.Haptics,
    settingRow: @Composable (SettingSpec, androidx.compose.ui.graphics.Shape, androidx.compose.ui.graphics.Shape) -> Unit,
    onCheckNow: () -> Unit,
    onSources: () -> Unit,
    onIncludeOther: (Boolean) -> Unit,
    onVoice: (String) -> Unit,
    onCountries: () -> Unit,
    onImport: (String, () -> InputStream?) -> Unit,
    onRemoveFile: () -> Unit,
) {
    val s = MaterialTheme.colorScheme
    val india = ui.countries?.india ?: true
    val count = specs.size + (if (india) 4 else 2) + if (ui.voice != null) 1 else 0
    var choosingVoice by remember { mutableStateOf(false) }
    Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp)) {
        BoardGroup {
            specs.forEachIndexed { i, spec -> settingRow(spec, groupShape(i, count), SHAPES[i % SHAPES.size]) }
            var i = specs.size
            // A phone setting (which cameras the phone sends), so no S9 check.
            if (india) BoardRow(
                tr("Other cameras"), groupShape(i, count), subtitle = ui.otherSub,
                leading = { BlobIcon(BoardIcons.Eye, SHAPES[i % SHAPES.size], BlobTone.Primary) },
                toggled = ui.includeOther,
                onToggle = onIncludeOther,
                trailing = { BoardSwitch(ui.includeOther, null) },
            )
            if (india) i++
            // A phone choice (which carried pack the phone sends), so no S9 check, as above.
            ui.voice?.let { v ->
                BoardRow(
                    tr("Alert voice"), groupShape(i, count), subtitle = v.sub,
                    leading = { BlobIcon(DttIcons.Speaker, SHAPES[i % SHAPES.size], BlobTone.Primary) },
                    onClick = { choosingVoice = true }, onClickLabel = tr("Choose the alert voice"), trailing = { Chevron() },
                )
                i++
            }
            if (india) BoardRow(
                ui.listTitle, groupShape(i, count), subtitle = ui.listSub,
                leading = { BlobIcon(BoardIcons.Download, SHAPES[i % SHAPES.size], BlobTone.Primary) },
                trailing = {
                    FilledTonalButton(onClick = { haptics.perform(HapticEvent.Press); onCheckNow() }, enabled = !ui.checking) {
                        Text(if (ui.checking) tr("Checking") else tr("Check now"))
                    }
                },
            )
            if (india) i++
            BoardRow(
                tr("On the camera"), groupShape(i, count), subtitle = ui.camera,
                leading = { BlobIcon(BoardIcons.Videocam, SHAPES[i % SHAPES.size], BlobTone.Primary) },
            )
            i++
            BoardRow(
                tr("Data sources"), groupShape(i, count), subtitle = SpeedcamText.credits(ui.sources),
                leading = { BlobIcon(DttIcons.Info, SHAPES[i % SHAPES.size], BlobTone.Secondary) },
                onClick = onSources, onClickLabel = tr("Licences"), trailing = { Chevron() },
            )
        }
        if ((ui.listError && india) || ui.countries?.osmError == true || ui.cameraError) {
            Txt(
                tr("Alerts keep using the list already on the camera."), style = BoardText.rowSub, color = s.onSurfaceVariant,
                modifier = Modifier.padding(start = 4.dp, top = 6.dp),
            )
        }
        ui.countries?.let { SpeedcamCountryGroup(it, haptics, onCountries, onCheckNow, onImport, onRemoveFile) }
    }
    val voice = ui.voice
    if (choosingVoice && voice != null) {
        AlertDialog(
            onDismissRequest = { choosingVoice = false },
            title = { Text(tr("Alert voice")) },
            text = {
                Column {
                    voice.options.forEach { o ->
                        Row(
                            Modifier.heightIn(min = 56.dp).selectable(selected = o.selected, role = Role.RadioButton) {
                                haptics.perform(HapticEvent.Press); onVoice(o.language); choosingVoice = false
                            },
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            RadioButton(selected = o.selected, onClick = null)
                            Column(Modifier.padding(start = 12.dp)) {
                                Text(o.label)
                                if (o.sub != o.label) Text(o.sub, style = MaterialTheme.typography.bodySmall, color = s.onSurfaceVariant)
                            }
                        }
                    }
                }
            },
            confirmButton = { PressTextButton(onClick = { choosingVoice = false }) { Text(tr("Cancel")) } },
        )
    }
}
