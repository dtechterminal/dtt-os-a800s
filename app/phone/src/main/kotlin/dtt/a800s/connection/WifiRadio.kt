package dtt.a800s.connection

/**
 * The phone's Wi-Fi as the camera link needs it. [enabled]: the Wi-Fi client is on; the link can
 * only join the camera's hotspot then. [hotspotOn]: the phone hosts a hotspot itself, which many
 * phones can't do while joining another network (A34).
 */
data class WifiRadio(val enabled: Boolean, val hotspotOn: Boolean = false)

/** Whether the phone hosts a hotspot, from what an app can see without system APIs. */
object HotspotDetect {
    /** Wi-Fi interface names: Samsung `swlan0`, AOSP `ap0`/`wlan1`, some vendors `softap0`. Not `p2p-…`. */
    private val WIFI_IFACE = Regex("^(swlan|softap|ap|wlan)\\d+$")

    /**
     * With the Wi-Fi client off, a Wi-Fi interface that still has an IPv4 address is a hotspot.
     * With the client on nothing is guessed (its own interface has an address too).
     */
    fun fromInterfaces(wifiEnabled: Boolean, withIpv4: Collection<String>): Boolean =
        !wifiEnabled && withIpv4.any { WIFI_IFACE.matches(it) }

    /**
     * `android.net.wifi.WIFI_AP_STATE_CHANGED`'s `wifi_state` (not sticky): 13 enabled, 12
     * enabling; 11 disabled, 10 disabling, 14 failed. Null for anything else.
     */
    fun fromApState(state: Int): Boolean? = when (state) {
        12, 13 -> true
        10, 11, 14 -> false
        else -> null
    }

    const val ACTION_AP_STATE = "android.net.wifi.WIFI_AP_STATE_CHANGED"
    const val EXTRA_AP_STATE = "wifi_state"
}

/** What the app says while the phone's Wi-Fi is off (Home, notification, widget). */
object WifiOffWords {
    const val TITLE = "Wi-Fi is off on this phone"
    const val SHORT = "Wi-Fi is off"
    const val ACTION = "Wi-Fi settings"

    fun detail(hotspotOn: Boolean): String =
        if (hotspotOn) "$TITLE. Turn it on to reach the camera. The phone's hotspot is on too: many phones can't join another network while hosting one, so you may need to turn the hotspot off."
        else "$TITLE. Turn it on to reach the camera."
}
