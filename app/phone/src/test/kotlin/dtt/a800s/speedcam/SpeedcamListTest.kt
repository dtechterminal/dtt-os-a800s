package dtt.a800s.speedcam

import dtt.a800s.camera.SpeedcamSource
import dtt.a800s.camera.fake.FakeSpeedcams
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import java.time.Instant
import java.util.zip.GZIPInputStream
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** netbus files → the camera's list: parsing, conversion, suppression, merging, version, document. */
class SpeedcamListTest {
    private fun layer(json: String) = Netbus.readLayer(json.byteInputStream())
    private fun cams(json: String, layer: String) = layer(json).records.records.mapNotNull { SpeedcamConvert.camera(it, layer) }
    private val govt get() = cams(NetbusFixtures.GOVT, "govt")
    private val osm get() = cams(NetbusFixtures.OSM, "osm")

    @Test
    fun attributionGivesLayersAndTheSuppressionList() {
        val a = Netbus.readAttribution(NetbusFixtures.ATTRIBUTION.byteInputStream())
        assertEquals("2026-12-15", a.updated)
        assertEquals(listOf("osm", "govt_verified"), a.layers.map { it.layer })
        assertEquals("cameras_osm.json", Netbus.fileOf(a.layers[0]))
        assertEquals(listOf("osm_old"), a.suppression!!.osmIdsSupersededByGovt)
        assertEquals("ODbL 1.0", a.layers[0].license)
    }

    @Test
    fun aLayerFileNameMustBeAPlainNameInTheSameFolder() {
        assertEquals("cameras_osm.json", Netbus.fileOf(NetbusLayerInfo("osm", file = "../../evil.json")))
        assertEquals("cameras_osm.json", Netbus.fileOf(NetbusLayerInfo("osm", file = "https://elsewhere.example/x.json")))
        assertEquals("cameras_osm_v2.json", Netbus.fileOf(NetbusLayerInfo("osm", file = "cameras_osm_v2.json")))
        assertNull(Netbus.fileOf(NetbusLayerInfo("unknown")))
    }

    @Test
    fun malformedRecordsAreSkippedNotFatal() {
        val l = layer(
            """{"layer":"osm","snapshot":"2026-12-15","new_field":{"x":1},"records":[
               ${NetbusFixtures.record("ok", 12.9, 77.5)},
               {"id":"no_position"},
               {"id":"","lat":1,"lon":2},
               "not an object",
               {"id":"strings","lat":"12.5","lon":"77.25","type":"speed_fixed","speed_limit_kmh":"50","bidirectional":"true","status":"active"}]}""",
        )
        assertEquals(listOf("ok", "strings"), l.records.records.map { it.id })
        assertEquals(3, l.skipped)
        val s = l.records.records[1]
        assertEquals(12.5, s.lat)
        assertEquals(50.0, s.speedLimitKmh)
        assertTrue(s.bidirectional)
    }

    @Test
    fun typesMapToTheContractSet() {
        assertEquals("speed_fixed", SpeedcamConvert.type("speed_fixed"))
        assertEquals("red_light", SpeedcamConvert.type("red_light_ai"))
        assertEquals("average_speed", SpeedcamConvert.type("speed_average"))
        assertEquals("mobile", SpeedcamConvert.type("mobile"))
        assertEquals("other", SpeedcamConvert.type("warning_zone"))
        assertEquals("other", SpeedcamConvert.type("something_new"))
        assertEquals("other", SpeedcamConvert.type(null))
        assertTrue(listOf("speed_fixed", "red_light_ai", "speed_average", "warning_zone", "x").all { SpeedcamConvert.type(it) in SpeedcamConvert.TYPES })
    }

    @Test
    fun conversionKeepsOnlyActiveCamerasOnTheMap() {
        fun conv(r: String) = layer(NetbusFixtures.layer("osm", "2026-12-15", r)).records.records.singleOrNull()?.let { SpeedcamConvert.camera(it, "osm") }
        assertNull(conv(NetbusFixtures.record("x", 12.9, 77.5, status = "removed")))
        assertNull(conv(NetbusFixtures.record("x", 0.0, 0.0)))
        assertNull(conv(NetbusFixtures.record("x", 91.0, 77.5)))
        assertNull(conv(NetbusFixtures.record("x".repeat(65), 12.9, 77.5)), "ids over 64 bytes are refused by the camera")
        assertEquals("x", conv(NetbusFixtures.record("x", 12.9, 77.5, status = null))?.id, "no status counts as active")
        assertEquals("x", conv(NetbusFixtures.record("x", 12.9, 77.5, status = "ACTIVE"))?.id)
        val c = conv(NetbusFixtures.record("x", 12.123456789, 77.5, limit = 300, bearing = -90, bidirectional = true))!!
        assertEquals(12.123457, c.lat)
        assertNull(c.limitKmh, "a 300 km/h limit is not a limit")
        assertEquals(270.0, c.bearingDeg)
        assertTrue(c.bidirectional)
        assertEquals(60, conv(NetbusFixtures.record("x", 12.9, 77.5, limit = 60))!!.limitKmh)
    }

