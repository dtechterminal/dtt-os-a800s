package dtt.a800s.camera.logic

import java.time.Instant
import kotlin.math.asin
import kotlin.math.cos
import kotlin.math.pow
import kotlin.math.sin
import kotlin.math.sqrt

/**
 * Trips computed on the phone from raw GPS logs (PLAN §7). A placeholder: dtt-core will own trips
 * and G-force (D12). `ts` is UTC Unix seconds (checked on the A800S against the local-time clip
 * names). `speed` is km/h; a source whose speed unit is unknown leaves it null (the A800S until
 * Phase 0 settles Q8), and then a trip has no hard-brake count rather than a wrong one.
 */
object Trips {
    /** A gap longer than this between fixes ends a trip. */
    const val GAP_S = 300L

    /** Trips shorter than this are dropped (parking manoeuvres, GPS drift). */
    const val MIN_DISTANCE_M = 300.0

    /** A speed drop at least this large within [BRAKE_WINDOW_S] counts as hard braking. */
    const val BRAKE_DROP_KMH = 15.0
    const val BRAKE_WINDOW_S = 2L

    data class Place(val name: String, val lat: Double, val lon: Double, val radiusM: Double = 400.0)

    data class Trip(
        val start: Instant,
        val end: Instant,
        val distanceM: Double,
        val from: String,
        val to: String,
        /** Null when no fix of the trip has a speed: hard braking can't be told. */
        val hardBrakes: Int?,
        val points: List<GpsLines.Line.Point>,
    ) {
        val durationS: Long get() = end.epochSecond - start.epochSecond

        /** Where each hard brake began, for the map markers (same rule as [hardBrakes]). */
        val brakePoints: List<GpsLines.Line.Point> by lazy {
            if (hardBrakes == null) emptyList() else hardBrakeIndices(points).map { points[it] }
        }
    }

    /** [hardBrakes] is null when any trip's count is unknown. */
    data class Summary(val trips: Int, val distanceM: Double, val hardBrakes: Int?)

    fun compute(points: List<GpsLines.Line.Point>, places: List<Place> = emptyList()): List<Trip> {
        val sorted = points.sortedBy { it.t }
        val groups = mutableListOf<MutableList<GpsLines.Line.Point>>()
        for (p in sorted) {
            val g = groups.lastOrNull()
            if (g == null || p.t - g.last().t > GAP_S) groups += mutableListOf(p) else g += p
        }
        return groups.mapNotNull { g ->
            val d = g.zipWithNext { a, b -> distanceM(a.lat, a.lon, b.lat, b.lon) }.sum()
            if (d < MIN_DISTANCE_M) return@mapNotNull null
            Trip(
                start = Instant.ofEpochSecond(g.first().t),
                end = Instant.ofEpochSecond(g.last().t),
                distanceM = d,
                from = placeName(g.first(), places),
                to = placeName(g.last(), places),
                hardBrakes = if (g.any { it.speed != null }) hardBrakes(g) else null,
                points = g,
            )
        }.sortedByDescending { it.start }
    }

    fun summary(trips: List<Trip>): Summary = Summary(
        trips.size,
        trips.sumOf { it.distanceM },
        if (trips.any { it.hardBrakes == null }) null else trips.sumOf { it.hardBrakes ?: 0 },
    )

    fun hardBrakes(g: List<GpsLines.Line.Point>): Int = hardBrakeIndices(g).size

    /** Indices of the fixes where a hard brake began: a drop of [BRAKE_DROP_KMH] within [BRAKE_WINDOW_S]. */
    fun hardBrakeIndices(g: List<GpsLines.Line.Point>): List<Int> {
        val found = mutableListOf<Int>()
        var i = 0
        while (i < g.size) {
            val a = g[i]
            val sa = a.speed
            var hit = -1
            if (sa != null) {
                var j = i + 1
                while (j < g.size && g[j].t - a.t <= BRAKE_WINDOW_S) {
                    val sb = g[j].speed
                    if (sb != null && sa - sb >= BRAKE_DROP_KMH) {
                        hit = j
                        break
                    }
                    j++
                }
            }
            if (hit >= 0) {
                found += i
                i = hit + 1
            } else {
                i++
            }
        }
        return found
    }

    private fun placeName(p: GpsLines.Line.Point, places: List<Place>): String =
        places.filter { distanceM(p.lat, p.lon, it.lat, it.lon) <= it.radiusM }
            .minByOrNull { distanceM(p.lat, p.lon, it.lat, it.lon) }?.name
            ?: formatLatLon(p.lat, p.lon)

    fun formatLatLon(lat: Double, lon: Double): String =
        "%.4f %s, %.4f %s".fmt(kotlin.math.abs(lat), if (lat >= 0) "N" else "S", kotlin.math.abs(lon), if (lon >= 0) "E" else "W")

    /** Haversine distance in metres. */
    fun distanceM(lat1: Double, lon1: Double, lat2: Double, lon2: Double): Double {
        val r = 6_371_000.0
        val dLat = Math.toRadians(lat2 - lat1)
        val dLon = Math.toRadians(lon2 - lon1)
        val a = sin(dLat / 2).pow(2) + cos(Math.toRadians(lat1)) * cos(Math.toRadians(lat2)) * sin(dLon / 2).pow(2)
        return 2 * r * asin(sqrt(a))
    }
}
