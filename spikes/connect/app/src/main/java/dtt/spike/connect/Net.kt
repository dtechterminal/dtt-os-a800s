package dtt.spike.connect

import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.wifi.WifiInfo
import android.os.Build
import android.os.SystemClock
import dtt.spike.connect.logic.Attempt
import dtt.spike.connect.logic.Probe
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.net.HttpURLConnection
import java.net.Inet4Address
import java.net.URL

/** Network descriptions and HTTP probes. Platform APIs only, no network libraries. */
object Net {
    fun isWifi(cm: ConnectivityManager, n: Network?): Boolean =
        n != null && cm.getNetworkCapabilities(n)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true

    fun describe(cm: ConnectivityManager, n: Network?): String {
        if (n == null) return "none"
        val caps = cm.getNetworkCapabilities(n) ?: return "net $n (gone)"
        return describe(n, caps)
    }

    fun describe(n: Network, caps: NetworkCapabilities): String {
        val parts = mutableListOf<String>()
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) parts += "wifi"
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)) parts += "cellular"
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) parts += "ethernet"
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) parts += "vpn"
        if (caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) parts += "internet"
        if (caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)) parts += "validated"
        if (Build.VERSION.SDK_INT >= 35 &&
            caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_LOCAL_NETWORK)
        ) parts += "local-network"
        val freq = (caps.transportInfo as? WifiInfo)?.frequency?.takeIf { it > 0 }
        return "net $n [${parts.joinToString(",")}]" + (freq?.let { " $it MHz" } ?: "")
    }

    fun wifiNetworkCount(cm: ConnectivityManager): Int =
        @Suppress("DEPRECATION") cm.allNetworks.count { isWifi(cm, it) }

    fun fillWifi(a: Attempt, caps: NetworkCapabilities) {
        val wi = caps.transportInfo as? WifiInfo ?: return
        if (wi.frequency > 0) a.freqMhz = wi.frequency
        if (wi.rssi > -127) a.rssi = wi.rssi
        if (wi.linkSpeed > 0) a.linkSpeedMbps = wi.linkSpeed
        if (Build.VERSION.SDK_INT >= 30) a.wifiStandard = standardName(wi.wifiStandard)
    }

    private fun standardName(s: Int): String = when (s) {
        1 -> "legacy (a/b/g)"
        4 -> "802.11n"
        5 -> "802.11ac"
        6 -> "802.11ax"
        7 -> "802.11ad"
        8 -> "802.11be"
        else -> "unknown ($s)"
    }

    fun gatewayOf(lp: LinkProperties): String? {
        val gw = lp.routes.firstOrNull { it.isDefaultRoute && it.hasGateway() && it.gateway is Inet4Address }
            ?: lp.routes.firstOrNull { it.hasGateway() }
        gw?.gateway?.hostAddress?.let { return it }
        return if (Build.VERSION.SDK_INT >= 30) lp.dhcpServerAddress?.hostAddress else null
    }

    fun ipv4Of(lp: LinkProperties): String? =
        lp.linkAddresses.firstOrNull { it.address is Inet4Address }?.toString()

    /**
     * GET [Probe.url] through [network] (null: the process default, i.e. the system default network,
     * since the app never binds the process). Any HTTP status counts as "reached".
     */
    suspend fun fetch(probe: Probe, network: Network?, timeoutMs: Int = 5000) = withContext(Dispatchers.IO) {
        val t0 = SystemClock.elapsedRealtime()
        var conn: HttpURLConnection? = null
        try {
            val url = URL(probe.url)
            conn = (network?.openConnection(url) ?: url.openConnection()) as HttpURLConnection
            conn.connectTimeout = timeoutMs
            conn.readTimeout = timeoutMs
            conn.instanceFollowRedirects = false
            conn.useCaches = false
            conn.setRequestProperty("Connection", "close")
            val code = conn.responseCode
            val stream = if (code >= 400) conn.errorStream else conn.inputStream
            var total = 0
            stream?.use { s ->
                val buf = ByteArray(4096)
                while (total < 65536) {
                    val r = s.read(buf)
                    if (r < 0) break
                    total += r
                }
            }
            probe.code = code
            probe.bytes = total
        } catch (e: Exception) {
            probe.error = e.javaClass.simpleName + (e.message?.let { ": $it" } ?: "")
        } finally {
            conn?.disconnect()
            probe.ms = SystemClock.elapsedRealtime() - t0
        }
    }
}
