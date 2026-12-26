package dtt.a800s.speedcam

import dtt.a800s.camera.SpeedcamLimits
import dtt.a800s.camera.SpeedcamSource
import java.io.BufferedWriter
import java.io.OutputStream
import java.io.OutputStreamWriter
import java.math.BigDecimal
import java.math.RoundingMode
import java.security.MessageDigest
import java.time.Instant
import java.time.LocalDate
import java.time.temporal.ChronoUnit
import java.util.zip.GZIPOutputStream
import kotlin.math.asin
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlin.math.sqrt

/** One camera as the `dtt-speedcams` v1 document carries it. */
data class Speedcam(
    val id: String,
    val lat: Double,
    val lon: Double,
    /** One of [SpeedcamConvert.TYPES]. */
    val type: String,
    val limitKmh: Int?,
    val bearingDeg: Double?,
    val bidirectional: Boolean,
    /** `govt` or `osm`. */
    val layer: String,
)

/** netbus records → contract cameras. */
object SpeedcamConvert {
    const val LAYER_GOVT = "govt"
    const val LAYER_OSM = "osm"
    val TYPES = setOf("speed_fixed", "red_light", "average_speed", "mobile", "other")

    /**
     * netbus `type` → the contract's set. Seen on 20 Dec 2026: `speed_fixed`, `red_light_ai`,
     * `speed_average`, and `warning_zone` (OSM traffic-surveillance cameras, low confidence).
     * Anything unknown is `other`, so a new netbus type still reaches the camera.
     */
    fun type(netbus: String?): String = when (netbus?.trim()?.lowercase()) {
        "speed_fixed", "speed", "speed_camera", "fixed_speed" -> "speed_fixed"
        "red_light", "red_light_ai", "red_light_camera", "rlvd" -> "red_light"
        "speed_average", "average_speed", "section", "section_control" -> "average_speed"
        "mobile", "speed_mobile", "mobile_speed" -> "mobile"
        else -> "other"
    }

    /**
     * The camera for [r], or null when it is not `active` or not on the map. A record without a
     * `status` counts as active (every record had one on 20 Dec 2026). Positions keep 6 decimals
     * (about 0.1 m, netbus's own precision); limits outside 5–200 km/h (inside the contract's
     * 1–250) are dropped; bearings are folded into 0–360°. Ids over the contract's 64 bytes drop
     * the record (netbus ids are 16 characters).
     *
     * `bearing` goes through as `bearing_deg`, which the contract defines as the course of the
     * traffic the camera enforces (not where the lens points). netbus does not document its
     * field; its data says it is the course (checked 20 Dec 2026): the two cameras of
     * average-speed zone osm_rel_17784812 both say 10°, and the course from the first to the
     * second is 9.7°; every OSM record has one (OSM rarely tags directions, so netbus derives it
     * from the road), a third are `bidirectional`, and 27 of 35 speed-camera and surveillance
     * records at the same spot agree within 45°. So no 180° turn.
     */
    fun camera(r: NetbusRecord, layer: String): Speedcam? {
        if (r.status != null && !r.status.trim().equals("active", ignoreCase = true)) return null
        if (r.id.toByteArray(Charsets.UTF_8).size > SpeedcamLimits.MAX_ID_BYTES) return null
        if (r.lat !in -90.0..90.0 || r.lon !in -180.0..180.0 || (r.lat == 0.0 && r.lon == 0.0)) return null
        val limit = r.speedLimitKmh?.roundToInt()?.takeIf { it in 5..200 }
        val bearing = r.bearing?.let { ((it % 360.0) + 360.0) % 360.0 }?.let { round(it, 1) }
        return Speedcam(r.id, round(r.lat, 6), round(r.lon, 6), type(r.type), limit, bearing, r.bidirectional, layer)
    }

    internal fun round(v: Double, places: Int): Double = BigDecimal(v).setScale(places, RoundingMode.HALF_UP).toDouble()
}

/** The layers merged into one list. */
object SpeedcamMerge {
    /** OSM cameras this close to a government camera are the same camera. */
    const val DUPLICATE_M = 30.0

    data class Result(val cameras: List<Speedcam>, val suppressed: Int, val duplicates: Int)

