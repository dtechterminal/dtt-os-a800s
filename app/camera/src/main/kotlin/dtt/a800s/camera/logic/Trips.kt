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
 * names). `speed` is km/h (the GPS-line parsers convert the log's cm/s); without speeds a trip has
 * no hard-brake count rather than a wrong one.
 *
 * The camera marks indoor drift as valid fixes (A50: a bench minute of 0.5–0.9 km jumps a second
 * with speed 0 became a 36.5 km trip), so fixes are filtered first ([plausibleRuns]) and short
 * moves are not added up ([countedDistanceM]).
 */
object Trips {
    /** A gap longer than this between fixes ends a trip. */
    const val GAP_S = 300L

    /** Trips shorter than this are dropped (parking manoeuvres, GPS drift). */
    const val MIN_DISTANCE_M = 300.0

    /** A fix that implies more than this from the last accepted one is a GPS jump (A50). */
    const val MAX_SPEED_KMH = 300.0

    /**
     * Doppler check, for fixes at most [DOPPLER_WINDOW_S] apart that both have the log's speed
     * column: the distance may imply at most [DOPPLER_FACTOR] times the faster reading plus
     * [DOPPLER_MARGIN_KMH]. The log has no HDOP or accuracy, so this is its only quality signal.
     */
    const val DOPPLER_WINDOW_S = 5L
    const val DOPPLER_FACTOR = 1.5
    const val DOPPLER_MARGIN_KMH = 36.0

    /** The Doppler check's margin for the moves [countedDistanceM] adds up (seconds to minutes long, so tighter). */
    const val COUNT_MARGIN_KMH = 10.0

    /** Moves shorter than this from the last counted fix add nothing (a parked car's wander). */
    const val JITTER_M = 15.0

    /**
     * A fix whose speed column reads below walking pace is standing still: its move adds nothing
     * (the distance comes back once the car moves on). Indoors the A800S's receiver reads 0–10 km/h
     * while still, mostly under 5 (run 3's bench log: 3,691 fixes under 3, 404 at 3–6, 12 above).
     */
    const val STOPPED_KMH = 5.0

    /**
     * This many fixes in a row that each follow plausibly from the one before, but not from the
     * last accepted fix, mean the earlier fix was the bad one: the trip ends there and a new one
     * starts with them, without counting the jump.
     */
    const val REANCHOR_FIXES = 5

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

    fun compute(points: List<GpsLines.Line.Point>, places: List<Place> = emptyList()): List<Trip> = compute(runs(points), places)

    /**
     * The fixes without the implausible ones, split where the log has a gap over [GAP_S] or the GPS
     * settled somewhere else, in time order: the drives and also the times the car stood still.
     */
    fun runs(points: List<GpsLines.Line.Point>): List<List<GpsLines.Line.Point>> {
        val sorted = points.sortedBy { it.t }
        val groups = mutableListOf<MutableList<GpsLines.Line.Point>>()
        for (p in sorted) {
            val g = groups.lastOrNull()
            if (g == null || p.t - g.last().t > GAP_S) groups += mutableListOf(p) else g += p
        }
        return groups.flatMap(::plausibleRuns)
    }

    /** The trips among [runs]: those that went somewhere. Newest first. */
    @JvmName("computeRuns")
    fun compute(runs: List<List<GpsLines.Line.Point>>, places: List<Place> = emptyList()): List<Trip> =
        runs.mapNotNull { g ->
            val d = countedDistanceM(g)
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

    /** Whether [b] can follow [a] (A50): no faster than [MAX_SPEED_KMH], and not far beyond what the speed column says. */
    fun plausible(a: GpsLines.Line.Point, b: GpsLines.Line.Point): Boolean {
        val dt = b.t - a.t
        if (dt <= 0) return false // a repeated or out-of-order second
        val kmh = distanceM(a.lat, a.lon, b.lat, b.lon) / dt * 3.6
        if (kmh > MAX_SPEED_KMH) return false
        val sa = a.speed
        val sb = b.speed
        if (dt <= DOPPLER_WINDOW_S && sa != null && sb != null && kmh > maxOf(sa, sb) * DOPPLER_FACTOR + DOPPLER_MARGIN_KMH) return false
        return true
    }

    /**
     * The fixes of one group (sorted, no gap over [GAP_S]) without the implausible ones, split
     * where the GPS settled somewhere else ([REANCHOR_FIXES]). Each fix is judged against the last
     * accepted one, so a run of drift is dropped as a whole.
     */
    fun plausibleRuns(g: List<GpsLines.Line.Point>): List<List<GpsLines.Line.Point>> {
        val runs = mutableListOf<List<GpsLines.Line.Point>>()
        var run = mutableListOf<GpsLines.Line.Point>()
        val pending = mutableListOf<GpsLines.Line.Point>()
        for (p in g) {
            val last = run.lastOrNull()
            when {
                last == null || plausible(last, p) -> {
                    run += p
                    pending.clear()
                }
                pending.isEmpty() || plausible(pending.last(), p) -> {
                    pending += p
                    if (pending.size >= REANCHOR_FIXES) {
                        runs += run
                        run = pending.toMutableList()
                        pending.clear()
                    }
                }
                else -> {
                    pending.clear()
                    pending += p
                }
            }
        }
        if (run.isNotEmpty()) runs += run
        return runs
    }

    /**
     * Distance along [g], counting a fix only once it is [JITTER_M] from the last counted one, the
     * receiver does not say it stands still, the move averages at least [STOPPED_KMH], and (where
     * the log has speeds) it is no faster than the fastest reading since the last counted fix
     * allows ([DOPPLER_FACTOR], [COUNT_MARGIN_KMH]). A move that fails is drift: the count starts
     * again from there, without it.
     */
    fun countedDistanceM(g: List<GpsLines.Line.Point>): Double {
        var from = g.firstOrNull() ?: return 0.0
        var fastest: Double? = from.speed
        var d = 0.0
        for (p in g) {
            p.speed?.let { v -> fastest = maxOf(fastest ?: v, v) }
            if ((p.speed ?: STOPPED_KMH) < STOPPED_KMH) continue
            val step = distanceM(from.lat, from.lon, p.lat, p.lon)
            if (step < JITTER_M) continue
            val kmh = step / (p.t - from.t).coerceAtLeast(1) * 3.6
            val readings = fastest
            if (kmh >= STOPPED_KMH && (readings == null || kmh <= readings * DOPPLER_FACTOR + COUNT_MARGIN_KMH)) d += step
            from = p
            fastest = p.speed
        }
        return d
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
