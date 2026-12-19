package dtt.a800s.connection

/**
 * What a camera-backed screen (Library, Trips, Health, Live, Settings) shows while it has no
 * link, instead of waiting for data that cannot come (A35). [action] follows the connection
 * state: pair, open the Wi-Fi panel, or try again; the screens reload by themselves once connected.
 */
data class OfflineNote(val title: String, val detail: String?, val action: Action) {
    enum class Action(val label: String) { PAIR("Pair camera"), PAIR_AGAIN("Pair again"), WIFI_SETTINGS(WifiOffWords.ACTION), RECONNECT("Try again") }

    /** One line, for the picture pill on Live. */
    val short: String get() = if (action == Action.WIFI_SETTINGS) "$title · ${WifiOffWords.SHORT}" else title
}

object Offline {
    const val NOT_CONNECTED = "Not connected to the camera"
    const val NOT_REACHED = "The camera isn't in range, or it is off."

    /**
     * Null while connected, and during the first connection attempt (screens show "Connecting…"
     * then). Later attempts count as not connected: between them the loop is Disconnected anyway,
     * and a screen must not flicker between a spinner and the note.
     */
    fun note(c: ConnectionState): OfflineNote? = when (c) {
        is ConnectionState.Connected -> null
        is ConnectionState.Connecting -> if (c.attempt <= 1) null else OfflineNote(NOT_CONNECTED, NOT_REACHED, OfflineNote.Action.RECONNECT)
        ConnectionState.NotPaired -> OfflineNote("No camera paired", "Pair the camera to see its clips, trips and health.", OfflineNote.Action.PAIR)
        is ConnectionState.Disconnected -> when {
            c.needsPairing -> OfflineNote("This phone was removed from the camera", "Pair it again to use the camera.", OfflineNote.Action.PAIR_AGAIN)
            c.wifiOff -> OfflineNote(NOT_CONNECTED, WifiOffWords.detail(c.hotspotOn), OfflineNote.Action.WIFI_SETTINGS)
            else -> OfflineNote(NOT_CONNECTED, NOT_REACHED, OfflineNote.Action.RECONNECT)
        }
    }

    /** True during the first attempt: a screen without data shows its spinner. */
    fun connecting(c: ConnectionState) = c is ConnectionState.Connecting && c.attempt <= 1
}
