package dtt.a800s

import android.app.Application
import android.content.res.Configuration
import dtt.a800s.connection.AndroidAutoTrigger
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Notifications
import dtt.a800s.diag.AppLog
import dtt.a800s.diag.ExitReasons
import dtt.a800s.diag.ProfilingTriggers
import dtt.a800s.i18n.AppLanguage
import dtt.a800s.i18n.SystemTexts
import dtt.a800s.speedcam.NetbusWorker
import dtt.a800s.update.UpdateWorker
import dtt.a800s.widget.CameraWidget
import kotlinx.coroutines.FlowPreview
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.debounce
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

class DttApp : Application() {
    lateinit var container: AppContainer
        private set

    @OptIn(FlowPreview::class)
    override fun onCreate() {
        super.onCreate()
        AppLog.init(this, "app ${BuildConfig.VERSION_NAME} (${BuildConfig.VERSION_CODE}) ${BuildConfig.CAMERA_BACKEND}")
        // Before the first text is made.
        AppLanguage.apply(this)
        container = AppContainer(this)
        Notifications.createChannels(this)
        AndroidAutoTrigger(this).start()
        container.voice.start()
        container.screenLanguages.start()
        container.speedcamPush.start()
        container.library.start()
        container.settingsKeeper.start()
        container.followRouteGuidance()
        NetbusWorker.schedule(this)
        // Updates (README "Updates"): the daily check, one after start when 6 h have passed, and
        // the camera package going to the camera whenever it is connected.
        container.updateNotifications.createChannel()
        container.updates.onNeedsNetwork = { net, allowMobile -> UpdateWorker.scheduleDownload(this, net, allowMobile) }
        container.updates.start()
        container.navAddon.start()
        UpdateWorker.schedule(this, container.updates.record.value.lastCheckMs, System.currentTimeMillis())
        container.scope.launch { container.tidyAssociations() }
        // The chosen car (UI-6): forget it if its association was removed, else keep observing it.
        container.scope.launch { container.carPresence.refresh() }
        // Diagnostics, off the main thread: why earlier runs ended, and the Android 17 profiling triggers.
        container.scope.launch {
            ExitReasons.log(ExitReasons.read(this@DttApp))
            ProfilingTriggers.start(this@DttApp, container.profiles)
        }
        // Report a problem: the link's ups and downs in the app's log (diag/AppLog.kt).
        container.scope.launch {
            container.connection.connection.map(::linkLine).distinctUntilChanged().collect { AppLog.i("DttLink", it) }
        }
        // A live stream's Wi-Fi lock never outlives the link (each stream also lets go in a finally).
        container.scope.launch {
            container.connection.connection.map { it is ConnectionState.Connected }.distinctUntilChanged().collect { up ->
                if (!up) container.liveWifi.releaseAll("camera link down")
            }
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
        updateLanguage(newConfig)
        container.voice.languageChanged()
        container.speedcamPush.languageChanged()
    }

    /** Takes over a change of language from [config], and makes again what is shown outside the activities. The link's notification and Android Auto follow [AppLanguage.shown]. */
    fun updateLanguage(config: Configuration): Boolean {
        if (!AppLanguage.apply(this, config)) return false
        container.scope.launch { SystemTexts.refresh(this@DttApp) }
        container.voice.languageChanged()
        return true
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        // Not at UI_HIDDEN: Library should open at once when the app comes back. They are on storage anyway.
        if (level >= TRIM_MEMORY_BACKGROUND) container.library.thumbs.trimMemory()
    }
}

/** One line per link state for the app's log; attempts and reasons, no addresses. */
internal fun linkLine(s: ConnectionState): String = when (s) {
    ConnectionState.NotPaired -> "not paired"
    is ConnectionState.Connecting -> "connecting (attempt ${s.attempt}${s.lastFailure?.let { ", last failure $it" } ?: ""})"
    is ConnectionState.Connected -> "connected"
    is ConnectionState.Disconnected -> buildString {
        append("disconnected")
        s.problem?.let { append(": ").append(it) }
        if (s.wifiOff) append(", Wi-Fi off")
        if (s.hotspotOn) append(", hotspot on")
        s.joinFailure?.let { append(", join failure ").append(it) }
        if (!s.retrying) append(", not retrying")
    }
}
