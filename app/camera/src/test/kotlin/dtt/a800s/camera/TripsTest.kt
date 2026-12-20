package dtt.a800s.camera

import dtt.a800s.camera.fake.FakeData
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.Trips
import org.testng.annotations.Test
import java.time.Instant
import java.time.ZoneId
import kotlin.random.Random
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class TripsTest {
    private val data = FakeData(Instant.parse("2026-12-17T13:30:00Z"), ZoneId.of("Asia/Kolkata"))

    @Test
    fun fakeLogsBecomeTrips() {
        val points = data.gpsLogs.flatMap { GpsLines.points(it.second) }
        val trips = Trips.compute(points, data.places)
        assertEquals(data.trips.size, trips.size)
        val latest = trips.first()
        assertEquals("Office", latest.from)
        assertEquals("Home", latest.to)
        assertTrue(latest.distanceM in 4_000.0..30_000.0, "distance ${latest.distanceM}")
        assertEquals(41L * 60, latest.durationS)
        // The impact at minute 39 is a hard stop.
        assertTrue((latest.hardBrakes ?: 0) >= 1)
    }

    @Test
    fun withoutSpeedsHardBrakesAreUnknownNotZero() {
        fun p(t: Long, lat: Double, s: Double?) = GpsLines.Line.Point(t, lat, 77.0, s, 0.0, emptyList(), null)
        val unknown = Trips.compute((0L..100).map { p(it, 12.0 + it * 0.0001, null) })
        assertEquals(1, unknown.size)
        assertEquals(null, unknown.single().hardBrakes)
        assertTrue(unknown.single().brakePoints.isEmpty())
        val known = Trips.compute((0L..100).map { p(1_000 + it, 12.1 + it * 0.0001, 40.0) })
        assertEquals(0, known.single().hardBrakes)
        assertEquals(0, Trips.summary(known).hardBrakes)
        assertEquals(null, Trips.summary(known + unknown).hardBrakes)
    }

    @Test
    fun gapSplitsTrips() {
        fun p(t: Long, lat: Double) = GpsLines.Line.Point(t, lat, 77.0, 40.0, 0.0, emptyList(), null)
        val a = (0L..100).map { p(it, 12.0 + it * 0.0001) }
        val b = (1_000L..1_100).map { p(it, 12.1 + (it - 1000) * 0.0001) }
        assertEquals(2, Trips.compute(a + b).size)
    }

    @Test
    fun hardBrakeNeedsADropWithinTwoSeconds() {
        fun p(t: Long, s: Double) = GpsLines.Line.Point(t, 12.0, 77.0, s, 0.0, emptyList(), null)
        assertEquals(1, Trips.hardBrakes(listOf(p(0, 50.0), p(1, 30.0), p(2, 25.0))))
        assertEquals(0, Trips.hardBrakes(listOf(p(0, 50.0), p(5, 30.0))))
    }

    // ---- A50: plausibility (synthetic tracks; 1 m north is 1/111,195° of latitude) ----

    private val mPerDegLat = 111_195.0

    /** A fix [northM] metres north and [eastM] east of 12.97 N, 77.59 E. */
    private fun at(t: Long, northM: Double, eastM: Double = 0.0, kmh: Double? = 0.0) =
        GpsLines.Line.Point(t, 12.97 + northM / mPerDegLat, 77.59 + eastM / (mPerDegLat * kotlin.math.cos(Math.toRadians(12.97))), kmh, 0.0, emptyList(), null)

    /** [s] seconds driving north at [kmh] from [fromM], one fix a second, speed column filled in. */
    private fun drive(t0: Long, s: Int, kmh: Double, fromM: Double = 0.0, column: Boolean = true) =
        (0..s).map { at(t0 + it, fromM + it * kmh / 3.6, kmh = if (column) kmh else null) }

    @Test
    fun benchDriftIsNotATrip() {
        // As run 3's bench minute: valid fixes jumping 0.5–0.9 km a second, speed column 0, between
        // stretches of a parked camera wandering a few metres.
        val rnd = Random(50)
        val parked = (0L..120).map { at(it, rnd.nextDouble(-5.0, 5.0), rnd.nextDouble(-5.0, 5.0)) }
        var north = 0.0
        val drift = (121L..180).map { north += rnd.nextDouble(500.0, 900.0); at(it, north) }
        val back = (181L..300).map { at(it, rnd.nextDouble(-5.0, 5.0), rnd.nextDouble(-5.0, 5.0)) }
        val track = parked + drift + back
        assertTrue(track.zipWithNext { a, b -> Trips.distanceM(a.lat, a.lon, b.lat, b.lon) }.sum() > 30_000, "the raw sum is tens of km")
        assertEquals(emptyList(), Trips.compute(track))
    }

    @Test
    fun singleJumpsAreDroppedFromARealDrive() {
        val track = drive(0, 600, 60.0).toMutableList()
        // Three fixes thrown 2 km sideways, speed column still 60.
        for (i in listOf(100, 250, 400)) track[i] = at(track[i].t, i * 60 / 3.6, eastM = 2_000.0, kmh = 60.0)
        val trip = Trips.compute(track).single()
        assertEquals(10_000.0, trip.distanceM, 150.0)
        assertEquals(600L, trip.durationS)
        assertEquals(598, trip.points.size, "the three jumps are not on the map")
    }

    @Test
    fun aParkedCarsWanderAddsNothing() {
        val rnd = Random(7)
        val parked = (0L..1800).map { at(it, rnd.nextDouble(-8.0, 8.0), rnd.nextDouble(-8.0, 8.0), kmh = rnd.nextDouble(0.0, 2.0)) }
        assertEquals(emptyList(), Trips.compute(parked), "30 min of 8 m wander is not a trip")
        val trip = Trips.compute(parked + drive(1801, 300, 50.0)).single()
        assertEquals(50 / 3.6 * 300, trip.distanceM, 60.0)
    }

    @Test
    fun aBadFixBeforeTheDriveIsLeftOut() {
        // The first fix is 5 km off; the drive that follows agrees with itself, so the trip starts there.
        val track = listOf(at(0, -5_000.0, kmh = 0.0)) + drive(1, 300, 72.0)
        val trip = Trips.compute(track).single()
        assertEquals(72 / 3.6 * 300, trip.distanceM, 30.0)
        assertEquals(Instant.ofEpochSecond(1), trip.start)
    }

    @Test
    fun fastDrivingIsKeptAndTheSpeedRuleNeedsNoColumn() {
        assertEquals(250 / 3.6 * 120, Trips.compute(drive(0, 120, 250.0)).single().distanceM, 30.0)
        // Without a speed column only the 300 km/h rule applies.
        val noColumn = drive(0, 300, 90.0, column = false).toMutableList()
        noColumn[150] = at(150, 150 * 25.0 + 1_000.0, kmh = null) // 1 km ahead in 1 s
        assertEquals(90 / 3.6 * 300, Trips.compute(noColumn).single().distanceM, 30.0)
        assertTrue(Trips.plausible(at(0, 0.0, kmh = null), at(1, 80.0, kmh = null)), "288 km/h")
        assertFalse(Trips.plausible(at(0, 0.0, kmh = null), at(1, 90.0, kmh = null)), "324 km/h")
        assertFalse(Trips.plausible(at(0, 0.0, kmh = 0.0), at(1, 60.0, kmh = 0.0)), "216 km/h while the receiver says stopped")
        assertFalse(Trips.plausible(at(5, 0.0), at(5, 1.0)), "the same second twice")
    }
}
