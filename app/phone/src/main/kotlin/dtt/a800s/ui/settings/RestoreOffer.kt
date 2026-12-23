package dtt.a800s.ui.settings

import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.camera.CameraApiException
import dtt.a800s.data.SettingsKeeper
import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trn
import dtt.a800s.ui.common.PressTextButton
import dtt.a800s.ui.common.rememberUserGate
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.rememberHaptics
import java.io.IOException
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import kotlinx.coroutines.launch

/** After a factory reset, or with another camera: "Bring back your settings?" ([SettingsKeeper.offer]). */
@Composable
fun RestoreOffer(keeper: SettingsKeeper) {
    val offer by keeper.offer.collectAsStateWithLifecycle()
    val scope = rememberCoroutineScope()
    val gate = rememberUserGate()
    val haptics = rememberHaptics()
    var later by remember { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var said by remember { mutableStateOf<String?>(null) }

    fun run(what: suspend () -> String?) {
        busy = true
        scope.launch {
            said = try {
                what().also { haptics.perform(HapticEvent.Success) }
            } catch (e: CameraApiException) {
                haptics.perform(HapticEvent.Error)
                tr("That didn't work ({0}). The app asks again the next time it opens.", e.message ?: e.code).also { later = true }
            } catch (_: IOException) {
                haptics.perform(HapticEvent.Error)
                tr("This phone couldn't save its copy of the settings.").also { later = true }
            } finally {
                busy = false
            }
        }
    }

    said?.let { text ->
        AlertDialog(
            onDismissRequest = { said = null },
            title = { Text(tr("Your settings")) },
            text = { Text(text) },
            confirmButton = { PressTextButton(onClick = { said = null }) { Text(tr("OK")) } },
        )
        return
    }
    val o = offer ?: return
    if (later) return
    val day = DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withZone(ZoneId.systemDefault()).format(o.from)
    AlertDialog(
        onDismissRequest = { if (!busy) later = true },
        title = { Text(tr("Bring back your settings?")) },
        text = {
            val what = when {
                o.settings > 0 && o.picture -> trn(o.settings, "{0} setting and the start picture differ.", "{0} settings and the start picture differ.")
                o.picture -> tr("The start picture differs.")
                else -> trn(o.settings, "{0} setting differs.", "{0} settings differ.")
            }
            Text(tr("This phone kept your camera settings of {0}.", day) + " " + what + "\n\n" + tr("Home Wi-Fi and paired phones are not kept. Set those up again."))
        },
        confirmButton = {
            PressTextButton(enabled = !busy, onClick = {
                gate.check(tr("Bring back your settings")) { run { restoredText(keeper.restore()) } }
            }) { Text(if (busy) tr("One moment…") else tr("Bring back")) }
        },
        dismissButton = {
            PressTextButton(enabled = !busy, onClick = { run { keeper.startFresh(); null } }) { Text(tr("Keep the camera's")) }
        },
    )
}

internal fun restoredText(r: SettingsKeeper.Restored): String = listOfNotNull(
    if (r.settings > 0) trn(r.settings, "{0} setting is back.", "{0} settings are back.") else null,
    if (r.picture) tr("The start picture is back.") else null,
    if (r.refused.isNotEmpty()) tr("The camera didn't take: {0}.", r.refused.joinToString(", ")) else null,
    tr("Some take effect when the camera starts again."),
).joinToString(" ")