    @Test
    fun suppressedOsmRecordsAreDropped() {
        val m = SpeedcamMerge.merge(govt, osm, setOf("osm_old"))
        assertFalse(m.cameras.any { it.id == "osm_old" })
        assertEquals(1, m.suppressed)
        val kept = SpeedcamMerge.merge(govt, osm, emptySet())
        assertTrue(kept.cameras.any { it.id == "osm_old" }, "without the list it stays")
    }

    @Test
    fun osmTwinsOfGovernmentCamerasAreMergedWithinThirtyMetres() {
        val m = SpeedcamMerge.merge(govt, osm, setOf("osm_old"))
        assertEquals(listOf("gov_a", "gov_b", "osm_far"), m.cameras.map { it.id }, "sorted by id; the twin 12 m away is gone, the one 400 m away stays")
        assertEquals(1, m.duplicates)
        val a = m.cameras.first { it.id == "gov_a" }
        assertEquals("govt", a.layer)
        assertEquals(60, a.limitKmh, "the twin's limit fills the government camera's gap")
        assertEquals(90.0, a.bearingDeg)
        assertTrue(a.bidirectional)
        assertEquals("other", m.cameras.first { it.id == "osm_far" }.type)
    }

    @Test
    fun theThirtyMetreLineAndTypeRules() {
        val g = Speedcam("g", 12.0, 77.0, "speed_fixed", null, null, false, "govt")
        // 0.00025° of latitude ≈ 27.8 m, 0.0003° ≈ 33.4 m.
        val near = Speedcam("n", 12.00025, 77.0, "red_light", 50, 10.0, false, "osm")
        val far = Speedcam("f", 12.0003, 77.0, "speed_fixed", 50, 10.0, false, "osm")
        val m = SpeedcamMerge.merge(listOf(g), listOf(near, far), emptySet())
        assertEquals(listOf("f", "g"), m.cameras.map { it.id })
        val kept = m.cameras.first { it.id == "g" }
        assertNull(kept.limitKmh, "a twin of another type does not fill the gap")
        assertTrue(SpeedcamMerge.distanceM(12.0, 77.0, 12.00025, 77.0) in 27.0..29.0)
    }

    @Test
    fun duplicateIdsKeepTheFirst() {
        val a = Speedcam("same", 12.0, 77.0, "speed_fixed", null, null, false, "govt")
        val b = a.copy(lat = 13.0)
        val o = a.copy(lat = 14.0, layer = "osm")
        val m = SpeedcamMerge.merge(listOf(a, b), listOf(o), emptySet())
        assertEquals(listOf(a), m.cameras)
    }

    private val sources = listOf(
        SpeedcamSource("netbus.in OpenStreetMap layer", "ODbL 1.0", "© OpenStreetMap contributors via Geofabrik", "2026-12-15"),
        SpeedcamSource("netbus.in government-verified layer", "Public Government / Verified Open Data", "NetBus Verified", "2026-12-15"),
    )

