package dtt.a800s.ui.map

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import dtt.a800s.BuildConfig
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import okhttp3.OkHttpClient
import org.maplibre.android.MapLibre
import org.maplibre.android.module.http.HttpRequestUtil

/**
 * MapLibre Native set up once per process (README "Maps").
 *
 * Network: MapLibre fetches styles' TileJSON, tiles, glyphs and sprites with its own OkHttp client on
 * the process default network. Nothing in this app calls `bindProcessToNetwork` (a unit test
 * guards that): the camera link is a `WifiNetworkSpecifier` network without internet that never
 * becomes the default, and dtt-core binds only its own sockets to it (`android_setsocknetwork`).
 * So map traffic goes over mobile data or the phone's normal Wi-Fi, never over the camera link.
 *
 * Telemetry: MapLibre Native has none (the Mapbox events library was removed in the fork). The
 * client below only adds the User-Agent; MapLibre keeps its ambient cache.
 */
object Maps {
    /** OSM tile usage policy: identify the app; no personal data. */
    val USER_AGENT: String =
        "${BuildConfig.APPLICATION_ID}/${BuildConfig.VERSION_NAME} (DTT Dashcam app for the A800S dash cam; Android) " +
            "MapLibre-Android/${BuildConfig.MAPLIBRE_VERSION}"

    @Volatile private var started = false

    fun start(context: Context) {
        if (started) return
        synchronized(this) {
            if (started) return
            MapLibre.getInstance(context.applicationContext)
            HttpRequestUtil.setOkHttpClient(
                OkHttpClient.Builder()
                    .addInterceptor { chain -> chain.proceed(chain.request().newBuilder().header("User-Agent", USER_AGENT).build()) }
                    .build(),
            )
            started = true
        }
    }
}

/**
 * Whether the phone's *default* network has validated internet. The camera's app-only Wi-Fi is never
 * the default network (no `NET_CAPABILITY_INTERNET`), so joining it does not make the app "online".
 */
class InternetMonitor(context: Context) {
    private val cm = context.getSystemService(ConnectivityManager::class.java)
    private val _online = MutableStateFlow(current())
    val online: StateFlow<Boolean> = _online.asStateFlow()

    init {
        cm.registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
            override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                _online.value = usable(caps)
            }

            override fun onLost(network: Network) {
                _online.value = false
            }
        })
    }

    private fun current(): Boolean = cm.activeNetwork?.let { cm.getNetworkCapabilities(it) }?.let(::usable) ?: false

    private fun usable(caps: NetworkCapabilities) =
        caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
}

/** What every map on screen needs from the app: the privacy switch, the network, the theme. */
@Immutable
data class MapEnv(val tilesAllowed: Boolean = true, val online: Boolean = false, val dark: Boolean = true)

val LocalMapEnv = staticCompositionLocalOf { MapEnv() }
