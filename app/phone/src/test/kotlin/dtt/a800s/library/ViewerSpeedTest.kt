package dtt.a800s.library

import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.ui.library.ViewerUi
import org.testng.annotations.Test
import kotlin.math.roundToInt
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** The speed shown while a clip plays: the GPS log's at the moment played, or none. */
class ViewerSpeedTest {
    private fun fix(t: Long, speed: Double?) = GpsLines.Line.Point(t, 1.0, 2.0, speed, null, emptyList(), null)
    private val track = listOf(fix(1_000, 30.0), fix(1_001, 32.0), fix(1_010, null))
    private fun ui(parked: Boolean = false) = ViewerUi(startS = 1_000, place = TrackGeo.ClipPlace(null, track, track[0], parked))

    @Test
    fun theSpeedIsTheOneOfTheMomentPlayed() {
        assertEquals(30.0, ui().speedAt(0))
        assertEquals(31.0, ui().speedAt(500), "between two fixes")
        assertEquals(32.0, ui().speedAt(1_000))
        assertEquals(32.0, ui().speedAt(3_000), "two seconds without a fix")
    }

    @Test
    fun theSpeedKeepsMovingBetweenTheFixes() {
        val ui = ViewerUi(startS = 1_000, place = TrackGeo.ClipPlace(null, listOf(fix(1_000, 40.0), fix(1_001, 50.0)), fix(1_000, 40.0), false))
        assertEquals(listOf(40, 42, 44, 46, 48, 50), (0L..1_000L step 200).map { ui.speedAt(it)!!.roundToInt() })
    }

    @Test
    fun overAHoleInTheLogTheNearestFixCounts() {
        val ui = ViewerUi(startS = 1_000, place = TrackGeo.ClipPlace(null, listOf(fix(1_000, 40.0), fix(1_008, 80.0)), fix(1_000, 40.0), false))
        assertEquals(40.0, ui.speedAt(2_000))
        assertNull(ui.speedAt(4_000), "nothing is known of the middle")
        assertEquals(80.0, ui.speedAt(6_500))
    }

    @Test
    fun withoutAFixNearByThereIsNoSpeed() {
        assertNull(ui().speedAt(5_000))
        assertNull(ui().speedAt(10_000), "a fix without a speed")
        assertNull(ui(parked = true).speedAt(0))
        assertNull(ViewerUi(startS = 1_000).speedAt(0))
        assertNull(ViewerUi(place = ui().place).speedAt(0))
    }

    @Test
    fun theDotGoesAlongTheFixes() {
        fun at(t: Long, lat: Double) = GpsLines.Line.Point(t, lat, 2 * lat, null, null, emptyList(), null)
        val way = listOf(at(1_002, 1.0), at(1_004, 3.0), at(1_020, 5.0))
        val ui = ViewerUi(startS = 1_000, place = TrackGeo.ClipPlace(null, way, way[0], parked = false))
        assertEquals(1.0 to 2.0, ui.placeAt(0), "before the first fix")
        assertEquals(1.5 to 3.0, ui.placeAt(2_500), "between two")
        assertEquals(3.0 to 6.0, ui.placeAt(10_000), "where it was before the hole")
        assertEquals(5.0 to 10.0, ui.placeAt(60_000), "after the last")
        assertNull(ui.copy(place = ui.place!!.copy(parked = true)).placeAt(0))
        assertNull(ViewerUi(startS = 1_000).placeAt(0))
    }
}
