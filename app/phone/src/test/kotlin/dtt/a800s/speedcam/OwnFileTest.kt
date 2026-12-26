package dtt.a800s.speedcam

import dtt.a800s.camera.fake.FakeSpeedcams
import dtt.a800s.ui.settings.CountriesText
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.nio.file.Files
import java.util.Locale
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The owner's own `SpeedCam.txt`: what is read from it, and the list made with it. All rows are made up. */
@OptIn(ExperimentalCoroutinesApi::class)
class OwnFileTest {
    private fun read(text: String, max: Int = 50_000) = SpeedCamTxt.read(text.toByteArray(charset("windows-1251")).inputStream(), max)

    /**
     * [n] places on roads to the north, a camera on each side: the one for northbound traffic on
     * the east side. [turned]: DIRECTION points against the traffic, as in the Russian files.
     */
    private fun pairs(n: Int, turned: Boolean, lat0: Double = 55.0, type: Int = 1) = (0 until n).joinToString("\n") { i ->
        val lat = lat0 + i * 0.01
        val (north, south) = if (turned) 180 to 0 else 0 to 180
        "37.00020,$lat,$type,60,1,$north\n37.00000,$lat,$type,60,1,$south"
    }

    /** The course of the traffic the east side's cameras watch. */
    private fun SpeedCamTxt.Parsed.east() = cameras.filter { it.lon == 37.0002 }.map { it.bearingDeg }.toSet()

    @Test
    fun theFileTellsWhichWayItsDirectionsPoint() {
        for (turned in listOf(false, true)) {
            val p = read(pairs(10, turned))
            assertEquals(if (turned) SpeedCamTxt.Facing.AGAINST else SpeedCamTxt.Facing.TRAFFIC, p.facing)
            assertEquals(setOf<Double?>(0.0), p.east(), "northbound, whatever the file calls it")
            assertTrue(p.cameras.none { it.bidirectional })
        }
    }

    @Test
    fun aFileThatDoesNotTellWarnsBothWays() {
        val few = read(pairs(9, turned = true))
        assertEquals(SpeedCamTxt.Facing.UNKNOWN, few.facing)
        assertTrue(few.cameras.all { it.bidirectional && it.bearingDeg != null }, "the line of the road is still known")
        // Half one way and half the other; and England, where traffic keeps left.
        assertEquals(SpeedCamTxt.Facing.UNKNOWN, read(pairs(10, true) + "\n" + pairs(10, false, lat0 = 57.0)).facing)
        assertEquals(SpeedCamTxt.Facing.UNKNOWN, read(pairs(20, true, lat0 = 52.0).replace("37.0", "-1.0")).facing)
    }

    @Test
    fun columnsNumbersAndKinds() {
        val p = read(
            """
            IDX,X,Y,TYPE,SPEED,DirType,Direction // Сгенерировано
            0,47.768347,41.461119,1,90,0,112
            1,48.0,42.0,3,5,2,90
            2,48.1,42.0,4,70,1,90
            3,48.2,42.0,5,65,1,90
            4,48.3,42.0,1,160,1,90
            5,48.4,42.0,101,15,1,90
            6,48.5,42.0,206,0,1,90
            7,48.6,42.0,192,60,1,90
            8,0,0,1,60,1,90
            9,48.7,4
            """.trimIndent().replace("\n", "\r\n"),
        )
        assertEquals(4, p.skipped, "a sign, a police post, no position, a row cut short")
        assertEquals(
            listOf("speed_fixed" to 90, "red_light" to null, "average_speed" to 70, "mobile" to null, "speed_fixed" to null, "speed_fixed" to 60),
            p.cameras.map { it.type to it.limitKmh }, "fillers are not limits",
        )
        assertEquals(Speedcam("f0", 41.461119, 47.768347, "speed_fixed", 90, null, true, "osm"), p.cameras[0])
        assertEquals(90.0 to true, p.cameras[1].let { it.bearingDeg to it.bidirectional })
    }

    @Test
    fun withoutTheFirstLineAndInAZip() {
        val rows = "37.5,55.7,1,60,0,0\n37.6,55.7,1,80,0,0\n"
        val want = listOf(37.5 to 60, 37.6 to 80)
        assertEquals(want, read(rows).cameras.map { it.lon to it.limitKmh })
        assertEquals(want, read("7,37.5,55.7,1,60,0,0\n8,37.6,55.7,1,80,0,0").cameras.map { it.lon to it.limitKmh })
        assertEquals(want, SpeedCamTxt.read(("\uFEFFX;Y;TYPE;SPEED\n" + rows.replace(',', ';')).toByteArray().inputStream()).cameras.map { it.lon to it.limitKmh })
        val zip = ByteArrayOutputStream()
        ZipOutputStream(zip).use { z ->
            z.putNextEntry(ZipEntry("readme.html")); z.write("<html>".toByteArray())
            z.putNextEntry(ZipEntry("Rus/SpeedCam.TXT")); z.write(rows.toByteArray())
        }
        assertEquals(want, SpeedCamTxt.read(zip.toByteArray().inputStream()).cameras.map { it.lon to it.limitKmh })
    }

