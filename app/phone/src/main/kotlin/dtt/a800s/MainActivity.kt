package dtt.a800s

import android.app.HandoffActivityData
import android.app.HandoffActivityDataRequestInfo
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import androidx.annotation.RequiresApi
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.connection.Want
import dtt.a800s.i18n.AppLanguage
import dtt.a800s.i18n.I18n
import dtt.a800s.ui.AppNav
import dtt.a800s.ui.Handoff
import dtt.a800s.ui.HandoffTarget
import dtt.a800s.ui.live.LocalPipHost
import dtt.a800s.ui.live.PipHost
import dtt.a800s.ui.map.LocalMapEnv
import dtt.a800s.ui.map.MapEnv
import dtt.a800s.ui.theme.DttTheme
import kotlinx.coroutines.flow.MutableStateFlow

class MainActivity : ComponentActivity() {
    private val container get() = (application as DttApp).container

    /** Picture-in-picture for the Live screen (see [PipHost]). */
    private val pip by lazy { PipHost(this) }

    /** The language this activity's texts are in. */
    private var shownIn = ""

    /** The screen on top that Handoff can send (Live or a clip's Viewer), else null. */
    @Volatile private var handoffTarget: HandoffTarget? = null

    /** A screen handed off from another device (Android 17), for [AppNav] to open. */
    private val handedOff = MutableStateFlow<HandoffTarget?>(null)

    /** An update notification was tapped: [AppNav] opens Settings › Software update. */
    private val openUpdate = MutableStateFlow(false)

    override fun attachBaseContext(base: Context) {
        super.attachBaseContext(base)
        (base.applicationContext as DttApp).updateLanguage(base.resources.configuration)
        AppLanguage.override(base.resources.configuration)?.let(::applyOverrideConfiguration)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // The screens' view models hold texts: made again in the new language.
        if (savedInstanceState?.getString(STATE_LANGUAGE)?.equals(I18n.lang) == false) viewModelStore.clear()
        shownIn = I18n.lang
        pip // registers its receiver with the lifecycle
        if (savedInstanceState == null) {
            handedOff.value = Handoff.parse(intent)
            openUpdate.value = intent?.getStringExtra(EXTRA_OPEN) == OPEN_UPDATE
            geoLink(intent)
        }
        setContent {
            val darkPref by container.prefs.darkTheme.collectAsStateWithLifecycle()
            val tiles by container.prefs.mapTiles.collectAsStateWithLifecycle()
            val online by container.internet.online.collectAsStateWithLifecycle()
            // UI-9: dark by default; "Follow system" turns the light scheme on with the system theme.
            val dark = darkPref || isSystemInDarkTheme()
            DttTheme(dark = dark) {
                // Maps pick the light or dark style with the app theme (UI-9) and obey the tiles switch.
                CompositionLocalProvider(
                    LocalMapEnv provides MapEnv(tilesAllowed = tiles, online = online, dark = dark),
                    LocalPipHost provides pip,
                ) {
                    AppNav(
                        container,
                        onTop = { key ->
                            val t = Handoff.forRoute(key)
                            if (t != handoffTarget) {
                                handoffTarget = t
                                Handoff.enable(this, t)
                            }
                        },
                        handoff = handedOff,
                        openUpdate = openUpdate,
                    )
                }
            }
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_LANGUAGE, shownIn)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        Handoff.parse(intent)?.let { handedOff.value = it }
        if (intent.getStringExtra(EXTRA_OPEN) == OPEN_UPDATE) openUpdate.value = true
        geoLink(intent)
    }

    /** Another app's "navigate to" (`geo:`): [AppNav] opens Navigation with the place. It is not logged. */
    private fun geoLink(intent: Intent?) {
        if (intent?.action != Intent.ACTION_VIEW) return
        dtt.a800s.camera.logic.GeoLink.parse(intent.dataString.orEmpty())?.let { container.navAsked.value = it }
    }

    override fun onPictureInPictureModeChanged(isInPictureInPictureMode: Boolean, newConfig: Configuration) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        pip.onModeChanged(isInPictureInPictureMode)
    }

    /** Android 17 Handoff: the same screen on the owner's other device (see [Handoff]). */
    @RequiresApi(Build.VERSION_CODES.CINNAMON_BUN)
    override fun onHandoffActivityDataRequested(requestInfo: HandoffActivityDataRequestInfo): HandoffActivityData =
        Handoff.data(this, handoffTarget)

    // The link is wanted while the app is on screen (API §5.1); the manager waits 10 s before
    // dropping it, so rotation and quick switches keep it.
    override fun onStart() {
        super.onStart()
        container.connection.want(Want.UI)
        container.library.setForeground(true)
    }

    override fun onStop() {
        container.library.setForeground(false)
        container.connection.release(Want.UI)
        super.onStop()
    }

    companion object {
        /** Which screen a notification opens. */
        const val EXTRA_OPEN = "dtt.open"
        const val OPEN_UPDATE = "update"
        private const val STATE_LANGUAGE = "dtt.language"
    }
}
