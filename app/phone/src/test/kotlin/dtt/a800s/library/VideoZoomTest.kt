package dtt.a800s.library

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import dtt.a800s.ui.library.VideoZoom
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** Zooming into a playing video. */
class VideoZoomTest {
    private fun zoom(box: Size = Size(1600f, 900f)) = VideoZoom().apply { resize(box, 16f / 9f) }

    @Test
    fun whatIsUnderTheFingersStaysThere() {
        val z = zoom()
        val at = Offset(1200f, 300f)
        z.change(at, Offset.Zero, 2f)
        assertEquals(2f, z.scale)
        // The picture's point drawn at [at]: the same as before zooming.
        val middle = Offset(800f, 450f)
        assertEquals(at, middle + (at - middle) * z.scale + z.offset)
    }

    @Test
    fun aPinchSaysOnceThatItReachedALimit() {
        val z = zoom()
        val at = Offset(800f, 450f)
        fun reached(vararg by: Float) = by.map { z.change(at, Offset.Zero, it) }
        assertEquals(listOf(false, false), reached(0.9f, 1.01f), "it was whole already")
        assertEquals(listOf(false, true, false), reached(2f, 0.4f, 0.9f))
        assertEquals(listOf(false, true, false, false, false), reached(4f, 3f, 1.1f, 0.99f, 1.1f), "trembling at the closest zoom")
        assertEquals(listOf(false, true), reached(0.5f, 3f))
        z.toggle(at)
        assertEquals(listOf(false), reached(0.9f), "the double tap was felt by itself")
    }

    @Test
    fun theEdgesStayAtTheEdgesAndTheZoomHasLimits() {
        val z = zoom()
        z.change(Offset(800f, 450f), Offset(300f, 0f), 1f)
        assertEquals(0f, z.offset.getDistance(), "the whole picture does not move")
        z.change(Offset(800f, 450f), Offset(9_000f, -9_000f), 2f)
        assertEquals(Offset(800f, -450f), z.offset, "no gap at the edges")
        z.change(Offset(800f, 450f), Offset.Zero, 100f)
        assertEquals(VideoZoom.MAX, z.scale)
        z.change(Offset(800f, 450f), Offset.Zero, 0.01f)
        assertEquals(1f, z.scale)
        assertEquals(0f, z.offset.getDistance())
    }

    @Test
    fun aWideScreenIsFilledBeforeThePictureMovesSideways() {
        val z = zoom(Size(2000f, 900f)) // the picture is 1600 wide
        z.change(Offset(1000f, 450f), Offset(500f, 0f), 1.2f)
        assertEquals(0f, z.offset.x, "1920 of 2000: still in the middle")
        z.change(Offset(1000f, 450f), Offset(500f, 0f), 2f)
        assertTrue(z.offset.x > 0f)
    }

    @Test
    fun aDoubleTapGoesInAndOutAndFullScreenStartsWhole() {
        val z = zoom()
        z.toggle(Offset(100f, 100f))
        assertEquals(VideoZoom.DOUBLE_TAP, z.scale)
        z.toggle(Offset(900f, 100f))
        assertFalse(z.zoomed)
        z.toggle(Offset(100f, 100f))
        z.resize(Size(1600f, 900f), 16f / 9f)
        assertTrue(z.zoomed, "the same size changes nothing")
        z.resize(Size(2316f, 1080f), 16f / 9f)
        assertFalse(z.zoomed)
    }
}
