package dtt.a800s.camera

import dtt.a800s.camera.logic.PhotoCrop
import dtt.a800s.camera.logic.StartPictureFile
import dtt.a800s.camera.logic.StartPictureFile.HEIGHT
import dtt.a800s.camera.logic.StartPictureFile.WIDTH
import kotlin.math.abs
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class StartPictureFileTest {
    private fun picture(of: (Int, Int) -> Int) = IntArray(WIDTH * HEIGHT) { of(it % WIDTH, it / WIDTH) }

    @Test
    fun theContractsTestPicture() {
        // docs/CONTRACTS.md "Start picture": the camera's sides test the same checksum.
        val rgb = picture { x, y -> (x / 56 * 17 shl 16) or (y / 32 * 17 shl 8) or ((x + y) % 16 * 17) }
        val file = StartPictureFile.encode(rgb)
        assertEquals(688_148, file.size)
        assertEquals("085a965d", StartPictureFile.id(file))
        // Colours the camera has pass through the dithering unchanged.
        assertContentEquals(IntArray(rgb.size) { rgb[it] or (0xff shl 24) }, assertNotNull(StartPictureFile.decode(file)))
    }

    @Test
    fun ditheringKeepsTheBrightness() {
        val grey = 100
        val out = assertNotNull(StartPictureFile.decode(StartPictureFile.encode(picture { _, _ -> grey shl 16 or (grey shl 8) or grey })))
        val mean = out.sumOf { (it and 0xff).toLong() }.toDouble() / out.size
        assertTrue(abs(mean - grey) < 0.5, "$mean")
        assertTrue(out.map { it and 0xff }.toSet().size <= 3)
    }

    @Test
    fun aDamagedFileIsNoPicture() {
        val good = StartPictureFile.encode(picture { x, _ -> x and 0xff })
        for (at in listOf(0, 8, 13, 17, good.lastIndex)) assertNull(StartPictureFile.id(good.copyOf().also { it[at] = (it[at] + 1).toByte() }), "byte $at")
        assertNull(StartPictureFile.decode(good.copyOf(good.size - 1)))
    }

    @Test
    fun theCropStaysInsideThePhoto() {
        val tall = PhotoCrop(3000, 4000)
        assertEquals(3000f, tall.w)
        assertEquals(StartPictureFile.ASPECT, tall.w / tall.h)
        val far = tall.moved(10_000f, 10_000f, 1f, 1000f)
        assertTrue(far.left >= 0 && abs(far.top) < 0.01f, "$far")
        val other = tall.moved(-10_000f, -10_000f, 3f, 1000f)
        assertEquals(1000f, other.w)
        assertTrue(abs(other.left + other.w - 3000f) < 0.01f && abs(other.top + other.h - 4000f) < 0.01f, "$other")
        // Zooming out again never leaves a gap.
        val out = other.moved(0f, 0f, 0.01f, 1000f)
        assertTrue(out.zoom == 1f && out.left >= 0 && out.top + out.h <= 4000.01f, "$out")
        val wide = PhotoCrop(4000, 1000)
        assertTrue(wide.h <= 1000.01f && wide.w < 4000)
    }
}
