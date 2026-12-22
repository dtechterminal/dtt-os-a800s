package dtt.a800s.speedcam

import java.io.IOException
import java.io.InputStream

/**
 * Small hand-made netbus files with the real files' shape (fields seen on 20 Dec 2026). Never
 * real data: positions and ids are invented.
 */
object NetbusFixtures {
    fun record(
        id: String, lat: Double, lon: Double, type: String = "speed_fixed", limit: Int? = null, bearing: Int? = null,
        bidirectional: Boolean = false, status: String? = "active",
    ): String =
        """{"id":"$id","lat":$lat,"lon":$lon,"type":"$type","speed_limit_kmh":${limit ?: "null"},"bearing":${bearing ?: "null"},""" +
            """"bidirectional":$bidirectional,"road_name":"Test Road","state":"Karnataka","source":"test","confidence":"high",""" +
            (if (status != null) """"status":"$status",""" else "") + """"last_verified":"2026-12-15","provenance":["test:$id"]}"""

    fun layer(layer: String, snapshot: String, vararg records: String): String =
        """{"layer":"$layer","license":"${if (layer == "osm") "ODbL 1.0" else "Public Government / Verified Open Data"}",""" +
            """"license_url":"","attribution":"${if (layer == "osm") "© OpenStreetMap contributors via Geofabrik" else "Official State Traffic Police & NetBus Verified"}",""" +
            """"source_url":"https://example.invalid","snapshot":"$snapshot","count":${records.size},"records":[${records.joinToString(",")}]}"""

    fun attribution(updated: String, suppressed: List<String> = emptyList(), snapshot: String = updated): String =
        """{"updated":"$updated","layers":[""" +
            """{"layer":"osm","license":"ODbL 1.0","license_url":"https://opendatacommons.org/licenses/odbl/1-0/","attribution":"© OpenStreetMap contributors via Geofabrik","source_url":"https://download.geofabrik.de/asia/india.html","file":"cameras_osm.json","snapshot":"$snapshot","count":3},""" +
            """{"layer":"govt_verified","license":"Public Government / Verified Open Data","license_url":"","attribution":"Official State Traffic Police, Highway Authorities (RTI / Public Portals) & NetBus Verified","source_url":"https://netbus.in/drive","file":"cameras_govt_verified.json","snapshot":"$snapshot","count":2}],""" +
            """"runtime_suppression":{"osm_ids_superseded_by_govt":[${suppressed.joinToString(",") { "\"$it\"" }}]}}"""

    /** A Bengaluru junction: one government camera, its OSM twin 12 m away, one OSM camera 400 m on, one superseded. */
    val GOVT = layer(
        "govt_verified", "2026-12-15",
        record("gov_a", 12.971600, 77.594600, "speed_fixed"),
        record("gov_b", 12.980000, 77.600000, "red_light_ai"),
    )
    val OSM = layer(
        "osm", "2026-12-15",
        record("osm_twin", 12.971700, 77.594650, "speed_fixed", limit = 60, bearing = 90, bidirectional = true),
        record("osm_far", 12.975200, 77.594600, "warning_zone", bearing = 180),
        record("osm_old", 12.990000, 77.610000, "red_light_ai"),
    )
    val ATTRIBUTION = attribution("2026-12-15", suppressed = listOf("osm_old"))
}

/** A netbus.in stand-in: honours If-None-Match, records every request, can fail on demand. */
class FakeNetbusServer : NetbusHttp {
    private val files = HashMap<String, Pair<String, String>>()
    private var tag = 0
    val requests = mutableListOf<Pair<String, Map<String, String>>>()
    var status: Int? = null
    var retryAfterS: Long? = null
    var offline = false
    /** This file never ends: the server keeps sending. */
    var endless: String? = null

    fun put(name: String, body: String) {
        files[name] = "W/\"${++tag}\"" to body
    }

    fun serve(attribution: String = NetbusFixtures.ATTRIBUTION, govt: String = NetbusFixtures.GOVT, osm: String = NetbusFixtures.OSM) {
        put("attribution.json", attribution)
        put("cameras_govt_verified.json", govt)
        put("cameras_osm.json", osm)
    }

    fun names(): List<String> = requests.map { it.first }

    override suspend fun <T> get(url: String, headers: Map<String, String>, read: (InputStream) -> T): HttpAnswer<T> {
        val name = url.removePrefix(Netbus.BASE)
        requests += name to headers
        if (offline) throw IOException("no route to host")
        status?.let { return HttpAnswer.Failed(it, retryAfterS) }
        if (name == endless) {
            return HttpAnswer.Ok(read(object : InputStream() {
                override fun read() = ' '.code
                override fun read(b: ByteArray, off: Int, len: Int): Int = len.also { b.fill(' '.code.toByte(), off, off + len) }
            }), Validators())
        }
        val (etag, body) = files[name] ?: return HttpAnswer.Failed(404)
        if (headers["If-None-Match"] == etag) return HttpAnswer.NotModified
        return HttpAnswer.Ok(read(body.byteInputStream()), Validators(etag, null))
    }
}
