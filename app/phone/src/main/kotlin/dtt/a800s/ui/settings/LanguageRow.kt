package dtt.a800s.ui.settings

import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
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
import dtt.a800s.i18n.AppLanguage
import dtt.a800s.i18n.I18n
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics

/** The app's language: the phone's, or one of [I18n.LANGUAGES] by its own name, so it is found again from any of them. */
@Composable
internal fun languageRow(): Item {
    val activity = LocalActivity.current
    val haptics = rememberHaptics()
    var choosing by remember { mutableStateOf(false) }
    // Read again each time the dialog closes, and with the activity Android starts again.
    val chosen = remember(choosing) { activity?.let(AppLanguage::chosen) }
    if (choosing && activity != null) {
        AlertDialog(
            onDismissRequest = { choosing = false },
            title = { Text(tr("Language")) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    (listOf(null to tr("Phone default")) + I18n.LANGUAGES).forEach { (lang, name) ->
                        Row(
                            Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(selected = chosen == lang, role = Role.RadioButton) {
                                haptics.perform(HapticEvent.Press)
                                choosing = false
                                if (lang != chosen) AppLanguage.choose(activity, lang)
                            },
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            RadioButton(selected = chosen == lang, onClick = null)
                            Text(name, Modifier.padding(start = 12.dp))
                        }
                    }
                }
            },
            confirmButton = { PressTextButton(onClick = { choosing = false }) { Text(tr("Cancel")) } },
        )
    }
    val name = I18n.LANGUAGES.first { it.first == I18n.lang }.second
    return Item.Nav(BoardIcons.Language, tr("Language"), if (chosen == null) tr("Phone default: {0}", name) else name) { choosing = true }
}
