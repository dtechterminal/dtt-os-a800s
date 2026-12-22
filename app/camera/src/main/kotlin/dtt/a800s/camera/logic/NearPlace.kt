package dtt.a800s.camera.logic

import kotlin.math.cos

/**
 * Which clips were recorded near a point on the map, worked out on the phone from the camera's GPS
 * fixes ([Trips.runs]: drives, and the times the car stood still).
 *
 * A clip is near when the car was within [radiusM] of the point at some moment of it, or stood
 * parked there (as [TrackGeo.clipPlace] tells it). A clip the logs say nothing about is not near: it
 * is left out rather than guessed. [lastFixS]: the last fix in the logs, Unix seconds.
 */
class NearPlace(runs: List<List<GpsLines.Line.Point>>, private val lat: Double, private val lon: Double, private val radiusM: Double, private val lastFixS: Long?) {
    private class Run(val startS: Long, val endS: Long, /** Times of the fixes near the point, in order. */ val near: LongArray, val endsNear: Boolean)

    // A quick box first: most fixes are nowhere near. Before [all], which is worked out with it.
    private val dLat = radiusM / M_PER_DEG
    private val dLon = radiusM / (M_PER_DEG * cos(Math.toRadians(lat)).coerceAtLeast(0.01))

    private val all: List<Run> = runs.filter { it.isNotEmpty() }.map { r ->
        val near = r.filter(::isNear)
        Run(r.first().t, r.last().t, LongArray(near.size) { near[it].t }, isNear(r.last()))
    }.sortedBy { it.startS }

    /** A clip from [fromS] to [toS] (Unix seconds); [parked]: the camera recorded it in parking mode. */
    fun has(fromS: Long, toS: Long, parked: Boolean): Boolean {
        var spanned = false
        for (r in all) {
            if (r.startS > toS) break
            if (r.endS < fromS) continue
            spanned = true
            val i = r.near.binarySearch(fromS).let { if (it < 0) -it - 1 else it }
            if (i < r.near.size && r.near[i] <= toS) return true
        }
        if (spanned) return false
        // No fix in its time: the car stood where the fixes before it end, if the logs go on past
        // the clip or the camera itself says it was parked.
        val before = all.lastOrNull { it.endS <= fromS } ?: return false
        return before.endsNear && fromS - before.endS <= TrackGeo.PARKED_MAX_S && (parked || lastFixS != null && lastFixS >= fromS)
    }

    private fun isNear(p: GpsLines.Line.Point): Boolean =
        p.lat - lat in -dLat..dLat && p.lon - lon in -dLon..dLon && Trips.distanceM(lat, lon, p.lat, p.lon) <= radiusM

    companion object {
        /** A little under the real one, so that the box is never too small. */
        private const val M_PER_DEG = 111_000.0

        /**
         * The fix closest to a tap at [lat], [lon], if it is within [withinM]: a finger is wider than
         * a road. Null: the tap stands as it is.
         */
        fun snap(runs: List<List<GpsLines.Line.Point>>, lat: Double, lon: Double, withinM: Double): Pair<Double, Double>? =
            runs.asSequence().flatten()
                .filter { it.lat - lat in -withinM / M_PER_DEG..withinM / M_PER_DEG }
                .map { it to Trips.distanceM(lat, lon, it.lat, it.lon) }
                .filter { it.second <= withinM }.minByOrNull { it.second }?.first?.let { it.lat to it.lon }

        /** The places the car stood at without driving: one point for each, those within [apartM] of another left out. */
        fun stops(runs: List<List<GpsLines.Line.Point>>, trips: List<Trips.Trip>, apartM: Double = 100.0): List<GpsLines.Line.Point> {
            val drives = trips.mapTo(HashSet()) { it.start.epochSecond }
            val out = mutableListOf<GpsLines.Line.Point>()
            for (r in runs) {
                if (r.isEmpty() || r.first().t in drives) continue
                val p = r[r.size / 2]
                if (out.none { Trips.distanceM(it.lat, it.lon, p.lat, p.lon) <= apartM }) out += p
            }
            return out
        }
    }
}
