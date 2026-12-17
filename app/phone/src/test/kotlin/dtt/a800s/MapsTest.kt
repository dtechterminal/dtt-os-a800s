package dtt.a800s

import androidx.compose.ui.graphics.Color
import dtt.a800s.ui.map.MapBase
import dtt.a800s.ui.map.MapBases
import dtt.a800s.ui.theme.Accents
import dtt.a800s.ui.theme.IndigoDark
import org.testng.annotations.Test
import java.io.File
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class MapsTest {
    @Test
    fun tilesOffOrOfflineMeansNoTiles() {
        for (vf in listOf(false, true)) for (rf in listOf(false, true)) {
            assertEquals(MapBase.PLAIN, MapBases.choose(tilesAllowed = false, online = true, vectorFailed = vf, rasterFailed = rf))
            assertEquals(MapBase.PLAIN, MapBases.choose(tilesAllowed = true, online = false, vectorFailed = vf, rasterFailed = rf))
        }
    }

    @Test
    fun vectorFirstThenRasterThenPlain() {
        assertEquals(MapBase.VECTOR, MapBases.choose(tilesAllowed = true, online = true, vectorFailed = false, rasterFailed = false))
        assertEquals(MapBase.RASTER, MapBases.choose(tilesAllowed = true, online = true, vectorFailed = true, rasterFailed = false))
        assertEquals(MapBase.PLAIN, MapBases.choose(tilesAllowed = true, online = true, vectorFailed = true, rasterFailed = true))
    }

    @Test
    fun vectorFailsOnStyleErrorMissingTileJsonOrOnlyTileErrors() {
        assertTrue(MapBases.vectorFailed(styleError = true, tileJsonLoaded = true, msSinceStyle = 0, tileErrors = 0, tilesLoaded = 5))
        assertFalse(MapBases.vectorFailed(false, tileJsonLoaded = false, msSinceStyle = MapBases.TILEJSON_TIMEOUT_MS - 1, tileErrors = 0, tilesLoaded = 0))
        assertTrue(MapBases.vectorFailed(false, tileJsonLoaded = false, msSinceStyle = MapBases.TILEJSON_TIMEOUT_MS, tileErrors = 0, tilesLoaded = 0))
        assertTrue(MapBases.vectorFailed(false, tileJsonLoaded = true, msSinceStyle = 1_000, tileErrors = MapBases.TILE_ERRORS_TO_FAIL, tilesLoaded = 0))
        // Some tiles failing while others load is a flaky network, not a broken source.
        assertFalse(MapBases.vectorFailed(false, tileJsonLoaded = true, msSinceStyle = 60_000, tileErrors = 50, tilesLoaded = 3))
    }

    @Test
    fun attributionIsCompactAndNotRepeated() {
        val tileJson = "<a href=\"https://www.openstreetmap.org/copyright\">© OpenStreetMap</a>"
        assertEquals("© OpenStreetMap", MapBases.attribution(MapBase.VECTOR, tileJson))
        assertEquals("© OpenStreetMap", MapBases.attribution(MapBase.VECTOR, null))
        assertEquals("© OpenStreetMap · Shortbread", MapBases.attribution(MapBase.VECTOR, "&copy; OpenStreetMap | Shortbread"))
        assertEquals("© OpenStreetMap", MapBases.attribution(MapBase.RASTER, "<a href=\"x\">&copy; OpenStreetMap</a>"))
        assertNull(MapBases.attribution(MapBase.PLAIN, tileJson))
    }

    @Test
    fun greyWallpaperGetsIndigoAccentsButKeepsItsNeutrals() {
        val grey = IndigoDark.copy(
            primary = Color(0xFFC6C6C6), primaryContainer = Color(0xFF474747),
            surface = Color(0xFF131313), onSurface = Color(0xFFE2E2E2), secondaryContainer = Color(0xFF474747),
        )
        assertTrue(Accents.flat(grey))
        val fixed = Accents.ensure(grey, IndigoDark)
        assertEquals(IndigoDark.primary, fixed.primary)
        assertEquals(IndigoDark.secondaryContainer, fixed.secondaryContainer)
        assertEquals(grey.surface, fixed.surface)
        assertEquals(grey.onSurface, fixed.onSurface)
        // A colourful wallpaper's scheme is left alone.
        val teal = grey.copy(primary = Color(0xFF80D5D0), primaryContainer = Color(0xFF00504D))
        assertFalse(Accents.flat(teal))
        assertEquals(teal, Accents.ensure(teal, IndigoDark))
    }

    /**
     * Map tiles must use the phone's default network, never the camera's app-only Wi-Fi. That holds
     * as long as nothing binds the whole process to a network (dtt-core binds only its own sockets).
     */
    @Test
    fun nothingBindsTheProcessToANetwork() {
        val roots = listOf(File("src/main"), File("../core-bridge/src/main"), File("../camera/src/main"))
        assertTrue(roots.first().isDirectory, "run from the phone module: ${File(".").absolutePath}")
        val offenders = roots.flatMap { r -> r.walkTopDown().filter { it.isFile && (it.extension == "kt" || it.extension == "java") }.toList() }
            .filter { f -> PROCESS_BINDING.containsMatchIn(f.readText()) }
        assertEquals(emptyList(), offenders.map { it.path })
    }

    private companion object {
        /** A call (not a mention in a comment) of either process-wide binding API. */
        val PROCESS_BINDING = Regex("""\b(bindProcessToNetwork|setProcessDefaultNetwork)\s*\(""")
    }
}
