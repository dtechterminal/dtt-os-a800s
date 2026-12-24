package dtt.a800s.camera.logic

import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.max
import kotlin.math.sin

/**
 * Track geometry for the maps (PLAN §7: computed on the phone from the raw GPS logs): the box a
 * map must show, and the part of a trip a clip covers. Pure, so the map code stays a thin view.
 */
object TrackGeo {
    /** Metres per degree of latitude (and of longitude at the equator). */
    private const val M_PER_DEG = 111_320.0

    /** The smallest box a map zooms to, so one fix or a parked car is not shown at street level. */
    const val MIN_SPAN_M = 400.0

    data class Bounds(val south: Double, val west: Double, val north: Double, val east: Double) {
        val centerLat: Double get() = (south + north) / 2
        val centerLon: Double get() = (west + east) / 2

        fun contains(lat: Double, lon: Double): Boolean = lat in south..north && lon in west..east

        /** Grows the box around its centre until it is at least [minM] metres each way. */
        fun withMinSpan(minM: Double = MIN_SPAN_M): Bounds {
            val needLat = minM / M_PER_DEG
            val needLon = minM / (M_PER_DEG * max(cos(Math.toRadians(centerLat)), 0.01))
            val halfLat = max(north - south, needLat) / 2
            val halfLon = max(east - west, needLon) / 2
            return Bounds(
                (centerLat - halfLat).coerceAtLeast(-85.0), (centerLon - halfLon).coerceAtLeast(-180.0),
                (centerLat + halfLat).coerceAtMost(85.0), (centerLon + halfLon).coerceAtMost(180.0),
            )
        }
    }

    /** The box around every point of every track, or null when there is nothing to show. */
    fun bounds(tracks: List<List<GpsLines.Line.Point>>): Bounds? {
        var s = Double.POSITIVE_INFINITY
        var w = Double.POSITIVE_INFINITY
        var n = Double.NEGATIVE_INFINITY
        var e = Double.NEGATIVE_INFINITY
        for (t in tracks) for (p in t) {
            if (!valid(p.lat, p.lon)) continue
            if (p.lat < s) s = p.lat
            if (p.lat > n) n = p.lat
            if (p.lon < w) w = p.lon
            if (p.lon > e) e = p.lon
        }
        return if (s > n) null else Bounds(s, w, n, e)
    }

    /** The fixes recorded between [fromS] and [toS] (Unix seconds, inclusive), in time order. */
    fun segment(track: List<GpsLines.Line.Point>, fromS: Long, toS: Long): List<GpsLines.Line.Point> =
        track.filter { it.t in fromS..toS }.sortedBy { it.t }

    /** The fix closest in time to [t], if one is within [maxGapS]. */
    fun at(track: List<GpsLines.Line.Point>, t: Long, maxGapS: Long = Trips.GAP_S): GpsLines.Line.Point? =
        track.minByOrNull { abs(it.t - t) }?.takeIf { abs(it.t - t) <= maxGapS }

    /**
     * Latitude and longitude at [t] (Unix seconds) on [segment], in time order: between two fixes on
     * the straight line, before the first and after the last at that fix. Over a hole in the log
     * longer than [maxGapS] it stays at the fix before: where the car went meanwhile is not known.
     */
    fun along(segment: List<GpsLines.Line.Point>, t: Double, maxGapS: Long = 5): Pair<Double, Double>? {
        val next = segment.indexOfFirst { it.t > t }
        if (next <= 0) return (if (next == 0) segment.first() else segment.lastOrNull())?.let { it.lat to it.lon }
        val a = segment[next - 1]
        val b = segment[next]
        if (b.t - a.t > maxGapS) return a.lat to a.lon
        val f = (t - a.t) / (b.t - a.t)
        return a.lat + (b.lat - a.lat) * f to a.lon + (b.lon - a.lon) * f
    }

    /**
     * The speed at [t] (Unix seconds) on [segment], in time order: between two fixes in proportion,
     * else that of the nearest fix. Null when that is more than [maxGapS] away or has no speed.
     */
    fun speedAlong(segment: List<GpsLines.Line.Point>, t: Double, maxGapS: Long): Double? {
        val next = segment.indexOfFirst { it.t > t }
        val a = if (next < 0) segment.lastOrNull() else segment.getOrNull(next - 1)
        val b = segment.getOrNull(next)
        val from = a?.speed
        val to = b?.speed
        if (from != null && to != null && b.t - a.t <= maxGapS) return from + (to - from) * (t - a.t) / (b.t - a.t)
        return listOfNotNull(a, b).minByOrNull { abs(it.t - t) }?.takeIf { abs(it.t - t) <= maxGapS }?.speed
    }

    /** A closed ring of points [radiusM] metres around a point, as latitude and longitude. */
    fun ring(lat: Double, lon: Double, radiusM: Double, corners: Int = 72): List<Pair<Double, Double>> {
        val dLat = radiusM / M_PER_DEG
        val dLon = dLat / max(cos(Math.toRadians(lat)), 0.01)
        return List(corners) { i ->
            val a = 2 * Math.PI * i / corners
            lat + dLat * sin(a) to lon + dLon * cos(a)
        }.let { it + it.first() }
    }

    /** Where a clip was recorded: its part of a trip, or where the car was parked. */
    data class ClipPlace(
        val trip: Trips.Trip?,
        /** The clip's fixes (empty when parked). */
        val segment: List<GpsLines.Line.Point>,
        /** The point to mark: the hard brake inside the clip, else its middle, else the parking spot. */
        val point: GpsLines.Line.Point,
        val parked: Boolean,
    )

    /** How long after a trip a clip still counts as recorded where that trip ended (parking mode). */
    const val PARKED_MAX_S = 24 * 3600L

    /**
     * Places a clip recorded from [fromS] to [toS] (Unix seconds) on the trips: the trip that spans
     * it, else where the fixes of its time are when the car stood still ([runs], [Trips.runs]), else
     * the end of the latest trip that ended before it (the car parked there), else null.
     */
    fun clipPlace(trips: List<Trips.Trip>, fromS: Long, toS: Long, runs: List<List<GpsLines.Line.Point>> = emptyList()): ClipPlace? {
        val trip = trips.firstOrNull { fromS <= it.end.epochSecond && toS >= it.start.epochSecond }
        if (trip != null) {
            val seg = segment(trip.points, fromS, toS)
            // A brake begins up to BRAKE_WINDOW_S before the stop that an impact clip starts with.
            val brake = trip.brakePoints.firstOrNull { it.t in (fromS - Trips.BRAKE_WINDOW_S)..toS }
            val point = brake ?: at(seg.ifEmpty { trip.points }, (fromS + toS) / 2) ?: return null
            return ClipPlace(trip, seg, point, parked = false)
        }
        val stood = runs.filter { it.first().t <= toS && it.last().t >= fromS }.flatMap { segment(it, fromS, toS) }
        if (stood.isNotEmpty()) return ClipPlace(null, emptyList(), stood[stood.size / 2], parked = true)
        val before = trips.filter { it.end.epochSecond <= fromS && fromS - it.end.epochSecond <= PARKED_MAX_S }.maxByOrNull { it.end }
        val spot = before?.points?.lastOrNull() ?: return null
        return ClipPlace(before, emptyList(), spot, parked = true)
    }

    private fun valid(lat: Double, lon: Double) = lat.isFinite() && lon.isFinite() && abs(lat) <= 90 && abs(lon) <= 180
}
