package dtt.a800s.data

import android.content.Context
import androidx.core.content.edit
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * App-side settings (not the camera's). UI-6 defaults: car trigger on, driving detection off. UI-9: dark.
 * Map tiles from OpenStreetMap: on (the owner asked for maps); off draws tracks on a plain background.
 */
interface Prefs {
    val darkTheme: StateFlow<Boolean>
    val connectWithCar: StateFlow<Boolean>
    val mapTiles: StateFlow<Boolean>
    val lastSeenMs: StateFlow<Long?>
    val lastSummary: StateFlow<String?>
    /** UI-13: the camera's voice follows the app's language (default), or [voiceChoice] when off. */
    val voiceFollowsApp: StateFlow<Boolean>
    /** The voice picked by hand: a pack id, or `builtin`. Null while following the app. */
    val voiceChoice: StateFlow<String?>
    fun setDarkTheme(dark: Boolean)
    fun setConnectWithCar(on: Boolean)
    fun setMapTiles(on: Boolean)
    fun setLastSeen(ms: Long, summary: String?)
    fun setVoice(followApp: Boolean, choice: String?)
}

class InMemoryPrefs : Prefs {
    override val darkTheme = MutableStateFlow(true)
    override val connectWithCar = MutableStateFlow(true)
    override val mapTiles = MutableStateFlow(true)
    override val lastSeenMs = MutableStateFlow<Long?>(null)
    override val lastSummary = MutableStateFlow<String?>(null)
    override val voiceFollowsApp = MutableStateFlow(true)
    override val voiceChoice = MutableStateFlow<String?>(null)
    override fun setVoice(followApp: Boolean, choice: String?) { voiceFollowsApp.value = followApp; voiceChoice.value = if (followApp) null else choice }
    override fun setDarkTheme(dark: Boolean) { darkTheme.value = dark }
    override fun setConnectWithCar(on: Boolean) { connectWithCar.value = on }
    override fun setMapTiles(on: Boolean) { mapTiles.value = on }
    override fun setLastSeen(ms: Long, summary: String?) { lastSeenMs.value = ms; lastSummary.value = summary }
}

class AppPrefs(context: Context) : Prefs {
    private val sp = context.getSharedPreferences("dtt_prefs", Context.MODE_PRIVATE)
    private val _dark = MutableStateFlow(sp.getBoolean(DARK, true))
    private val _car = MutableStateFlow(sp.getBoolean(CAR, true))
    private val _tiles = MutableStateFlow(sp.getBoolean(TILES, true))
    private val _seen = MutableStateFlow(sp.getLong(SEEN, -1L).takeIf { it > 0 })
    private val _summary = MutableStateFlow(sp.getString(SUMMARY, null))
    private val _voiceFollow = MutableStateFlow(sp.getBoolean(VOICE_FOLLOW, true))
    private val _voiceChoice = MutableStateFlow(sp.getString(VOICE_CHOICE, null))
    override val darkTheme: StateFlow<Boolean> = _dark.asStateFlow()
    override val connectWithCar: StateFlow<Boolean> = _car.asStateFlow()
    override val mapTiles: StateFlow<Boolean> = _tiles.asStateFlow()
    override val lastSeenMs: StateFlow<Long?> = _seen.asStateFlow()
    override val lastSummary: StateFlow<String?> = _summary.asStateFlow()
    override val voiceFollowsApp: StateFlow<Boolean> = _voiceFollow.asStateFlow()
    override val voiceChoice: StateFlow<String?> = _voiceChoice.asStateFlow()

    override fun setDarkTheme(dark: Boolean) { sp.edit { putBoolean(DARK, dark) }; _dark.value = dark }
    override fun setConnectWithCar(on: Boolean) { sp.edit { putBoolean(CAR, on) }; _car.value = on }
    override fun setMapTiles(on: Boolean) { sp.edit { putBoolean(TILES, on) }; _tiles.value = on }
    override fun setLastSeen(ms: Long, summary: String?) {
        sp.edit { putLong(SEEN, ms).putString(SUMMARY, summary) }
        _seen.value = ms
        _summary.value = summary
    }

    override fun setVoice(followApp: Boolean, choice: String?) {
        val c = if (followApp) null else choice
        sp.edit { putBoolean(VOICE_FOLLOW, followApp).putString(VOICE_CHOICE, c) }
        _voiceFollow.value = followApp
        _voiceChoice.value = c
    }

    private companion object {
        const val VOICE_FOLLOW = "voice_follows_app"
        const val VOICE_CHOICE = "voice_choice"
        const val DARK = "dark_theme"
        const val CAR = "connect_with_car"
        const val TILES = "map_tiles_osm"
        const val SEEN = "last_seen_ms"
        const val SUMMARY = "last_summary"
    }
}