    @Test
    fun rowsOfOneCameraAreOne() {
        val p = read("37.5,55.7,1,90,1,10\n37.5001,55.7,1,70,1,12\n37.5,55.7,1,160,1,10\n37.5,55.7,1,90,1,190\n37.5,55.7,3,5,1,10")
        assertEquals(listOf("speed_fixed" to 70, "speed_fixed" to 90, "red_light" to null), p.cameras.map { it.type to it.limitKmh }, "the lower limit; the other way and the light stay")
    }

    @Test
    fun oppositeCamerasShareAPlaceOnlyWhenThereAreTooMany() {
        val text = pairs(10, turned = true) + "\n38.0,55.0,1,60,1,0\n38.0002,55.0,1,40,1,180"
        assertEquals(22, read(text, max = 22).cameras.size)
        val p = read(text, max = 21)
        assertEquals(12, p.cameras.size, "ten pairs, and two with different limits that stay apart")
        val one = p.cameras.first()
        assertEquals(listOf(37.0001, 180.0, true), listOf(one.lon, one.bearingDeg?.let { if (it == 0.0) 180.0 else it }, one.bidirectional))
    }

    @Test
    fun whatIsNotACameraList() {
        for (t in listOf("", "<html><body>404</body></html>", "X,Y,TYPE,SPEED,DIRTYPE,DIRECTION\n", "37.5,55.7,102,40,1,0")) {
            assertFailsWith<SpeedCamTxt.NotAList> { read(t) }
        }
    }

    private inner class Rig(scope: TestScope) {
        val server = FakeNetbusServer().apply { serve() }
        val dir = Files.createTempDirectory("own").toFile()
        private val base = "https://lists.example/"
        private val io = StandardTestDispatcher(scope.testScheduler)
        private val scope = scope
        fun made(name: String) = javaClass.getResource("/speedcams/$name")!!.readText()
        fun world(region: String?) = WorldSpeedcams(
            NetbusRefresher(server, SpeedcamStore(dir), { NOW }, io), CountryLists(server, dir.resolve("countries"), base, { NOW }, io),
            dir.resolve("world"), { region }, scope, { NOW }, io,
        ).also {
            server.put(base + "index.json", made("index.json"))
            server.put(base + "LU.json", made("LU.json"))
        }
    }

    private fun WorldSpeedcams.text() = CountriesText.ui(chosen(), record.value, lists.state.value, false, NOW, locale = Locale.UK, own = own.state.value)

    @Test
    fun theFileJoinsTheCountries() = runTest {
        val rig = Rig(this)
        val w = rig.world("LU")
        w.refresh(Trigger.SCHEDULED)
        assertEquals(11, w.current.value!!.count)
        // The first is where Luxembourg's n1 is; the second is far away.
        val file = "6.1001,49.602,1,50,0,0\n37.5,55.7,1,60,0,0\n37.5,55.8,102,60,0,0"
        assertTrue(w.importFile("SpeedCam.txt") { file.byteInputStream() })
        assertEquals(12, w.current.value!!.count, "eleven, one of them replaced, and one more")
        val list = FakeSpeedcams.read(w.document()!!).getOrThrow()
        assertEquals(w.current.value!!.version, list.version)
        assertEquals(listOf("SpeedCam.txt", "OpenStreetMap"), list.sources.map { it.name })
        assertEquals(
            "SpeedCam.txt: 2 cameras, 20 Dec 2025\n1 other line left out, such as signs and speed bumps", w.text().file.sub,
        )
        assertNull(w.text().partial)
        assertEquals(w.current.value, rig.world("LU").current.value, "the same after a restart")

        assertFalse(w.importFile("photo.jpg") { "no".byteInputStream() })
        assertTrue(w.text().file.error!!.startsWith("No speed cameras found"))
        assertFalse(w.importFile("gone.txt") { throw IOException("gone") })
        assertEquals("Couldn't read that file.", w.text().file.error)
        assertEquals(12, w.current.value!!.count, "a refused file changes nothing")

        w.removeFile()
        assertEquals(11, w.current.value!!.count)
        assertFalse(w.text().file.have)
    }

    @Test
    fun theFileAlone() = runTest {
        // Russia: no list of ours, and no network needed.
        val w = Rig(this).apply { server.offline = true }.world("RU")
        assertTrue(w.importFile("RU.txt") { pairs(10, turned = true).byteInputStream() })
        assertEquals(20, w.current.value!!.count)
        assertEquals(20, FakeSpeedcams.read(w.document()!!).getOrThrow().count)
        w.choose("RU", false)
        advanceUntilIdle()
        assertEquals(20, w.current.value!!.count)
        assertEquals("None chosen", w.text().names)
        assertEquals(listOf("RU.txt"), w.text().sources.map { it.name })
    }

    @Test
    fun withIndia() = runTest {
        val w = Rig(this).world("IN")
        w.refresh(Trigger.SCHEDULED)
        val alone = w.current.value!!
        assertTrue(w.importFile("a.txt") { "37.5,55.7,1,60,0,0".byteInputStream() })
        assertEquals(alone.count + 1, w.current.value!!.count)
        w.removeFile()
        assertEquals(alone, w.current.value, "netbus.in's own document again")
    }

    private companion object {
        const val NOW = 1_766_200_000_000L
    }
}
