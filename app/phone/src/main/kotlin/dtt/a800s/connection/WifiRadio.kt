package dtt.a800s.connection

import dtt.a800s.i18n.tr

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
    val TITLE: String get() = tr("Wi-Fi is off on this phone")
    val SHORT: String get() = tr("Wi-Fi is off")
    val ACTION: String get() = tr("Wi-Fi settings")

    fun detail(hotspotOn: Boolean): String =
        if (hotspotOn) tr("Wi-Fi is off on this phone. Turn it on to reach the camera. The phone's hotspot is on too: many phones can't join another network while hosting one, so you may need to turn the hotspot off.")
        else tr("Wi-Fi is off on this phone. Turn it on to reach the camera.")
}

/**
 * Whether the phone keeps its own Wi-Fi while on the camera's ([CameraLink.keepsOtherWifi], STA+STA
 * for local-only links, Android 12+). Display only: the link is requested the same way either way.
 */
object WifiSharingWords {
    val TITLE: String get() = tr("Phone's own Wi-Fi")

    fun detail(keeps: Boolean): String =
        if (keeps) tr("Stays on while connected to the camera: this phone can use two Wi-Fi networks at once.")
        else tr("Drops while connected to the camera: this phone can use one Wi-Fi network at a time, so its internet moves to mobile data.")

    /** The one line for pairing and the System screen, only on phones where the other Wi-Fi drops. */
    fun note(keeps: Boolean): String? =
        if (keeps) null else tr("On this phone, its other Wi-Fi drops while it is connected to the camera.")

    /** Pairing's "Your phone keeps its internet" row. */
    fun pairingRow(keeps: Boolean): String =
        if (keeps) tr("The camera never appears as your Wi-Fi in Settings")
        else tr("Over mobile data: this phone's other Wi-Fi drops while connected to the camera")
}