    /**
     * Government cameras first; then OSM cameras that netbus does not mark superseded
     * ([suppressedOsm]) and that are not within [radiusM] of a government camera. A dropped OSM
     * duplicate of the same type fills the government camera's missing limit and direction
     * (government records rarely have them). Ids are unique (the first wins); the list is sorted by id.
     */
    fun merge(govt: List<Speedcam>, osm: List<Speedcam>, suppressedOsm: Set<String>, radiusM: Double = DUPLICATE_M): Result {
        val kept = LinkedHashMap<String, Speedcam>()
        govt.forEach { kept.putIfAbsent(it.id, it) }
        val grid = Grid(radiusM)
        kept.values.forEach(grid::add)
        var suppressed = 0
        var duplicates = 0
        for (o in osm) {
            if (o.id in suppressedOsm) { suppressed++; continue }
            if (o.id in kept) continue
            val g = grid.nearest(o)
            if (g != null) {
                duplicates++
                if (g.type == o.type) kept[g.id] = fill(kept.getValue(g.id), o)
                continue
            }
            kept[o.id] = o
        }
        return Result(kept.values.sortedBy { it.id }, suppressed, duplicates)
    }

    /** [cameras] without those that are within [radiusM] of one of [others]. */
    fun without(cameras: List<Speedcam>, others: List<Speedcam>, radiusM: Double = DUPLICATE_M): List<Speedcam> {
        if (others.isEmpty()) return cameras
        val grid = Grid(radiusM)
        others.forEach(grid::add)
        return cameras.filter { grid.nearest(it) == null }
    }

    private fun fill(g: Speedcam, o: Speedcam): Speedcam = g.copy(
        limitKmh = g.limitKmh ?: o.limitKmh,
        bearingDeg = g.bearingDeg ?: o.bearingDeg,
        bidirectional = if (g.bearingDeg == null && o.bearingDeg != null) o.bidirectional else g.bidirectional,
    )

    /** Metres between two points (haversine, mean Earth radius). */
    fun distanceM(aLat: Double, aLon: Double, bLat: Double, bLon: Double): Double {
        val p1 = Math.toRadians(aLat)
        val p2 = Math.toRadians(bLat)
        val dp = p2 - p1
        val dl = Math.toRadians(bLon - aLon)
        val h = sin(dp / 2).let { it * it } + cos(p1) * cos(p2) * sin(dl / 2).let { it * it }
        return 2 * 6_371_000.0 * asin(sqrt(h.coerceIn(0.0, 1.0)))
    }

    /** Cameras by 0.001° cell (at least 90 m wide below 35° latitude), so a lookup checks 9 cells, not every camera. */
    private class Grid(private val radiusM: Double) {
        private val cell = maxOf(0.001, radiusM / 50_000.0)
        private val cells = HashMap<Long, MutableList<Speedcam>>()
        private fun key(i: Long, j: Long) = (i shl 32) xor (j and 0xffffffffL)
        private fun index(v: Double) = floor(v / cell).toLong()

        fun add(c: Speedcam) {
            cells.getOrPut(key(index(c.lat), index(c.lon))) { ArrayList(1) }.add(c)
        }

        fun nearest(c: Speedcam): Speedcam? {
            val i = index(c.lat)
            val j = index(c.lon)
            var best: Speedcam? = null
            var bestM = radiusM
            for (di in -1L..1L) for (dj in -1L..1L) {
                cells[key(i + di, j + dj)]?.forEach { g ->
                    val m = distanceM(c.lat, c.lon, g.lat, g.lon)
                    if (m <= bestM) { best = g; bestM = m }
                }
            }
            return best
        }
    }
}

/** The list's `version`: stable for the same cameras and sources, whatever order they came in. */
object SpeedcamVersion {
    private val DATE = Regex("\\d{4}-\\d{2}-\\d{2}")

    /**
     * `<date>-<first 12 hex of SHA-256>` over a canonical text of the sources and the cameras
     * sorted by id (fixed decimals, root locale). [date] is netbus's `updated`, else the newest
     * source date. `fetched_at` is not in it, so fetching the same data again keeps the version.
     */
    fun of(cameras: List<Speedcam>, sources: List<SpeedcamSource>, date: String?): String {
        val md = MessageDigest.getInstance("SHA-256")
        fun line(s: String) = md.update((s + "\n").toByteArray(Charsets.UTF_8))
        line("dtt-speedcams-v1")
        sources.sortedWith(compareBy({ it.name }, { it.updated })).forEach { line("source|${it.name}|${it.licence}|${it.attribution}|${it.updated.orEmpty()}") }
        cameras.sortedBy { it.id }.forEach { c ->
            line(
                "cam|${c.id}|${fixed(c.lat, 6)}|${fixed(c.lon, 6)}|${c.type}|${c.limitKmh ?: ""}|" +
                    "${c.bearingDeg?.let { fixed(it, 1) } ?: ""}|${c.bidirectional}|${c.layer}",
            )
        }
        val hex = md.digest().joinToString("") { "%02x".format(it) }
        val day = date?.takeIf { DATE.matches(it) } ?: sources.mapNotNull { it.updated?.takeIf(DATE::matches) }.maxOrNull() ?: "undated"
        return "$day-${hex.take(12)}"
    }

