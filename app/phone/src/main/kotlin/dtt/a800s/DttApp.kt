package dtt.a800s

import android.app.Application
import android.content.res.Configuration
import dtt.a800s.connection.AndroidAutoTrigger
import dtt.a800s.connection.Notifications
import dtt.a800s.diag.ExitReasons
import dtt.a800s.diag.ProfilingTriggers
import dtt.a800s.speedcam.NetbusWorker
import dtt.a800s.update.UpdateWorker
import dtt.a800s.widget.CameraWidget
import kotlinx.coroutines.FlowPreview
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.debounce
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch

class DttApp : Application() {
    lateinit var container: AppContainer
        private set

    @OptIn(FlowPreview::class)
    override fun onCreate() {
        super.onCreate()
        container = AppContainer(this)
        Notifications.createChannels(this)
        AndroidAutoTrigger(this).start()
        container.voice.start()
        container.speedcamPush.start()
        NetbusWorker.schedule(this)
        // Updates (README "Updates"): the daily check, one after start when 6 h have passed, and
        // the camera package going to the camera whenever it is connected.
        container.updateNotifications.createChannel()
        container.updates.onNeedsNetwork = { net, allowMobile -> UpdateWorker.scheduleDownload(this, net, allowMobile) }
        container.updates.start()
        UpdateWorker.schedule(this, container.updates.record.value.lastCheckMs, System.currentTimeMillis())
        container.scope.launch { container.tidyAssociations() }
        // The chosen car (UI-6): forget it if its association was removed, else keep observing it.
        container.scope.launch { container.carPresence.refresh() }
        // Diagnostics, off the main thread: why earlier runs ended, and the Android 17 profiling triggers.
        container.scope.launch {
            ExitReasons.log(ExitReasons.read(this@DttApp))
            ProfilingTriggers.start(this@DttApp, container.profiles)
        }
        // Keep the widget in step with the connection (Glance sessions end after ~45 s).
        container.scope.launch {
            combine(container.connection.connection, container.connection.state) { c, s ->
                CameraWidget.summary(this@DttApp, c, s)
            }.distinctUntilChanged().debounce(1_000).collect { CameraWidget.refresh(this@DttApp) }
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        container.voice.languageChanged()
    }
}
