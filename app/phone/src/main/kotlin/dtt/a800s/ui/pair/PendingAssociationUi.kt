package dtt.a800s.ui.pair

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.groupShape
import dtt.a800s.ui.haptics.onClick
import dtt.a800s.ui.haptics.rememberHaptics
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt
import android.content.IntentSender
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.ActivityResult
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.material3.Icon
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dtt.a800s.connection.AssociationUi
import dtt.a800s.connection.ChooserResult
import dtt.a800s.connection.LinkException
import dtt.a800s.i18n.tr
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
            val l = launcher ?: throw LinkException(LinkException.Reason.CANCELLED, tr("Screen not shown"))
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
    ui.simulatedAsk?.let { name -> SimulatedChooser(name, ui::answer) }
}

/**
 * Stands in for the system CDM sheet in the simulated build, drawn as the PairAllow board draws
 * Android's sheet: 28 dp top corners, indigo icon, title, text, connected Allow / Don't allow.
 */
@Composable
private fun SimulatedChooser(name: String, answer: (Boolean) -> Unit) {
    androidx.compose.ui.window.Dialog(
        onDismissRequest = { answer(false) },
        properties = androidx.compose.ui.window.DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
    ) {
        val s = androidx.compose.material3.MaterialTheme.colorScheme
        androidx.compose.foundation.layout.Box(androidx.compose.ui.Modifier.fillMaxSize(), contentAlignment = androidx.compose.ui.Alignment.BottomCenter) {
            androidx.compose.foundation.layout.Column(
                androidx.compose.ui.Modifier.fillMaxWidth()
                    .clip(androidx.compose.foundation.shape.RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp))
                    .background(s.surfaceContainerHigh)
                    .navigationBarsPadding()
                    .padding(horizontal = 24.dp, vertical = 28.dp),
                horizontalAlignment = androidx.compose.ui.Alignment.CenterHorizontally,
                verticalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(14.dp),
            ) {
                androidx.compose.foundation.layout.Box(
                    androidx.compose.ui.Modifier.size(56.dp).clip(androidx.compose.foundation.shape.CircleShape).background(s.primaryContainer),
                    contentAlignment = androidx.compose.ui.Alignment.Center,
                ) { Icon(BoardIcons.Videocam, contentDescription = null, tint = s.onPrimaryContainer, modifier = androidx.compose.ui.Modifier.size(28.dp)) }
                Txt(tr("Allow DTT Dashcam to manage {0}?", name), Dt.style(24f, 500, lineHeight = 1.2f), color = s.onSurface, textAlign = TextAlign.Center)
                Txt(
                    tr("DTT Dashcam will be able to connect to this camera over Wi-Fi without asking again. Your phone's own Wi-Fi and internet stay as they are."),
                    Dt.style(14.5f), color = s.onSurfaceVariant, textAlign = TextAlign.Center,
                )
                androidx.compose.foundation.layout.Column(
                    androidx.compose.ui.Modifier.fillMaxWidth().padding(top = 6.dp),
                    verticalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(2.dp),
                ) {
                    ChooserButton(tr("Allow"), groupShape(0, 2), s.primary, s.onPrimary) { answer(true) }
                    ChooserButton(tr("Don't allow"), groupShape(1, 2), s.secondaryContainer, s.onSecondaryContainer) { answer(false) }
                }
                Txt("Simulated camera: on a phone this is Android's own sheet", Dt.style(12f), color = s.onSurfaceVariant, textAlign = TextAlign.Center)
            }
        }
    }
}

@Composable
private fun ChooserButton(text: String, shape: androidx.compose.ui.graphics.Shape, bg: androidx.compose.ui.graphics.Color, fg: androidx.compose.ui.graphics.Color, onClick: () -> Unit) {
    androidx.compose.foundation.layout.Box(
        androidx.compose.ui.Modifier.fillMaxWidth().height(56.dp).clip(shape).background(bg)
            .clickable(role = androidx.compose.ui.semantics.Role.Button, onClick = rememberHaptics().onClick(action = onClick)),
        contentAlignment = androidx.compose.ui.Alignment.Center,
    ) { Txt(text, Dt.style(16f, 600), color = fg) }
}
