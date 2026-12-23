package dtt.a800s.i18n

import android.content.ComponentName
import android.content.Context
import android.service.quicksettings.TileService
import dtt.a800s.connection.ConnectTileService
import dtt.a800s.connection.Notifications
import dtt.a800s.transfer.TransferNotifications
import dtt.a800s.update.UpdateNotifications
import dtt.a800s.widget.CameraWidget

/**
 * The app's texts Android keeps a copy of: notification channel names, the widget, the tile.
 * Call [refresh] after the language changed; at the start of the app the language must be set
 * before the channels are made.
 */
object SystemTexts {
    suspend fun refresh(context: Context) {
        Notifications.createChannels(context)
        TransferNotifications.createChannel(context)
        UpdateNotifications(context).createChannel()
        runCatching { TileService.requestListeningState(context, ComponentName(context, ConnectTileService::class.java)) }
        CameraWidget.refresh(context)
    }
}