    @Test
    fun versionIsStableAndOrderFree() {
        val list = SpeedcamMerge.merge(govt, osm, setOf("osm_old")).cameras
        val v = SpeedcamVersion.of(list, sources, "2026-12-15")
        assertTrue(Regex("2026-12-15-[0-9a-f]{12}").matches(v), v)
        assertEquals(v, SpeedcamVersion.of(list.reversed(), sources.reversed(), "2026-12-15"))
        assertEquals(v, SpeedcamVersion.of(list.map { it.copy(lat = it.lat + 1e-9) }, sources, "2026-12-15"), "below the 6th decimal is noise")
        assertNotEquals(v, SpeedcamVersion.of(list.drop(1), sources, "2026-12-15"))
        assertNotEquals(v, SpeedcamVersion.of(list.map { if (it.id == "gov_a") it.copy(limitKmh = 80) else it }, sources, "2026-12-15"))
        assertNotEquals(v, SpeedcamVersion.of(list, sources.map { it.copy(updated = "2026-12-16") }, "2026-12-15"), "a new source date is a new version")
        assertTrue(SpeedcamVersion.of(list, sources, null).startsWith("2026-12-15-"), "falls back to the newest source date")
        assertTrue(SpeedcamVersion.of(list, emptyList(), "junk").startsWith("undated-"))
        // Pinned: a change here means every camera gets the list again.
        assertEquals("2026-12-15-", v.take(11))
        assertEquals(v, SpeedcamVersion.of(list, sources, "2026-12-15"))
    }

    @Test
    fun theDocumentIsWhatTheContractAsks() {
        val list = SpeedcamMerge.merge(govt, osm, setOf("osm_old")).cameras + Speedcam("q\"uote\\", 12.5, 77.5, "mobile", null, null, false, "osm")
        val v = SpeedcamVersion.of(list, sources, "2026-12-15")
        val out = ByteArrayOutputStream()
        SpeedcamDoc.write(out, v, Instant.parse("2026-12-20T08:00:00.123Z"), sources, list)
        val gz = out.toByteArray()
        assertEquals(0x1f, gz[0].toInt() and 0xff)
        // The simulated camera checks it as the contract says.
        val s = FakeSpeedcams.read(gz).getOrThrow()
        assertEquals(v, s.version)
        assertEquals(list.size, s.count)
        assertEquals(Instant.parse("2026-12-20T08:00:00Z"), s.fetchedAt)
        assertEquals(sources, s.sources)
        val text = GZIPInputStream(gz.inputStream()).readBytes().toString(Charsets.UTF_8)
        assertTrue(""""format":"dtt-speedcams","v":1""" in text)
        assertTrue(""""limit_kmh":null,"bearing_deg":null""" in text, "missing values are explicit nulls")
        assertTrue(""""id":"q\"uote\\"""" in text)
        // Compact: no whitespace, no trailing zeros (contract: about 14 B a camera gzipped).
        assertFalse('\n' in text, "one line")
        assertFalse(text.substringAfter("\"cameras\":").any { it.isWhitespace() })
        assertTrue(""""id":"gov_a","lat":12.9716,"lon":77.5946,"type":"speed_fixed","limit_kmh":60,"bearing_deg":90,"bidirectional":true,"layer":"govt"}""" in text, text)
        assertTrue(text.endsWith("]}"))
    }

    @Test
    fun compactNumbers() {
        assertEquals("12.9716", SpeedcamVersion.compact(12.971600, 6))
        assertEquals("90", SpeedcamVersion.compact(90.0, 1))
        assertEquals("0", SpeedcamVersion.compact(-0.00000001, 6))
        assertEquals("359.9", SpeedcamVersion.compact(359.94, 1))
        assertEquals("-12.5", SpeedcamVersion.compact(-12.5, 6))
    }

    @Test
    fun theSimulatedCameraIgnoresFieldsItDoesNotKnow() {
        val doc = """{"format":"dtt-speedcams","v":1,"version":"2026-12-15-abcdefabcdef","fetched_at":"2026-12-20T08:00:00Z","future":{"x":[1,2]},""" +
            """"sources":[{"name":"n","licence":"l","attribution":"a","updated":null,"extra":1}],""" +
            """"cameras":[{"id":"c1","lat":12.5,"lon":77.5,"type":"speed_fixed","limit_kmh":null,"bearing_deg":null,"bidirectional":false,"layer":"osm","road":"MG Road","zone":7}]}"""
        val out = ByteArrayOutputStream()
        java.util.zip.GZIPOutputStream(out).use { it.write(doc.toByteArray()) }
        val s = FakeSpeedcams.read(out.toByteArray()).getOrThrow()
        assertEquals("2026-12-15-abcdefabcdef", s.version)
        assertEquals(1, s.count)
    }

    @Test
    fun sourcesAreCutToTheContractsLimits() {
        val long = SpeedcamSource("n", "l", "a".repeat(300), null)
        val fit = SpeedcamDoc.fit(List(20) { long })
        assertEquals(16, fit.size)
        assertEquals(256, fit[0].attribution.length)
        assertTrue(fit[0].attribution.endsWith("…"))
    }
}
