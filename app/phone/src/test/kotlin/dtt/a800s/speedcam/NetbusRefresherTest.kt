package dtt.a800s.speedcam

import dtt.a800s.camera.fake.FakeSpeedcams
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.nio.file.Files
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The daily netbus check: conditional requests, rebuilding, and backing off on errors. */
@OptIn(ExperimentalCoroutinesApi::class)
class NetbusRefresherTest {
    private val hour = 3600_000L
    private val t0 = 1_766_200_000_000L

    private class Rig(private val scope: TestScope) {
        val server = FakeNetbusServer().apply { serve() }
        val dir = Files.createTempDirectory("speedcams").toFile()
        val store = SpeedcamStore(dir)
        var now = 1_766_200_000_000L
        fun refresher() = NetbusRefresher(server, store, { now }, StandardTestDispatcher(scope.testScheduler))
    }

    @Test
    fun conditionalHeadersOnlyForACopyThePhoneHolds() {
        val v = Validators("W/\"abc\"", "Sat, 19 Dec 2026 19:45:04 GMT")
        assertEquals(mapOf("If-None-Match" to "W/\"abc\"", "If-Modified-Since" to "Sat, 19 Dec 2026 19:45:04 GMT"), Conditional.headers(v, haveCopy = true))
        assertEquals(emptyMap(), Conditional.headers(v, haveCopy = false), "a lost copy is fetched whole")
        assertEquals(emptyMap(), Conditional.headers(null, haveCopy = true))
        assertEquals(mapOf("If-None-Match" to "\"x\""), Conditional.headers(Validators("\"x\"", null), haveCopy = true))
    }

    @Test
    fun firstCheckDownloadsEverythingAndBuildsTheList() = runTest {
        val rig = Rig(this)
        val r = rig.refresher()
        val out = r.refresh(Trigger.SCHEDULED)
        assertIs<RefreshOutcome.Updated>(out)
        assertEquals(listOf("attribution.json", "cameras_osm.json", "cameras_govt_verified.json"), rig.server.names(), "in attribution.json's order")
        assertTrue(rig.server.requests.all { it.second.isEmpty() }, "nothing to validate against yet")
        assertEquals(2, out.count, "gov_a (absorbing its OSM twin) and gov_b; the warning zone is left out")
        assertEquals(1, r.state.value.otherCount)
        assertEquals(out.version, r.current.value!!.version)
        val doc = r.document()!!
        val s = FakeSpeedcams.read(doc).getOrThrow()
        assertEquals(out.version, s.version)
        assertEquals(listOf("ODbL 1.0", "Public Government / Verified Open Data"), s.sources.map { it.licence })
        assertEquals("2026-12-15", r.state.value.updated)
        assertEquals(0, r.state.value.failures)
    }

    @Test
    fun refreshIfDueFetchesAMissingOrStaleListOnly() = runTest {
        // A46: a connect fetches at once when the phone has no list, instead of waiting ~18 h.
        val rig = Rig(this)
        val r = rig.refresher()
        r.refreshIfDue()
        assertNotNull(r.current.value, "no list yet: fetched")
        val fetched = rig.server.requests.size
        rig.now += 2 * hour
        r.refreshIfDue()
        assertEquals(fetched, rig.server.requests.size, "a list checked 2 h ago is not asked for again")
        rig.now += 20 * hour
        r.refreshIfDue()
        assertEquals(listOf("attribution.json"), rig.server.names().drop(fetched), "22 h later: one conditional check")
    }

    @Test
    fun nothingNewIsOneConditionalRequest() = runTest {
        val rig = Rig(this)
        val r = rig.refresher()
        val first = r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Updated
        rig.server.requests.clear()
        rig.now += 25 * hour
        assertEquals(RefreshOutcome.Unchanged, r.refresh(Trigger.SCHEDULED))
        assertEquals(listOf("attribution.json"), rig.server.names(), "the layers are not asked for")
        assertNotNull(rig.server.requests.single().second["If-None-Match"])
        assertEquals(first.version, r.current.value!!.version)
    }

    @Test
    fun aNewSuppressionListRebuildsFromTheCopiesWithoutDownloadingThem() = runTest {
        val rig = Rig(this)
        rig.server.put("cameras_osm.json", NetbusFixtures.layer("osm", "2026-12-15", NetbusFixtures.record("osm_road", 12.95, 77.55)))
        val r = rig.refresher()
        assertEquals(1 + 2, (r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Updated).count)
        rig.server.put("attribution.json", NetbusFixtures.attribution("2026-12-15", suppressed = listOf("osm_old", "osm_road")))
        rig.server.requests.clear()
        rig.now += 25 * hour
        val out = r.refresh(Trigger.SCHEDULED)
        assertIs<RefreshOutcome.Updated>(out)
        assertEquals(2, out.count)
        assertTrue(rig.server.requests.drop(1).all { it.second.containsKey("If-None-Match") }, "layers asked conditionally")
    }

