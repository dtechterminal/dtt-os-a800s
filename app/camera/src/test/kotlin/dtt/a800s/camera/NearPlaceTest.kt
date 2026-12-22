package dtt.a800s.camera

import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.NearPlace
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.camera.logic.Trips
import org.testng.annotations.Test
import java.time.Instant
import kotlin.math.abs
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Clips near a place: a made-up drive due east along 10° N, a fix a second, 0.0001° (about 11 m) apart. */
class NearPlaceTest {
    private fun drive(startS: Long, fixes: Int, fromLon: Double = 20.0): Trips.Trip {
        val pts = List(fixes) { GpsLines.Line.Point(startS + it, 10.0, fromLon + it * 0.0001, 40.0, 90.0, emptyList(), null) }
        return Trips.Trip(Instant.ofEpochSecond(startS), Instant.ofEpochSecond(startS + fixes - 1), fixes * 11.0, "A", "B", 0, pts)
    }

    private val trip = drive(1_000, 601)

    /** Where the car was 300 s into the drive. */
    private val lon = 20.03

    @Test
    fun theClipThatPassedThePlaceIsNearAndItsNeighboursAreNot() {
        val near = NearPlace(listOf(trip.points), 10.0, lon, 100.0, 1_600)
        assertTrue(near.has(1_270, 1_330, false))
        assertFalse(near.has(1_200, 1_260, false), "over 400 m before it")
        assertFalse(near.has(1_340, 1_400, false), "over 400 m past it")
    }

    @Test
    fun aWiderCircleTakesMoreClips() {
        assertTrue(NearPlace(listOf(trip.points), 10.0, lon, 500.0, 1_600).has(1_200, 1_260, false))
        assertFalse(NearPlace(listOf(trip.points), 10.01, lon, 1_000.0, 1_600).has(1_270, 1_330, false), "a parallel road 1.1 km away")
        assertTrue(NearPlace(listOf(trip.points), 10.0089, lon, 1_000.0, 1_600).has(1_270, 1_330, false), "the road just inside the circle")
    }

    @Test
    fun aParkedClipIsWhereTheDriveEnded() {
        val end = trip.points.last()
        val near = NearPlace(listOf(trip.points), end.lat, end.lon, 100.0, 1_600)
        assertTrue(near.has(5_000, 5_030, parked = true))
        assertFalse(near.has(5_000, 5_030, parked = false), "the logs end before it: the car may have driven on")
        assertTrue(NearPlace(listOf(trip.points), end.lat, end.lon, 100.0, 9_000).has(5_000, 5_030, false), "the logs go on, and no drive came between")
        assertFalse(near.has(1_600 + TrackGeo.PARKED_MAX_S + 1, 1_700 + TrackGeo.PARKED_MAX_S, true), "more than a day later")
        assertFalse(NearPlace(listOf(trip.points), 10.0, 20.0, 100.0, 1_600).has(5_000, 5_030, true), "not where the drive began")
    }

    @Test
    fun aLaterDriveMovesTheParkingPlace() {
        val away = drive(3_000, 300, fromLon = 20.06)
        val end = trip.points.last()
        val near = NearPlace(listOf(trip.points, away.points), end.lat, end.lon, 100.0, 9_000)
        assertTrue(near.has(2_000, 2_060, false), "between the drives")
        assertFalse(near.has(5_000, 5_060, false), "after the second one")
    }

    @Test
    fun clipsTheLogsDoNotKnowAreLeftOut() {
        val near = NearPlace(listOf(trip.points), 10.0, lon, 1_000.0, 1_600)
        assertFalse(near.has(100, 160, true), "before the first drive")
        assertFalse(NearPlace(emptyList(), 10.0, lon, 1_000.0, null).has(1_270, 1_330, true))
    }

    @Test
    fun aCarThatStoodStillHasAPlaceToo() {
        // Two hours on one spot, no drive: the fixes themselves say where the clip was recorded.
        val still = List(7_200) { GpsLines.Line.Point(1_000L + it, 10.5, 20.5, 0.0, 0.0, emptyList(), null) }
        val runs = Trips.runs(still)
        assertEquals(emptyList(), Trips.compute(runs))
        assertTrue(NearPlace(runs, 10.5, 20.5, 100.0, 8_199).has(3_000, 3_060, false))
        assertFalse(NearPlace(runs, 10.52, 20.5, 100.0, 8_199).has(3_000, 3_060, false))
        val place = assertNotNull(TrackGeo.clipPlace(emptyList(), 3_000, 3_060, runs))
        assertTrue(place.parked)
        assertEquals(10.5, place.point.lat)
        assertEquals(1, NearPlace.stops(runs + runs, emptyList()).size, "one mark for a place, however often the car stood there")
        assertEquals(emptyList(), NearPlace.stops(listOf(trip.points), listOf(trip)), "a drive is a line, not a stop")
    }

    @Test
    fun aTapBesideTheRoadGoesToTheRoad() {
        val at = assertNotNull(NearPlace.snap(listOf(trip.points), 10.0004, lon, 60.0))
        assertEquals(10.0, at.first)
        assertTrue(abs(at.second - lon) < 0.0001)
        assertNull(NearPlace.snap(listOf(trip.points), 10.004, lon, 60.0), "440 m off is another place")
    }

    @Test
    fun theRingIsTheRadiusAwayAllAround() {
        val ring = TrackGeo.ring(60.0, 5.0, 500.0)
        assertEquals(ring.first(), ring.last())
        for ((la, lo) in ring) assertEquals(500.0, Trips.distanceM(60.0, 5.0, la, lo), 3.0)
    }
}
