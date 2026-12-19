package dtt.a800s.camera

import dtt.a800s.camera.fake.FakeData
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.camera.logic.Trips
import org.testng.annotations.Test
import java.time.Instant
import java.time.ZoneId
import kotlin.math.cos
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class TrackGeoTest {
    private fun p(t: Long, lat: Double, lon: Double, speed: Double? = 30.0) = GpsLines.Line.Point(t, lat, lon, speed, 0.0, emptyList(), null)

    @Test
    fun boundsCoverEveryTrackAndSkipBadFixes() {
        val a = listOf(p(0, 12.93, 77.62), p(2, 12.97, 77.59))
        val b = listOf(p(10, 13.19, 77.70), p(12, Double.NaN, 77.0), p(14, 95.0, 77.0))
        val box = assertNotNull(TrackGeo.bounds(listOf(a, b)))
        assertEquals(TrackGeo.Bounds(12.93, 77.59, 13.19, 77.70), box)
        assertTrue(box.contains(13.0, 77.65))
        assertNull(TrackGeo.bounds(emptyList()))
        assertNull(TrackGeo.bounds(listOf(emptyList())))
    }

    @Test
    fun oneFixGrowsToTheMinimumSpanAroundIt() {
        val box = assertNotNull(TrackGeo.bounds(listOf(listOf(p(0, 12.9352, 77.6245))))).withMinSpan(400.0)
        val latM = (box.north - box.south) * 111_320.0
        val lonM = (box.east - box.west) * 111_320.0 * cos(Math.toRadians(box.centerLat))
        assertEquals(400.0, latM, 0.5)
        assertEquals(400.0, lonM, 0.5)
        assertEquals(12.9352, box.centerLat, 1e-9)
        assertEquals(77.6245, box.centerLon, 1e-9)
    }

    @Test
    fun aLargeBoxKeepsItsSize() {
        val box = TrackGeo.Bounds(12.93, 77.59, 13.19, 77.70)
        val grown = box.withMinSpan(400.0)
        assertEquals(box.south, grown.south, 1e-9)
        assertEquals(box.west, grown.west, 1e-9)
        assertEquals(box.north, grown.north, 1e-9)
        assertEquals(box.east, grown.east, 1e-9)
    }

    @Test
    fun segmentIsTheClipsFixesInclusive() {
        val track = (0L..100L step 2).map { p(1_000 + it, 12.9 + it * 1e-4, 77.6) }
        val seg = TrackGeo.segment(track, 1_010, 1_020)
        assertEquals((1_010L..1_020L step 2).toList(), seg.map { it.t })
        assertTrue(TrackGeo.segment(track, 5_000, 5_060).isEmpty())
        assertEquals(1_050L, TrackGeo.at(track, 1_051)?.t)
        assertNull(TrackGeo.at(track, 9_999))
    }

    private fun trip(start: Long, points: List<GpsLines.Line.Point>) =
        Trips.Trip(Instant.ofEpochSecond(start), Instant.ofEpochSecond(points.last().t), 1_000.0, "A", "B", Trips.hardBrakes(points), points)

    @Test
    fun clipOnATripMarksItsHardBrakeElseItsMiddle() {
        val pts = (0..60).map { i -> p(1_000L + i * 2, 12.9 + i * 1e-4, 77.6, speed = if (i == 40) 0.0 else 40.0) }
        val t = trip(1_000, pts)
        // The brake starts at the fix before the stop (index 39, t = 1078).
        val withBrake = assertNotNull(TrackGeo.clipPlace(listOf(t), 1_060, 1_090))
        assertEquals(1_078L, withBrake.point.t)
        assertTrue(withBrake.segment.all { it.t in 1_060..1_090 })
        // An impact clip starts with the stop; the brake began one fix earlier and still counts.
        assertEquals(1_078L, assertNotNull(TrackGeo.clipPlace(listOf(t), 1_080, 1_110)).point.t)
        val plain = assertNotNull(TrackGeo.clipPlace(listOf(t), 1_000, 1_040))
        assertEquals(1_020L, plain.point.t)
        assertTrue(!plain.parked)
    }

    @Test
    fun clipAfterATripIsWhereTheCarParked() {
        val t = trip(1_000, (0..10).map { i -> p(1_000L + i * 2, 12.9 + i * 1e-4, 77.6) })
        val parked = assertNotNull(TrackGeo.clipPlace(listOf(t), 5_000, 5_030))
        assertTrue(parked.parked)
        assertEquals(t.points.last(), parked.point)
        assertTrue(parked.segment.isEmpty())
        assertNull(TrackGeo.clipPlace(listOf(t), 1_020 + TrackGeo.PARKED_MAX_S + 60, 1_020 + TrackGeo.PARKED_MAX_S + 90))
        assertNull(TrackGeo.clipPlace(emptyList(), 5_000, 5_030))
    }

    @Test
    fun simulatedTracksStayOnBengaluruRoadsWithoutJumps() {
        val data = FakeData(Instant.parse("2026-12-17T13:30:00Z"), ZoneId.of("Asia/Kolkata"))
        val trips = Trips.compute(data.gpsLogs.flatMap { GpsLines.points(it.second) }, data.places)
        assertEquals(data.trips.size, trips.size)
        val city = TrackGeo.Bounds(12.85, 77.50, 13.25, 77.80)
        for (t in trips) {
            assertTrue(t.points.all { city.contains(it.lat, it.lon) }, "${t.from} → ${t.to} leaves Bengaluru")
            // 2 s apart: at most ~140 km/h worth of movement between fixes.
            val longest = t.points.zipWithNext { a, b -> Trips.distanceM(a.lat, a.lon, b.lat, b.lon) }.max()
            assertTrue(longest < 80.0, "jump of $longest m")
            assertTrue(t.from in setOf("Home", "Office") && t.to in setOf("Home", "Office", "Airport"), "${t.from} → ${t.to}")
        }
        // Only the impact makes a hard brake; signals slow down gently.
        assertEquals(1, trips.sumOf { it.hardBrakes ?: 0 })
        val airport = trips.first { it.to == "Airport" }
        assertTrue(airport.distanceM in 25_000.0..45_000.0, "airport ${airport.distanceM}")
    }

    /** Metres from (lat, lon) to the segment a–b, on a local flat projection. */
    private fun toSegmentM(lat: Double, lon: Double, a: Pair<Double, Double>, b: Pair<Double, Double>): Double {
        val ky = 111_320.0
        val kx = 111_320.0 * cos(Math.toRadians(lat))
        val ax = (a.second - lon) * kx; val ay = (a.first - lat) * ky
        val bx = (b.second - lon) * kx; val by = (b.first - lat) * ky
        val dx = bx - ax; val dy = by - ay
        val len2 = dx * dx + dy * dy
        val f = if (len2 == 0.0) 0.0 else (-(ax * dx + ay * dy) / len2).coerceIn(0.0, 1.0)
        return Math.hypot(ax + f * dx, ay + f * dy)
    }

    @Test
    fun simulatedFixesFollowTheRoadGeometry() {
        val data = FakeData(Instant.parse("2026-12-17T13:30:00Z"), ZoneId.of("Asia/Kolkata"))
        val (home, office, airport) = Triple(data.places[0], data.places[1], data.places[2])
        for ((from, to) in listOf(office to home, home to office, home to airport)) {
            val road = data.road(from, to)
            assertTrue(road.size > 100, "${from.name} → ${to.name}: ${road.size} vertices, fixture not loaded?")
            assertTrue(Trips.distanceM(road.first().first, road.first().second, from.lat, from.lon) < 100)
            assertTrue(Trips.distanceM(road.last().first, road.last().second, to.lat, to.lon) < 100)
        }
        val trips = Trips.compute(data.gpsLogs.flatMap { GpsLines.points(it.second) }, data.places)
        for (t in trips) {
            val road = data.road(data.places.first { it.name == t.from }, data.places.first { it.name == t.to })
            val worst = t.points.maxOf { p -> road.zipWithNext { a, b -> toSegmentM(p.lat, p.lon, a, b) }.min() }
            // GPS noise is kept to about 3–5 m off the road's centre line.
            assertTrue(worst <= 5.0, "${t.from} → ${t.to}: a fix ${"%.1f".format(worst)} m off the road")
        }
    }

    @Test
    fun polylineDecodes() {
        // Google's documented example.
        val pts = FakeData.decodePolyline("_p~iF~ps|U_ulLnnqC_mqNvxq`@")
        assertEquals(listOf(38.5 to -120.2, 40.7 to -120.95, 43.252 to -126.453), pts)
    }
}