    internal fun fixed(v: Double, places: Int): String = BigDecimal(v).setScale(places, RoundingMode.HALF_UP).toPlainString()

    /** [fixed] without trailing zeros, for the compact document (`12.98`, `270`). */
    internal fun compact(v: Double, places: Int): String =
        BigDecimal(v).setScale(places, RoundingMode.HALF_UP).stripTrailingZeros().toPlainString().let { if (it == "-0") "0" else it }

    /** A `YYYY-MM-DD` date, or null. */
    fun date(s: String?): LocalDate? = s?.takeIf { DATE.matches(it) }?.let { runCatching { LocalDate.parse(it) }.getOrNull() }
}

/** Writes the `dtt-speedcams` v1 document (gzipped JSON) that `PUT /api/v1/speedcams` takes. */
object SpeedcamDoc {
    const val FORMAT = "dtt-speedcams"
    const val V = 1

    /** [sources] within the contract: at most 16, each string at most 256 characters. */
    fun fit(sources: List<SpeedcamSource>): List<SpeedcamSource> = sources.take(SpeedcamLimits.MAX_SOURCES).map { s ->
        fun cut(v: String) = if (v.length <= SpeedcamLimits.MAX_SOURCE_CHARS) v else v.take(SpeedcamLimits.MAX_SOURCE_CHARS - 1) + "…"
        SpeedcamSource(cut(s.name), cut(s.licence), cut(s.attribution), s.updated?.let(::cut))
    }

    /**
     * Writes the document to [out] (gzipped; closes [out]): compact JSON, no whitespace, numbers
     * without trailing zeros (about 14 bytes a camera gzipped). Missing values are explicit
     * nulls. Throws when there are more cameras than the contract allows.
     */
    fun write(out: OutputStream, version: String, fetchedAt: Instant, sources: List<SpeedcamSource>, cameras: List<Speedcam>) {
        check(cameras.size <= SpeedcamLimits.MAX_CAMERAS) { "${cameras.size} cameras, more than ${SpeedcamLimits.MAX_CAMERAS}" }
        BufferedWriter(OutputStreamWriter(GZIPOutputStream(out, 64 * 1024), Charsets.UTF_8), 64 * 1024).use { w ->
            w.write("{\"format\":"); str(w, FORMAT)
            w.write(",\"v\":$V,\"version\":"); str(w, version)
            w.write(",\"fetched_at\":"); str(w, fetchedAt.truncatedTo(ChronoUnit.SECONDS).toString())
            w.write(",\"sources\":[")
            sources.forEachIndexed { i, s ->
                if (i > 0) w.write(",")
                w.write("{\"name\":"); str(w, s.name)
                w.write(",\"licence\":"); str(w, s.licence)
                w.write(",\"attribution\":"); str(w, s.attribution)
                w.write(",\"updated\":"); s.updated?.let { str(w, it) } ?: w.write("null")
                w.write("}")
            }
            w.write("],\"cameras\":[")
            cameras.forEachIndexed { i, c ->
                if (i > 0) w.write(",")
                w.write("{\"id\":"); str(w, c.id)
                w.write(",\"lat\":${SpeedcamVersion.compact(c.lat, 6)},\"lon\":${SpeedcamVersion.compact(c.lon, 6)},\"type\":")
                str(w, c.type)
                w.write(",\"limit_kmh\":${c.limitKmh ?: "null"},\"bearing_deg\":${c.bearingDeg?.let { SpeedcamVersion.compact(it, 1) } ?: "null"}")
                w.write(",\"bidirectional\":${c.bidirectional},\"layer\":"); str(w, c.layer)
                w.write("}")
            }
            w.write("]}")
        }
    }

    private fun str(w: BufferedWriter, s: String) {
        w.write('"'.code)
        for (ch in s) {
            when {
                ch == '"' -> w.write("\\\"")
                ch == '\\' -> w.write("\\\\")
                ch == '\n' -> w.write("\\n")
                ch == '\r' -> w.write("\\r")
                ch == '\t' -> w.write("\\t")
                ch < ' ' || ch == ' ' || ch == ' ' -> w.write("\\u%04x".format(ch.code))
                else -> w.write(ch.code)
            }
        }
        w.write('"'.code)
    }
}
