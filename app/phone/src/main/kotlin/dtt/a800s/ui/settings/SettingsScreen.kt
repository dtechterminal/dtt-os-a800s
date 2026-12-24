package dtt.a800s.ui.settings

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.R
import dtt.a800s.i18n.tr
import dtt.a800s.ui.common.Badge
import dtt.a800s.ui.common.BlobTone
import dtt.a800s.ui.common.BoardIcons
import dtt.a800s.ui.common.BoardText
import dtt.a800s.ui.common.DttIcons
import dtt.a800s.ui.common.GoodBadge
import dtt.a800s.ui.common.LazySubScreen
import dtt.a800s.ui.common.OfflineCard
import dtt.a800s.ui.home.homeTitle
import dtt.a800s.ui.theme.Dt
import dtt.a800s.ui.theme.Txt

/** Where Settings leads: [page] opens one of its own pages, the others are screens of their own. */
class SettingsNav(
    val back: () -> Unit, val page: (SettingsPage) -> Unit, val system: () -> Unit, val update: () -> Unit, val health: () -> Unit,
    val phones: () -> Unit, val voice: () -> Unit, val licences: () -> Unit,
    val speedcamCountries: () -> Unit,
    val cardSpace: () -> Unit, val startPicture: () -> Unit, val maps: () -> Unit,
    val addon: dtt.a800s.nav.NavAddon,
)

/** Settings: the camera, then one row for each page ([SettingsPage]). What is set is on the pages ([SettingsPageScreen]). */
@Composable
fun SettingsScreen(vm: SettingsViewModel, nav: SettingsNav) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val car by vm.prefs.connectWithCar.collectAsStateWithLifecycle()
    // The car's association can be removed in Android's settings.
    LifecycleResumeEffect(vm) {
        vm.refreshCarStart()
        onPauseOrDispose {}
    }
    fun page(p: SettingsPage, about: String = p.about) = Item.Nav(iconOf(p), p.title, about) { nav.page(p) }
    val phone = listOf(
        if (car && ui.carStartMissing) page(SettingsPage.CONNECTING, tr("Needs you: let the car start the connection")) else page(SettingsPage.CONNECTING),
        page(SettingsPage.PRIVACY),
        page(SettingsPage.APP),
    )
    val care = listOf(
        Item.Nav(BoardIcons.Chip, tr("Device health"), tr("Heat, SD card, power, GPS"), nav.health),
        // The app's own updates are there too, so the row shows with any camera.
        Item.Nav(BoardIcons.PhoneUpdate, tr("Software update"), tr("This app and the camera, from DTT's releases on GitHub"), nav.update),
        Item.Nav(DttIcons.Info, tr("System"), tr("Notification, tile and widget, report a problem"), nav.system),
        page(SettingsPage.ERASE),
    )
    // Lazy: predictive back from a page composes this screen in the gesture's first frame.
    LazySubScreen("", nav.back) {
        item(key = "title") {
            Txt(tr("Settings"), style = BoardText.bigTitle.copy(lineHeight = 30.sp * 1.35f), modifier = Modifier.padding(start = 20.dp, end = 20.dp, bottom = 6.dp).semantics { heading() })
        }
        item(key = "camera-card") { CameraCard(ui) }
        // A35: the camera's pages need the link; say why it is down and offer what helps.
        ui.offline?.let { note ->
            item(key = "camera-offline-note") { OfflineCard(note, Modifier.padding(horizontal = 16.dp, vertical = 8.dp), extra = offlineExtra(ui)) }
        }
        item(key = "camera") { Section(tr("Camera"), SettingsPages.ofCamera(ui).map { page(it) }, BlobTone.Primary) { r, sh, b -> PlainRow(r, sh, b, BlobTone.Primary) } }
        item(key = "phone") { Section(tr("Phone and privacy"), phone, BlobTone.Tertiary) { r, sh, b -> PlainRow(r, sh, b, BlobTone.Tertiary) } }
        item(key = "care") { Section(tr("Care"), care, BlobTone.Secondary) { r, sh, b -> PlainRow(r, sh, b, BlobTone.Secondary) } }
        item(key = "end") { Spacer(Modifier.height(20.dp)) }
    }
}

internal fun offlineExtra(ui: SettingsUi) =
    if (ui.doc == null) tr("Camera settings show once the camera is connected.") else tr("The camera's settings are shown as last read. Changes need the camera.")

private fun iconOf(p: SettingsPage): ImageVector = when (p) {
    SettingsPage.RECORDING -> BoardIcons.Videocam
    SettingsPage.VIDEO, SettingsPage.VIDEO_ADVANCED -> BoardIcons.Photo
    SettingsPage.SOUND -> DttIcons.Speaker
    SettingsPage.SCREEN -> BoardIcons.Monitor
    SettingsPage.SPEEDCAMS -> BoardIcons.Gauge
    SettingsPage.NAVIGATION -> BoardIcons.Navigate
    SettingsPage.MORE -> BoardIcons.Tiles
    SettingsPage.CONNECTING -> BoardIcons.Link
    SettingsPage.PRIVACY -> BoardIcons.Shield
    SettingsPage.APP -> DttIcons.Moon
    SettingsPage.ERASE -> BoardIcons.Delete
}

/** The camera card: dash cam art, the camera's name and the Connected badge. */
@Composable
private fun CameraCard(ui: SettingsUi) {
    val s = MaterialTheme.colorScheme
    Row(
        Modifier.padding(start = 16.dp, end = 16.dp, top = 8.dp).fillMaxWidth().clip(RoundedCornerShape(28.dp)).background(s.surfaceContainerLow)
            .padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Image(painterResource(R.drawable.art_dashcam), contentDescription = tr("The A800S dash cam"), modifier = Modifier.width(104.dp))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            val name = ui.cameraName
            Txt(name?.let { homeTitle(it) } ?: tr("Camera"), style = Dt.style(18f, 600), maxLines = 1)
            if (name != null && homeTitle(name) != name) Txt(name, style = BoardText.rowSub, color = s.onSurfaceVariant, maxLines = 1)
        }
        if (ui.connected) GoodBadge(tr("Connected")) else Badge(tr("Not connected"), s.secondaryContainer, s.onSecondaryContainer)
    }
}
