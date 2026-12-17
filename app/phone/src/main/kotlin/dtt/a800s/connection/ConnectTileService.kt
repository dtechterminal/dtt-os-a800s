package dtt.a800s.connection

import android.annotation.SuppressLint
import android.app.PendingIntent
import android.content.Intent
import android.graphics.drawable.Icon
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import dtt.a800s.DttApp
import dtt.a800s.MainActivity
import dtt.a800s.R
import dtt.a800s.camera.RecordingState
import dtt.a800s.ui.common.Format
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/** Quick Settings tile (UI-6, always available): "A800S · Recording · 41°" or "Tap to connect". */
class ConnectTileService : TileService() {
    private val container get() = (application as DttApp).container
    private var scope: CoroutineScope? = null
    private var job: Job? = null

    override fun onStartListening() {
        super.onStartListening()
        val s = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
        scope = s
        val session = container.connection
        job = s.launch {
            combine(session.connection, session.state) { c, st -> c to st }.collect { (c, st) -> render(c, st) }
        }
    }

    override fun onStopListening() {
        scope?.cancel()
        scope = null
        super.onStopListening()
    }

    private fun render(c: ConnectionState, st: dtt.a800s.camera.CameraState?) {
        val tile = qsTile ?: return
        tile.label = getString(R.string.camera_model)
        tile.icon = Icon.createWithResource(this, R.drawable.ic_stat_camera)
        when (c) {
            is ConnectionState.Connected -> {
                tile.state = Tile.STATE_ACTIVE
                val rec = if (st?.recording?.state == RecordingState.RECORDING) getString(R.string.recording) else getString(R.string.not_recording)
                tile.subtitle = rec + (st?.thermal?.let { " · " + Format.degrees(it.batteryC) } ?: "")
            }
            is ConnectionState.Connecting -> {
                tile.state = Tile.STATE_ACTIVE
                tile.subtitle = getString(R.string.connecting)
            }
            ConnectionState.NotPaired -> {
                tile.state = Tile.STATE_INACTIVE
                tile.subtitle = getString(R.string.tap_to_pair)
            }
            is ConnectionState.Disconnected -> {
                tile.state = Tile.STATE_INACTIVE
                tile.subtitle = getString(R.string.tap_to_connect)
            }
        }
        tile.updateTile()
    }

    override fun onClick() {
        super.onClick()
        val session = container.connection
        when (session.connection.value) {
            ConnectionState.NotPaired -> openApp()
            is ConnectionState.Connected, is ConnectionState.Connecting ->
                startService(CameraConnectionService.intent(this, CameraConnectionService.ACTION_DISCONNECT))
            is ConnectionState.Disconnected -> CameraConnectionService.start(this, "tile")
        }
    }

    @SuppressLint("StartActivityAndCollapseDeprecated") // The Intent overload is the only one before API 34.
    private fun openApp() {
        val intent = Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= 34) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE))
        } else {
            @Suppress("DEPRECATION")
            startActivityAndCollapse(intent)
        }
    }
}
