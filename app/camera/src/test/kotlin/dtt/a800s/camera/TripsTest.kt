package dtt.a800s.camera

import dtt.a800s.camera.fake.FakeData
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.Trips
import org.testng.annotations.Test
import java.time.Instant
import java.time.ZoneId
import kotlin.test.assertEquals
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
        assertTrue(latest.hardBrakes >= 1)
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
}
