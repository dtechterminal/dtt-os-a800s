package dtt.a800s.library

import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.TrackGeo
import dtt.a800s.ui.library.ViewerUi
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** The speed drawn over the preview copy: the GPS log's at the second played, or none. */
class ViewerSpeedTest {
    private fun fix(t: Long, speed: Double?) = GpsLines.Line.Point(t, 1.0, 2.0, speed, null, emptyList(), null)
    private val track = listOf(fix(1_000, 30.0), fix(1_001, 32.0), fix(1_010, null))
    private fun ui(parked: Boolean = false) = ViewerUi(startS = 1_000, place = TrackGeo.ClipPlace(null, track, track[0], parked))

    @Test
    fun theSpeedIsTheOneOfTheSecondPlayed() {
        assertEquals(30.0, ui().speedAt(999))
        assertEquals(32.0, ui().speedAt(1_000))
        assertEquals(32.0, ui().speedAt(3_000), "two seconds without a fix")
    }

    @Test
    fun withoutAFixNearByThereIsNoSpeed() {
        assertNull(ui().speedAt(5_000))
        assertNull(ui().speedAt(10_000), "a fix without a speed")
        assertNull(ui(parked = true).speedAt(0))
        assertNull(ViewerUi(startS = 1_000).speedAt(0))
        assertNull(ViewerUi(place = ui().place).speedAt(0))
    }
}
