package dtt.a800s.camera.logic

import java.net.URLDecoder

/**
 * A place another app hands over as a `geo:` link (RFC 5870 and the `?q=` forms maps apps use):
 * `geo:49.6117,6.13`, `geo:0,0?q=49.6117,6.13(Label)`, `geo:49.61,6.13?q=Some+words`.
 * [lat]/[lon] null: only words came ([query]), to be looked for in the map.
 */
data class GeoLink(val lat: Double?, val lon: Double?, val label: String?, val query: String?) {
    companion object {
        private val PAIR = Regex("""^\s*(-?\d{1,2}(?:\.\d+)?)\s*,\s*(-?\d{1,3}(?:\.\d+)?)\s*(?:\((.*)\))?\s*$""")

        /** Null for anything that is not a usable `geo:` link. */
        fun parse(uri: String): GeoLink? {
            if (uri.length > 2000 || !uri.startsWith("geo:", ignoreCase = true)) return null
            val rest = uri.substring(4)
            val head = rest.substringBefore('?').substringBefore(';')
            val q = rest.substringAfter('?', "").split('&').firstOrNull { it.startsWith("q=") }?.substring(2)
                ?.let { runCatching { URLDecoder.decode(it, "UTF-8") }.getOrNull() }?.trim()?.takeIf { it.isNotEmpty() }
            // The place in `q` is what the user picked; the head is then often 0,0 or the map's middle.
            q?.let { PAIR.find(it) }?.let { m -> at(m.groupValues[1], m.groupValues[2], m.groupValues[3].clean()) }?.let { return it }
            val here = PAIR.find(head)?.let { m -> at(m.groupValues[1], m.groupValues[2], null) }?.takeIf { it.lat != 0.0 || it.lon != 0.0 }
            return when {
                here != null -> here.copy(label = q.clean())
                q != null -> GeoLink(null, null, null, q.clean())
                else -> null
            }
        }

        private fun at(lat: String, lon: String, label: String?): GeoLink? {
            val la = lat.toDoubleOrNull() ?: return null
            val lo = lon.toDoubleOrNull() ?: return null
            return if (la in -90.0..90.0 && lo in -180.0..180.0) GeoLink(la, lo, label, null) else null
        }

        private fun String?.clean(): String? = this?.filter { !it.isISOControl() }?.trim()?.take(120)?.takeIf { it.isNotEmpty() }
    }
}
