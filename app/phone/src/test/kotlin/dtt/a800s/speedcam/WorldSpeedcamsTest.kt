package dtt.a800s.speedcam

import dtt.a800s.camera.fake.FakeSpeedcams
import dtt.a800s.ui.settings.CountriesText
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.nio.file.Files
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Speed cameras of any country: the owner's choice, the downloads, and the one list made of them. */
@OptIn(ExperimentalCoroutinesApi::class)
class WorldSpeedcamsTest {
    private val base = "https://lists.example/"
    private val hour = 3600_000L

    /** Made by `speedcamgen build` from its own fixture (tools/speedcamgen/tests/fixtures/LU.json). */
    private fun made(name: String) = javaClass.getResource("/speedcams/$name")!!.readText()

    private inner class Rig(private val scope: TestScope, var region: String? = "LU") {
        val server = FakeNetbusServer().apply { serve() }
        val dir = Files.createTempDirectory("world").toFile()
        var now = 1_766_200_000_000L
        private val io = StandardTestDispatcher(scope.testScheduler)
        fun world(max: Int = 50_000) = WorldSpeedcams(
            NetbusRefresher(server, SpeedcamStore(dir), { now }, io), CountryLists(server, dir.resolve("countries"), base, { now }, io),
            dir.resolve("world"), { region }, scope, { now }, io, max,
        )

        fun publish() {
            server.put(base + "index.json", made("index.json"))
            server.put(base + "LU.json", made("LU.json"))
        }

        /** Asked since the last call, without the base. */
        fun asked() = server.names().map { it.removePrefix(base) }.also { server.requests.clear() }
    }

    @Test
    fun thePhonesCountryWithoutAskingNetbus() = runTest {
        val rig = Rig(this).apply { publish() }
        val w = rig.world()
        assertIs<RefreshOutcome.Updated>(w.refresh(Trigger.SCHEDULED))
        assertEquals(listOf("index.json", "LU.json"), rig.asked())
        val list = FakeSpeedcams.read(w.document()!!).getOrThrow()
        assertEquals(w.current.value, LocalList(list.version, 11))
        assertEquals(listOf("OpenStreetMap" to "ODbL 1.0"), list.sources.map { it.name to it.licence })
        // Everything the generator writes reaches the camera's list.
        val cams = w.lists.cameras("LU").associateBy { it.id }
        assertEquals(Speedcam("n1", 49.602, 6.1001, "speed_fixed", 70, 0.0, false, "osm"), cams["n1"])
        assertEquals("average_speed", cams.getValue("r4").type)
        assertEquals("red_light", cams.getValue("n6").type)
        assertNull(cams.getValue("n6").bearingDeg)

        rig.region = "FR"
        rig.now += 24 * hour
        assertEquals(RefreshOutcome.Unchanged, w.refresh(Trigger.SCHEDULED))
        assertEquals(listOf("index.json"), rig.asked(), "a day later: one conditional request, and abroad it stays LU")
        assertEquals(w.current.value, rig.world().current.value, "the same after a restart")
    }

    @Test
    fun indiaAloneIsNetbusAsBefore() = runTest {
        val rig = Rig(this, "IN")
        val w = rig.world()
        assertIs<RefreshOutcome.Updated>(w.refresh(Trigger.SCHEDULED))
        assertTrue(rig.asked().none { it == "index.json" })
        assertEquals(w.netbus.current.value, w.current.value)
        assertContentEquals(w.netbus.document(), w.document())
        // A phone that had India's list before countries could be chosen keeps it, whatever its SIM.
        rig.region = "LU"
        rig.dir.resolve("world/world.json").delete()
        assertEquals(listOf("IN"), rig.world().chosen())
    }

    @Test
    fun choosingAnotherCountry() = runTest {
        val rig = Rig(this, "IN").apply { publish() }
        val w = rig.world()
        w.refresh(Trigger.SCHEDULED)
        w.loadIndex()
        rig.asked()
        w.choose("LU", true)
        advanceUntilIdle()
        assertEquals(listOf("LU.json"), rig.asked().filter { it.endsWith("LU.json") || it.endsWith("index.json") }, "the index was just read")
        assertEquals(13, w.current.value!!.count, "India's two and Luxembourg's eleven")
        assertEquals(listOf(CountryPart("IN", 2, 2), CountryPart("LU", 11, 11)), w.record.value.parts)
        assertEquals(3, FakeSpeedcams.read(w.document()!!).getOrThrow().sources.size)

        w.choose("IN", false)
        rig.server.offline = true
        advanceUntilIdle()
        assertEquals(11, w.current.value!!.count, "taking one away needs no network")
        w.choose("LU", false)
        advanceUntilIdle()
        assertNull(w.current.value, "none chosen: nothing to send")
    }

