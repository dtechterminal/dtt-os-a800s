package dtt.a800s.camera.fake

import dtt.a800s.camera.SpeedcamLimits
import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.camera.SpeedcamStatus
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.time.Instant
import java.util.zip.GZIPInputStream

/**
 * What the simulated camera does with `PUT /api/v1/speedcams`: unzips the `dtt-speedcams` v1
 * document and checks it as the contract says (format, version, limits, every camera's fields)
 * before taking it. A real camera also indexes the cameras for its alerts; the simulation only
 * keeps the summary that `GET` returns.
 */
object FakeSpeedcams {
    val TYPES = setOf("speed_fixed", "red_light", "average_speed", "mobile", "other")
    val LAYERS = setOf("govt", "osm")

    /** The list a simulated camera starts with: an older one, so the app sees a mismatch and sends its own. */
    val OLDER = SpeedcamStatus(
        version = "2026-12-01-0123456789ab",
        count = 4120,
        fetchedAt = Instant.parse("2026-12-02T08:30:00Z"),
        sources = listOf(
            SpeedcamSource("netbus.in OpenStreetMap layer", "ODbL 1.0", "© OpenStreetMap contributors via Geofabrik", "2026-12-01"),
            SpeedcamSource("netbus.in government layer", "Public Government / Verified Open Data", "Official State Traffic Police, Highway Authorities (RTI / Public Portals) & NetBus Verified", "2026-12-01"),
        ),
    )

    /** The summary of a valid document, or the reason it is refused. */
    fun read(gzipped: ByteArray): Result<SpeedcamStatus> = runCatching {
        require(gzipped.size <= SpeedcamLimits.MAX_GZIP_BYTES) { "too_large" }
        val text = gunzip(gzipped, limit = 64L shl 20).toString(Charsets.UTF_8)
        val doc = Json.parseToJsonElement(text).jsonObject
        require(doc.str("format") == "dtt-speedcams") { "format is not dtt-speedcams" }
        require(doc["v"]?.jsonPrimitive?.intOrNull == 1) { "v is not 1" }
        val version = doc.str("version")?.takeIf { it.isNotBlank() } ?: error("no version")
        val cameras = doc["cameras"] as? JsonArray ?: error("no cameras")
        require(cameras.size <= SpeedcamLimits.MAX_CAMERAS) { "more than ${SpeedcamLimits.MAX_CAMERAS} cameras" }
        require(version.length <= 64 && version.all { it in ' '..'~' }) { "version is not 1–64 printable characters" }
        val ids = HashSet<String>()
        cameras.forEachIndexed { i, e ->
            val c = e as? JsonObject ?: error("camera $i is not an object")
            val id = c.str("id")
            require(id != null && id.toByteArray(Charsets.UTF_8).size in 1..SpeedcamLimits.MAX_ID_BYTES) { "camera $i: id is not 1–64 bytes" }
            require(ids.add(id)) { "duplicate id $id" }
            c["limit_kmh"]?.let { l ->
                require(l is JsonNull || ((l as? JsonPrimitive)?.intOrNull ?: 0) in SpeedcamLimits.MIN_LIMIT_KMH..SpeedcamLimits.MAX_LIMIT_KMH) { "camera $i: limit_kmh out of range" }
            }
            c["bearing_deg"]?.let { b ->
                require(b is JsonNull || ((b as? JsonPrimitive)?.doubleOrNull ?: -1.0) in 0.0..360.0) { "camera $i: bearing_deg out of range" }
            }
            val lat = c.num("lat") ?: error("camera $i has no lat")
            val lon = c.num("lon") ?: error("camera $i has no lon")
            require(lat in -90.0..90.0) { "camera $i: lat out of range" }
            require(lon in -180.0..180.0) { "camera $i: lon out of range" }
            require(c.str("type") in TYPES) { "camera $i has type ${c.str("type")}" }
            require(c.str("layer") in LAYERS) { "camera $i has layer ${c.str("layer")}" }
            require((c["bidirectional"] as? JsonPrimitive)?.booleanOrNull != null) { "camera $i has no bidirectional" }
        }
        val sources = (doc["sources"] as? JsonArray).orEmpty().mapNotNull { s ->
            val o = s as? JsonObject ?: return@mapNotNull null
            SpeedcamSource(o.str("name").orEmpty(), o.str("licence").orEmpty(), o.str("attribution").orEmpty(), o.str("updated"))
        }
        require(sources.size <= SpeedcamLimits.MAX_SOURCES) { "more than ${SpeedcamLimits.MAX_SOURCES} sources" }
        require(sources.all { s -> listOfNotNull(s.name, s.licence, s.attribution, s.updated).all { it.length <= SpeedcamLimits.MAX_SOURCE_CHARS } }) { "a source string is over 256 characters" }
        val fetchedAt = doc.str("fetched_at")?.let { runCatching { Instant.parse(it) }.getOrNull() } ?: error("fetched_at is not RFC 3339")
        SpeedcamStatus(version, cameras.size, fetchedAt, sources)
    }

    private fun JsonObject.str(key: String): String? = (this[key] as? JsonPrimitive)?.takeIf { it.isString }?.content

    private fun JsonObject.num(key: String): Double? = (this[key] as? JsonPrimitive)?.takeIf { !it.isString }?.doubleOrNull

    private fun gunzip(bytes: ByteArray, limit: Long): ByteArray {
        val out = ByteArrayOutputStream()
        GZIPInputStream(ByteArrayInputStream(bytes)).use { input ->
            val buf = ByteArray(64 * 1024)
            var total = 0L
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                total += n
                require(total <= limit) { "unzips to more than $limit bytes" }
                out.write(buf, 0, n)
            }
        }
        return out.toByteArray()
    }
}
