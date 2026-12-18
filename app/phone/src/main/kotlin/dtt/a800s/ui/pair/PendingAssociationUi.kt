package dtt.a800s.ui.pair

import android.content.IntentSender
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.ActivityResult
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dtt.a800s.connection.AssociationUi
import dtt.a800s.connection.ChooserResult
import dtt.a800s.connection.LinkException
import dtt.a800s.ui.common.DttIcons
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Bridges [AssociationUi] (asked from a coroutine) to the screen. Kept in the view model so a
 * pending system chooser survives rotation; the screen sets [launcher] while it is composed
 * ([AssociationUiHost]).
 */
class PendingAssociationUi : AssociationUi {
    var launcher: ((IntentSenderRequest) -> Unit)? = null
    private var chooser: CompletableDeferred<ChooserResult>? = null
    private var confirm: CompletableDeferred<Boolean>? = null

    /** The simulated "Allow DTT to connect to …?" question, when the fake link asks it. */
    var simulatedAsk by mutableStateOf<String?>(null)
        private set

    override suspend fun launchSystemChooser(sender: IntentSender): ChooserResult {
        val d = CompletableDeferred<ChooserResult>()
        chooser = d
        withContext(Dispatchers.Main) {
            val l = launcher ?: throw LinkException(LinkException.Reason.CANCELLED, "Screen not shown")
            l(IntentSenderRequest.Builder(sender).build())
        }
        return d.await()
    }

    fun onChooserResult(r: ActivityResult) {
        chooser?.complete(ChooserResult(r.resultCode, r.data))
        chooser = null
    }

    override suspend fun confirmSimulated(deviceName: String): Boolean {
        val d = CompletableDeferred<Boolean>()
        confirm = d
        withContext(Dispatchers.Main) { simulatedAsk = deviceName }
        return try {
            d.await()
        } finally {
            withContext(Dispatchers.Main.immediate) { simulatedAsk = null }
        }
    }

    fun answer(allow: Boolean) {
        confirm?.complete(allow)
        confirm = null
    }
}

/**
 * Shows what [ui] asks for while the calling screen is composed: the system CDM chooser, or in the
 * simulated build its in-app stand-in. Used by pairing and by Settings (UI-6).
 */
@Composable
fun AssociationUiHost(ui: PendingAssociationUi) {
    val chooser = rememberLauncherForActivityResult(ActivityResultContracts.StartIntentSenderForResult(), ui::onChooserResult)
    DisposableEffect(ui, chooser) {
        ui.launcher = { chooser.launch(it) }
        onDispose { ui.launcher = null }
    }
    ui.simulatedAsk?.let { name ->
        // Stands in for the system CDM dialog in the simulated build (PairAllow board).
        AlertDialog(
            onDismissRequest = { ui.answer(false) },
            icon = { Icon(DttIcons.Wifi, contentDescription = null) },
            title = { Text("Allow DTT to connect to $name?") },
            text = { Text("Simulated camera. On a phone, Android shows this question itself.") },
            confirmButton = { TextButton(onClick = { ui.answer(true) }) { Text("Allow") } },
            dismissButton = { TextButton(onClick = { ui.answer(false) }) { Text("Don't allow") } },
        )
    }
}