    @Test
    fun nothingPublishedOrAFileThatIsNotTheIndexs() = runTest {
        val rig = Rig(this)
        val w = rig.world()
        assertIs<RefreshOutcome.Failed>(w.refresh(Trigger.SCHEDULED))
        assertEquals(ListError.NONE_YET, w.lists.state.value.error)
        assertNull(w.current.value)
        rig.publish()
        rig.server.put(base + "LU.json", made("LU.json").replace("49.602", "49.603"))
        rig.now += 2 * hour
        w.refresh(Trigger.SCHEDULED)
        assertEquals(ListError.BAD_FILE, w.lists.state.value.error)
        assertNull(w.current.value)
        rig.publish()
        rig.now += 3 * hour
        assertIs<RefreshOutcome.Updated>(w.refresh(Trigger.SCHEDULED))
        assertNull(w.lists.state.value.error)
    }

    private fun cam(id: String, lat: Double, lon: Double) = Speedcam(id, lat, lon, "speed_fixed", 50, null, true, "osm")

    @Test
    fun whatGoesWhenNotEverythingFits() {
        val home = SpeedcamFit.Country("LU", List(3) { cam("l$it", 49.6 + it / 10.0, 6.1) })
        // Its first camera is on the border and in both lists.
        val near = SpeedcamFit.Country("BE", listOf(cam("l0", 49.6, 6.1)) + List(4) { cam("b$it", 50.0 + it, 4.0) })
        val far = SpeedcamFit.Country("EE", List(2) { cam("e$it", 59.0, 25.0 + it) })
        val (all, whole) = SpeedcamFit.fit(listOf(far, near, home), "LU", 50)
        assertEquals(9, all.size)
        assertTrue(whole.all { it.sent == it.total })
        val (some, parts) = SpeedcamFit.fit(listOf(far, near, home), "LU", 5)
        assertEquals(listOf("b0", "b1", "l0", "l1", "l2"), some.map { it.id }, "home whole, then the nearest of the next country")
        assertEquals(listOf(CountryPart("LU", 3, 3), CountryPart("BE", 5, 3), CountryPart("EE", 2, 0)), parts)
    }

    @Test
    fun aFullListIsUnderTheCamerasSizeLimit() {
        val r = java.util.Random(1)
        val cams = List(50_000) {
            Speedcam("n${1_000_000_000L + r.nextInt(2_000_000_000)}", r.nextInt(70_000_000) / 1e6, r.nextInt(180_000_000) / 1e6, "speed_fixed", 10 * r.nextInt(14), r.nextInt(360) + 0.0, r.nextBoolean(), "osm")
        }
        val out = java.io.ByteArrayOutputStream()
        SpeedcamDoc.write(out, "v", Instant.EPOCH, listOf(WorldSpeedcams.osmSource("2026-12-20")), cams)
        println("50,000 cameras: ${out.size()} bytes")
        assertTrue(out.size() < dtt.a800s.camera.SpeedcamLimits.MAX_GZIP_BYTES, "${out.size()} bytes")
    }

    @Test
    fun theWords() {
        val zone = ZoneId.of("Europe/Luxembourg")
        val now = Instant.parse("2026-12-20T09:30:00Z").toEpochMilli()
        fun entry(code: String, n: Int) = CountryEntry(code, n, "2026-12-15", "x")
        val index = CountryIndex(CountryLists.FORMAT, 1, countries = listOf(entry("SI", 284), entry("LU", 48), entry("AD", 1)))
        val st = CountryListsState(index = index, held = mapOf("SI" to entry("SI", 284)), lastSuccessMs = now - hour)
        fun ui(chosen: List<String>, r: WorldRecord = WorldRecord(), s: CountryListsState = st, checking: Boolean = false) =
            CountriesText.ui(chosen, r, s, checking, now, zone, Locale.UK)

        val u = ui(listOf("SI", "LU", "MC"))
        assertEquals("Slovenia, Luxembourg, Monaco", u.names)
        assertEquals("Slovenia: 284 cameras, 15 Dec 2026\nLuxembourg: not downloaded yet\nMonaco: no list for this country\nChecked today 09:30", u.osm)
        assertNull(u.partial)
        assertNull(ui(listOf("IN")).osm, "India alone shows netbus.in's rows only")
        assertTrue(ui(listOf("LU"), s = CountryListsState(error = ListError.NONE_YET)).osm!!.endsWith("The lists for other countries are not published yet"))
        assertEquals("None chosen. The camera keeps its last list", ui(emptyList()).names)
        val short = WorldRecord(parts = listOf(CountryPart("LU", 48, 48), CountryPart("SI", 284, 100), CountryPart("AD", 1, 0)))
        assertEquals(
            "The camera holds 50,000 cameras. Your own country goes first, then the nearest ones.\nSlovenia: 100 of 284\nAndorra: left out",
            assertNotNull(ui(listOf("LU", "SI", "AD"), short).partial),
        )

        fun choices(search: String) = CountriesText.choices(listOf("SI"), NetbusState(), st, search, Locale.UK).map { it.name to it.sub }
        assertEquals(listOf("Slovenia", "Andorra", "India", "Luxembourg"), choices("").map { it.first }, "chosen first, then by name")
        assertEquals(listOf("Andorra" to "1 camera, 15 Dec 2026"), choices("ando"))
        assertEquals(listOf("India" to "From netbus.in"), choices("in").filter { it.first == "India" })
    }
}