    @Test
    fun aNewLayerIsDownloadedAndANewDateIsANewVersion() = runTest {
        val rig = Rig(this)
        val r = rig.refresher()
        val v1 = (r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Updated).version
        rig.server.serve(
            attribution = NetbusFixtures.attribution("2026-12-22", suppressed = listOf("osm_old"), snapshot = "2026-12-22"),
            govt = NetbusFixtures.layer("govt_verified", "2026-12-22", NetbusFixtures.record("gov_a", 12.9716, 77.5946), NetbusFixtures.record("gov_c", 13.0, 77.7)),
        )
        rig.now += 25 * hour
        val out = r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Updated
        assertTrue(out.version.startsWith("2026-12-22-"))
        assertTrue(out.version != v1)
        val text = java.util.zip.GZIPInputStream(r.document()!!.inputStream()).readBytes().toString(Charsets.UTF_8)
        assertTrue("\"gov_c\"" in text && "\"gov_b\"" !in text, "the new government layer replaced the old one")
        assertEquals(2, out.count)
    }

    @Test
    fun scheduledChecksRunAtMostOnceADayAndCheckNowOnceAMinute() = runTest {
        val rig = Rig(this)
        val r = rig.refresher()
        r.refresh(Trigger.SCHEDULED)
        rig.server.requests.clear()
        rig.now += 2 * hour
        assertIs<RefreshOutcome.Skipped>(r.refresh(Trigger.SCHEDULED))
        assertEquals(RefreshOutcome.Unchanged, r.refresh(Trigger.MANUAL))
        rig.now += 30_000
        assertIs<RefreshOutcome.Skipped>(r.refresh(Trigger.MANUAL))
        assertEquals(1, rig.server.requests.size)
    }

    @Test
    fun errorsBackOffAndKeepTheList() = runTest {
        val rig = Rig(this)
        val r = rig.refresher()
        val v = (r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Updated).version
        rig.now += 25 * hour
        rig.server.offline = true
        val f1 = r.refresh(Trigger.SCHEDULED)
        assertIs<RefreshOutcome.Failed>(f1)
        assertEquals(rig.now + hour, f1.retryAtMs)
        assertEquals(v, r.current.value!!.version, "the list on the phone stays")
        assertTrue(r.state.value.lastError!!.startsWith("Couldn't reach netbus.in"))
        rig.server.requests.clear()
        rig.now += 30 * 60_000
        assertIs<RefreshOutcome.Skipped>(r.refresh(Trigger.SCHEDULED), "not before the backoff ends")
        assertTrue(rig.server.requests.isEmpty())
        rig.now += 31 * 60_000
        val f2 = r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Failed
        assertEquals(rig.now + 2 * hour, f2.retryAtMs, "doubles")
        rig.server.offline = false
        rig.now = f2.retryAtMs
        assertEquals(RefreshOutcome.Unchanged, r.refresh(Trigger.SCHEDULED))
        assertEquals(0, r.state.value.failures)
        assertNull(r.state.value.lastError)
    }

    @Test
    fun retryAfterIsHonouredAndBadFilesAreErrors() = runTest {
        val rig = Rig(this)
        val r = rig.refresher()
        rig.server.status = 429
        rig.server.retryAfterS = 6 * 3600
        val f = r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Failed
        assertEquals(rig.now + 6 * hour, f.retryAtMs)
        assertNull(r.current.value)
        rig.server.status = null
        rig.server.put("cameras_osm.json", "<html>maintenance</html>")
        rig.now = f.retryAtMs
        val bad = r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Failed
        assertEquals("netbus.in sent a file this app can't read", bad.message)
        rig.server.serve(govt = NetbusFixtures.layer("govt_verified", "2026-12-15"), osm = NetbusFixtures.layer("osm", "2026-12-15"))
        rig.now = bad.retryAtMs
        val empty = r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Failed
        assertEquals("netbus.in's files have no usable cameras", empty.message, "an empty list never replaces the camera's")
    }

    @Test
    fun backoffSchedule() {
        assertEquals(hour, NetbusPolicy.backoffMs(1))
        assertEquals(2 * hour, NetbusPolicy.backoffMs(2))
        assertEquals(16 * hour, NetbusPolicy.backoffMs(5))
        assertEquals(24 * hour, NetbusPolicy.backoffMs(6))
        assertEquals(24 * hour, NetbusPolicy.backoffMs(40))
        assertEquals(10 * hour, NetbusPolicy.backoffMs(1, retryAfterS = 10 * 3600))
        assertEquals(7 * 24 * hour, NetbusPolicy.backoffMs(1, retryAfterS = 100L * 24 * 3600), "capped at a week")
        assertEquals(3600L, OkHttpNetbus.retryAfterS("3600"))
        assertEquals(60L, OkHttpNetbus.retryAfterS("Sun, 20 Dec 2026 10:01:00 GMT", nowMs = java.time.Instant.parse("2026-12-20T10:00:00Z").toEpochMilli()))
        assertNull(OkHttpNetbus.retryAfterS("soon"))
    }

