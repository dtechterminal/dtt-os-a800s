package dtt.a800s.ui.pair

import android.content.IntentSender
import androidx.activity.result.ActivityResult
import androidx.activity.result.IntentSenderRequest
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dtt.a800s.connection.AssociationUi
import dtt.a800s.connection.ChooserResult
import dtt.a800s.connection.LinkException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Bridges [AssociationUi] (asked from a coroutine) to the screen. Kept in the view model so a
 * pending system chooser survives rotation; the screen sets [launcher] while it is composed.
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
