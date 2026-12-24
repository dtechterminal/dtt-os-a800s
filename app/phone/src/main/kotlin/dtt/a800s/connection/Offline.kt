package dtt.a800s.connection

import dtt.a800s.i18n.tr

/**
 * What a camera-backed screen (Library, Trips, Health, Live, Settings) shows while it has no
 * link, instead of waiting for data that cannot come (A35). [action] follows the connection
 * state: pair, open the Wi-Fi panel, or try again; the screens reload by themselves once connected.
 */
data class OfflineNote(val title: String, val detail: String?, val action: Action) {
    enum class Action {
        PAIR, PAIR_AGAIN, WIFI_SETTINGS, RECONNECT;

        val label: String
            get() = when (this) {
                PAIR -> tr("Pair camera")
                PAIR_AGAIN -> tr("Pair again")
                WIFI_SETTINGS -> WifiOffWords.ACTION
                RECONNECT -> tr("Try again")
            }
    }

    /** One line, for the picture pill on Live. */
    val short: String get() = if (action == Action.WIFI_SETTINGS) "$title · ${WifiOffWords.SHORT}" else title
}

object Offline {
    val NOT_CONNECTED: String get() = tr("Not connected to the camera")
    val NOT_REACHED: String get() = tr("The camera isn't in range, or it is off.")

    /**
     * Null while connected, and during the first connection attempt (screens show "Connecting…"
     * then). Later attempts count as not connected: between them the loop is Disconnected anyway,
     * and a screen must not flicker between a spinner and the note.
     */
    fun note(c: ConnectionState): OfflineNote? = when (c) {
        is ConnectionState.Connected -> null
        is ConnectionState.Connecting -> when {
            c.attempt <= 1 -> null
            // Keep saying why the last join failed (A53) instead of flickering to the generic words.
            c.lastFailure != null -> joinNote(c.lastFailure, retrying = true)
            else -> OfflineNote(NOT_CONNECTED, NOT_REACHED, OfflineNote.Action.RECONNECT)
        }
        ConnectionState.NotPaired -> OfflineNote(tr("No camera paired"), tr("Pair the camera to see its clips, trips and health."), OfflineNote.Action.PAIR)
        is ConnectionState.Disconnected -> when {
            c.needsPairing -> OfflineNote(tr("This phone was removed from the camera"), tr("Pair it again to use the camera."), OfflineNote.Action.PAIR_AGAIN)
            c.wifiOff -> OfflineNote(NOT_CONNECTED, WifiOffWords.detail(c.hotspotOn), OfflineNote.Action.WIFI_SETTINGS)
            c.joinFailure != null -> joinNote(c.joinFailure, c.retrying)
            else -> OfflineNote(NOT_CONNECTED, NOT_REACHED, OfflineNote.Action.RECONNECT)
        }
    }

    /** A failed join with Android's reason (A53): a refused passphrase once retries stop asks to pair again. */
    private fun joinNote(f: JoinFailure, retrying: Boolean) = OfflineNote(
        JoinFailureWords.title(f, retrying), JoinFailureWords.detail(f, retrying),
        if (f == JoinFailure.AUTHENTICATION && !retrying) OfflineNote.Action.PAIR_AGAIN else OfflineNote.Action.RECONNECT,
    )

    /** True during the first attempt: a screen without data shows its spinner. */
    fun connecting(c: ConnectionState) = c is ConnectionState.Connecting && c.attempt <= 1
}
