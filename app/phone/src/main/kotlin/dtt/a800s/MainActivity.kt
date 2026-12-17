package dtt.a800s

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dtt.a800s.connection.Want
import dtt.a800s.ui.AppNav
import dtt.a800s.ui.map.LocalMapEnv
import dtt.a800s.ui.map.MapEnv
import dtt.a800s.ui.theme.DttTheme

class MainActivity : ComponentActivity() {
    private val container get() = (application as DttApp).container

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        setContent {
            val darkPref by container.prefs.darkTheme.collectAsStateWithLifecycle()
            val tiles by container.prefs.mapTiles.collectAsStateWithLifecycle()
            val online by container.internet.online.collectAsStateWithLifecycle()
            // UI-9: dark by default; "Follow system" turns the light scheme on with the system theme.
            val dark = darkPref || isSystemInDarkTheme()
            DttTheme(dark = dark) {
                // Maps pick the light or dark style with the app theme (UI-9) and obey the tiles switch.
                CompositionLocalProvider(LocalMapEnv provides MapEnv(tilesAllowed = tiles, online = online, dark = dark)) {
                    AppNav(container)
                }
            }
        }
    }

    // The link is wanted while the app is on screen (API §5.1); the manager waits 10 s before
    // dropping it, so rotation and quick switches keep it.
    override fun onStart() {
        super.onStart()
        container.connection.want(Want.UI)
    }

    override fun onStop() {
        container.connection.release(Want.UI)
        super.onStop()
    }
}