    @Test
    fun theStateSurvivesARestart() = runTest {
        val rig = Rig(this)
        val v = (rig.refresher().refresh(Trigger.SCHEDULED) as RefreshOutcome.Updated).version
        val again = rig.refresher()
        assertEquals(v, again.current.value!!.version)
        rig.server.requests.clear()
        rig.now += 25 * hour
        assertEquals(RefreshOutcome.Unchanged, again.refresh(Trigger.SCHEDULED))
        assertEquals(1, rig.server.requests.size)
        assertEquals(t0 + 25 * hour, again.state.value.lastCheckMs)
    }

    @Test
    fun otherCamerasAreOffByDefaultAndTheSwitchRebuildsWithoutTheNetwork() = runTest {
        val rig = Rig(this)
        val r = rig.refresher()
        val without = (r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Updated).version
        assertFalse(r.state.value.includeOther)
        assertFalse("osm_far" in text(r.document()!!))
        rig.server.requests.clear()

        val on = r.setIncludeOther(true)
        assertIs<RefreshOutcome.Updated>(on)
        assertEquals(3, on.count)
        assertTrue(rig.server.requests.isEmpty(), "built from the phone's copies")
        assertEquals(on.version, r.current.value!!.version, "the camera gets it like any new list")
        val doc = r.document()!!
        assertTrue("\"osm_far\"" in text(doc) && "\"type\":\"other\"" in text(doc))
        assertEquals(3, FakeSpeedcams.read(doc).getOrThrow().count)
        assertEquals(RefreshOutcome.Unchanged, r.setIncludeOther(true))

        val again = rig.refresher()
        assertTrue(again.state.value.includeOther, "kept across a restart")
        rig.now += 25 * hour
        assertEquals(RefreshOutcome.Unchanged, again.refresh(Trigger.SCHEDULED), "the daily check builds with the choice")
        assertEquals(on.version, again.current.value!!.version)

        assertEquals(without, (again.setIncludeOther(false) as RefreshOutcome.Updated).version, "same cameras, same version")
        assertEquals(1, rig.server.requests.size, "only the daily check went out")
    }

    @Test
    fun theOtherSwitchBeforeTheFirstDownloadOnlyStoresTheChoice() = runTest {
        val rig = Rig(this)
        val r = rig.refresher()
        assertEquals(RefreshOutcome.Unchanged, r.setIncludeOther(true))
        assertTrue(rig.server.requests.isEmpty())
        assertNull(r.current.value)
        assertTrue(r.state.value.includeOther)
        assertEquals(3, (r.refresh(Trigger.SCHEDULED) as RefreshOutcome.Updated).count)
    }

    @Test
    fun aServerThatKeepsSendingIsCutOffAndLeavesNothingBehind() = runTest {
        val rig = Rig(this)
        val r = rig.refresher()
        for (name in listOf("cameras_osm.json", "attribution.json")) {
            rig.server.endless = name
            val f = assertIs<RefreshOutcome.Failed>(r.refresh(Trigger.SCHEDULED))
            assertTrue(f.message.startsWith("netbus.in's $name is over"), f.message)
            assertEquals(emptyList(), rig.dir.listFiles()!!.map { it.name }.filter { it.endsWith(".part") || it.endsWith(".tmp") })
            rig.now = f.retryAtMs
        }
        rig.server.endless = null
        assertIs<RefreshOutcome.Updated>(r.refresh(Trigger.SCHEDULED))
    }

    @Test
    fun anOversizedListLeavesTheGoodOneInPlace() = runTest {
        val rig = Rig(this)
        val first = rig.refresher().refresh(Trigger.SCHEDULED) as RefreshOutcome.Updated
        val good = rig.store.document()!!
        // The next list is larger than the camera takes (here: than the good one).
        val r = NetbusRefresher(rig.server, SpeedcamStore(rig.dir, good.size.toLong()), { rig.now }, StandardTestDispatcher(testScheduler))
        val many = (1..200).map { NetbusFixtures.record("gov_$it", 10.0 + it * 0.01, 70.0 + it * 0.013) }.toTypedArray()
        rig.server.serve(attribution = NetbusFixtures.attribution("2026-12-22"), govt = NetbusFixtures.layer("govt_verified", "2026-12-22", *many))
        rig.now += 25 * hour
        val f = assertIs<RefreshOutcome.Failed>(r.refresh(Trigger.SCHEDULED))
        assertTrue("gzipped" in f.message, f.message)
        assertTrue(good.contentEquals(r.document()!!), "the camera still gets the good list")
        assertEquals(first.version, r.current.value!!.version)
        // The switch for the other cameras makes the list larger too: the choice is kept, the list stays.
        assertIs<RefreshOutcome.Failed>(r.setIncludeOther(true))
        assertTrue(r.state.value.includeOther)
        assertTrue(good.contentEquals(r.document()!!))
        assertEquals(first.version, r.current.value!!.version)
    }

    private fun text(gz: ByteArray) = java.util.zip.GZIPInputStream(gz.inputStream()).readBytes().toString(Charsets.UTF_8)
}
