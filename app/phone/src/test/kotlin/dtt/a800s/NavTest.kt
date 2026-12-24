package dtt.a800s

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.TransferProgress
import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.logic.GeoLink
import dtt.a800s.camera.nav.MapPackInfo
import dtt.a800s.camera.nav.MapPacks
import dtt.a800s.camera.nav.MapPlace
import dtt.a800s.camera.nav.MapPlan
import dtt.a800s.camera.nav.MapRoute
import dtt.a800s.camera.nav.NavPack
import dtt.a800s.camera.nav.NavPosition
import dtt.a800s.camera.nav.NavRouteHeld
import dtt.a800s.camera.nav.NavStatus
import dtt.a800s.connection.Want
import dtt.a800s.nav.MapIndexEntry
import dtt.a800s.nav.MapIndexError
import dtt.a800s.nav.MapLibrary
import dtt.a800s.nav.MapTaken
import dtt.a800s.nav.NavAddon
import dtt.a800s.nav.PlacesStore
import dtt.a800s.speedcam.HttpAnswer
import dtt.a800s.speedcam.NetbusHttp
import dtt.a800s.speedcam.Validators
import dtt.a800s.ui.nav.NavViewModel
import dtt.a800s.update.HttpReply
import dtt.a800s.update.RangeResponse
import dtt.a800s.update.UpdateHttp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.Test
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.nio.file.Files
import java.security.MessageDigest
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Places far from anyone's home: Reykjavik's Hallgrimskirkja and Harpa. */
private const val CHURCH_LAT = 64.1417
private const val CHURCH_LON = -21.9266
private const val HARPA_LAT = 64.1503
private const val HARPA_LON = -21.9326

private const val ID_A = "0123456789abcdef0123456789abcdef"
private const val ID_B = "fedcba9876543210fedcba9876543210"

/** A pack is a text file here: `MAP <id> <name>`, covering Iceland. */
private class TextPacks : MapPacks {
    val planned = mutableListOf<Pair<Pair<Double, Double>, Pair<Double, Double>>>()
    var plan: (String) -> MapPlan = { id -> MapPlan.Found(MapRoute(byteArrayOf(1, 2, 3), id, 1800.0, 240, listOf(CHURCH_LAT to CHURCH_LON, HARPA_LAT to HARPA_LON), emptyList(), 5.0)) }

    override fun info(file: File): MapPackInfo? {
        val words = runCatching { file.readText() }.getOrNull()?.split(' ', limit = 3) ?: return null
        if (words.size != 3 || words[0] != "MAP") return null
        return MapPackInfo(words[1], words[2].trim(), "© OpenStreetMap contributors", file.length(), 1_700_000_000, null, 63.0, -25.0, 67.0, -13.0)
    }

    override fun search(file: File, query: String, near: Pair<Double, Double>?, max: Int): List<MapPlace> =
        if ("harpa".startsWith(query.lowercase())) listOf(MapPlace("poi", HARPA_LAT, HARPA_LON, "Harpa", "Reykjavik")) else emptyList()

    override fun plan(file: File, from: Pair<Double, Double>, courseDeg: Double?, to: Pair<Double, Double>, avoidTolls: Boolean): MapPlan {
        planned += from to to
        return plan(info(file)!!.id)
    }
}

private class Files2(val files: MutableMap<String, ByteArray> = HashMap()) : NetbusHttp {
    var offline = false
    val asked = mutableListOf<String>()

    override suspend fun <T> get(url: String, headers: Map<String, String>, read: (InputStream) -> T): HttpAnswer<T> {
        asked += url
        if (offline) throw IOException("no internet")
        val body = files[url] ?: return HttpAnswer.Failed(404)
        return HttpAnswer.Ok(read(body.inputStream()), Validators())
    }
}

private fun sha(b: ByteArray) = MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }

private const val BASE = "https://maps.example/"

@OptIn(ExperimentalCoroutinesApi::class)
class NavTest {
    private fun TestScope.library(http: Files2 = Files2(), dir: File = Files.createTempDirectory("maps").toFile(), free: Long = 1L shl 40) =
        MapLibrary(dir, TextPacks(), http, BASE, StandardTestDispatcher(testScheduler)) { free }

    @Test
    fun noIndexIsSaidPlainly() = runTest {
        val http = Files2()
        val lib = library(http)
        lib.loadIndex()
        assertEquals(MapIndexError.NONE_YET, lib.state.value.indexError)
        assertNull(lib.state.value.index)
        assertEquals(listOf(BASE + "index.json"), http.asked)
        http.offline = true
        lib.loadIndex()
        assertEquals(MapIndexError.OFFLINE, lib.state.value.indexError)
    }

    @Test
    fun theIndexKeepsOnlyWhatCouldBeTaken() = runTest {
        val good = """{"id":"$ID_A","name":"Iceland","url":"https://maps.example/is.dttmap","bytes":20,"sha256":"${"a".repeat(64)}"}"""
        val plain = """{"id":"$ID_B","name":"Plain","url":"http://maps.example/x.dttmap","bytes":20,"sha256":"${"a".repeat(64)}"}"""
        val path = """{"id":"../../etc","name":"Path","url":"https://maps.example/x","bytes":20,"sha256":"${"a".repeat(64)}"}"""
        val huge = """{"id":"$ID_B","name":"Huge","url":"https://maps.example/x","bytes":99999999999,"sha256":"${"a".repeat(64)}"}"""
        val http = Files2(hashMapOf(BASE + "index.json" to """{"format":"dtt-map-index","v":1,"maps":[$good,$plain,$path,$huge],"later":1}""".toByteArray()))
        val lib = library(http)
        lib.loadIndex()
        assertEquals(listOf("Iceland"), lib.state.value.index?.maps?.map { it.name })
        http.files[BASE + "index.json"] = """{"format":"something-else","v":1}""".toByteArray()
        lib.loadIndex()
        assertEquals(MapIndexError.BAD_FILE, lib.state.value.indexError)
    }

    @Test
    fun aFileIsImportedOnlyWhenItIsAMap() = runTest {
        val dir = Files.createTempDirectory("maps").toFile()
        val lib = library(dir = dir)
        assertEquals(MapTaken.NotAMap, lib.import(null) { "a holiday picture".byteInputStream() })
        assertEquals(emptyList(), dir.listFiles().orEmpty().toList())
        val pack = "MAP $ID_A Iceland".toByteArray()
        val taken = assertIs<MapTaken.Ok>(lib.import(pack.size.toLong()) { pack.inputStream() })
        assertEquals("Iceland", taken.map.info.name)
        assertEquals(listOf("$ID_A.dttmap"), dir.list()!!.toList())
        // A pack whose id is not a file name is not one.
        assertEquals(MapTaken.NotAMap, lib.import(null) { "MAP ../x Evil".byteInputStream() })
        assertEquals(MapTaken.TooLarge, lib.import(3L shl 30) { error("not opened") })
        assertEquals(MapTaken.NoSpace, library(free = 1000).import(5000) { error("not opened") })
        lib.remove(ID_A)
        assertEquals(emptyList(), lib.state.value.maps)
    }

    @Test
    fun aDownloadMustBeTheFileOfTheIndex() = runTest {
        val pack = "MAP $ID_A Iceland".toByteArray()
        val http = Files2(hashMapOf("https://maps.example/is.dttmap" to pack))
        val dir = Files.createTempDirectory("maps").toFile()
        val lib = library(http, dir)
        val entry = MapIndexEntry(ID_A, "Iceland", "https://maps.example/is.dttmap", pack.size.toLong(), sha(pack))
        assertEquals(MapTaken.WrongFile, lib.download(entry.copy(sha256 = "b".repeat(64))))
        assertEquals(MapTaken.WrongFile, lib.download(entry.copy(bytes = 5)))
        assertEquals(MapTaken.WrongFile, lib.download(entry.copy(id = ID_B)))
        assertEquals(emptyList(), dir.list()!!.toList())
        assertIs<MapTaken.Ok>(lib.download(entry))
        assertEquals(listOf("$ID_A.dttmap"), dir.list()!!.toList())
        assertNull(lib.state.value.download)
    }

    @Test
    fun placesStayInTheirFile() {
        val f = File(Files.createTempDirectory("places").toFile(), "places.json")
        val store = PlacesStore(f)
        val harpa = dtt.a800s.camera.logic.NavPlace("Harpa", HARPA_LAT, HARPA_LON)
        store.used(harpa, 100)
        store.save(harpa, "Concert hall")
        val again = PlacesStore(f).places.value
        assertEquals(listOf("Concert hall"), again.saved.map { it.name })
        assertEquals(emptyList(), again.recent)
        f.writeText("not json")
        assertEquals(emptyList(), PlacesStore(f).places.value.places)
    }

    // ---- the screen's model ----

    /** The simulated camera with a camera's side of navigation. */
    private class NavCamera(inner: CameraRepository) : CameraRepository by inner {
        var packs = listOf(NavPack(ID_A, "Iceland", "", 17, 0, null))
        var position: NavPosition? = NavPosition(CHURCH_LAT, CHURCH_LON, 0.0, null)
        var route: ByteArray? = null
        var on = true

        private fun nav() = NavStatus(guidanceOn = on, packs = packs, maxBytes = 1000, usedBytes = 17, card = true, moving = false, position = position, route = route?.let { NavRouteHeld(ID_A, 3, 240) })
        override suspend fun navStatus() = nav()

        override suspend fun navSetRoute(route: ByteArray): NavStatus {
            if (!on) throw CameraApiException(ErrorCodes.GUIDANCE_OFF, "route guidance is switched off", 409)
            if (packs.isEmpty()) throw CameraApiException(ErrorCodes.PACK_MISSING, "the camera does not have the pack of this route", 409)
            this.route = route
            return nav()
        }

        override suspend fun navClearRoute(): NavStatus {
            route = null
            return nav()
        }
    }

    private val open = mutableListOf<ViewModel>()

    private class Screen(val vm: NavViewModel, val camera: NavCamera, val packs: TextPacks, val places: PlacesStore)

    private fun onScreen(body: suspend TestScope.(Screen) -> Unit) = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        try {
            val rig = TestRig(this)
            rig.pairDirectly()
            rig.manager.want(Want.UI)
            advanceTimeBy(1_000)
            val io = StandardTestDispatcher(testScheduler)
            val packs = TextPacks()
            val dir = Files.createTempDirectory("maps").toFile()
            File(dir, "$ID_A.dttmap").writeText("MAP $ID_A Iceland")
            val camera = NavCamera(rig.fake)
            val places = PlacesStore(File(dir, "places.json"))
            val vm = NavViewModel(camera, rig.manager, MapLibrary(dir, packs, Files2(), BASE, io), packs, places, io).also(open::add)
            val watching = backgroundScope.launch { vm.watch() }
            advanceTimeBy(1_000)
            body(Screen(vm, camera, packs, places))
            watching.cancel()
            rig.manager.release(Want.UI)
        } finally {
            open.onEach { it.viewModelScope.cancel() }.clear()
            Dispatchers.resetMain()
        }
    }

    @Test
    fun switchedOffTheScreenKnowsAndTheCameraTakesNoRoute() = onScreen { s ->
        assertEquals(true, s.vm.ui.value.status?.guidanceOn)
        s.vm.setQuery("har")
        advanceTimeBy(1_000)
        s.vm.pick(assertNotNull(s.vm.ui.value.results).single())
        advanceTimeBy(1_000)
        s.camera.on = false
        s.vm.start()
        advanceTimeBy(1_000)
        assertNull(s.camera.route)
        assertEquals("Route guidance is off.", s.vm.ui.value.message)
        advanceTimeBy(10_000)
        assertEquals(false, s.vm.ui.value.status?.guidanceOn)
    }

    @Test
    fun aPlaceByNameThenTheRouteThenTheCamera() = onScreen { s ->
        s.vm.setQuery("har")
        advanceTimeBy(1_000)
        val found = assertNotNull(s.vm.ui.value.results).single()
        s.vm.pick(found)
        advanceTimeBy(1_000)
        val planned = assertNotNull(s.vm.ui.value.planned)
        assertEquals((CHURCH_LAT to CHURCH_LON) to (HARPA_LAT to HARPA_LON), s.packs.planned.single())
        assertTrue(s.vm.ui.value.cameraHasMap)
        s.vm.start()
        advanceTimeBy(1_000)
        assertTrue(planned.route.bytes.contentEquals(s.camera.route))
        assertNotNull(s.vm.ui.value.status?.route)
        assertEquals(listOf("Harpa, Reykjavik"), s.places.places.value.recent.map { it.name })
        s.vm.stop()
        advanceTimeBy(1_000)
        assertNull(s.camera.route)
        assertNull(s.vm.ui.value.status?.route)
    }

    @Test
    fun theRouteIsPlannedAgainWhenTheCarHasMoved() = onScreen { s ->
        s.vm.pin(HARPA_LAT, HARPA_LON)
        advanceTimeBy(1_000)
        assertEquals(1, s.packs.planned.size)
        s.camera.position = NavPosition(CHURCH_LAT + 0.01, CHURCH_LON, 10.0, 90.0)
        advanceTimeBy(4_000)
        s.vm.start()
        advanceTimeBy(1_000)
        assertEquals(2, s.packs.planned.size)
        assertEquals(CHURCH_LAT + 0.01, s.packs.planned.last().first.first)
        assertNotNull(s.camera.route)
    }

    @Test
    fun withoutAPositionOrAMapItSaysWhy() = onScreen { s ->
        s.camera.position = null
        advanceTimeBy(4_000)
        s.vm.open(assertNotNull(GeoLink.parse("geo:0,0?q=$HARPA_LAT,$HARPA_LON(Harpa)")))
        advanceTimeBy(1_000)
        assertEquals("Harpa", s.vm.ui.value.dest?.name)
        assertNull(s.vm.ui.value.planned)
        assertNull(s.vm.ui.value.planError)
        // The fix comes: the route follows by itself.
        s.camera.position = NavPosition(CHURCH_LAT, CHURCH_LON, 0.0, null)
        advanceTimeBy(4_000)
        assertNotNull(s.vm.ui.value.planned)
        // A place off every map.
        s.vm.pin(48.8584, 2.2945)
        advanceTimeBy(1_000)
        assertEquals("No map on this phone covers that place.", s.vm.ui.value.planError)
        // The camera lost its map.
        s.vm.pin(HARPA_LAT, HARPA_LON)
        s.camera.packs = emptyList()
        advanceTimeBy(4_000)
        assertTrue(!s.vm.ui.value.cameraHasMap)
        s.vm.start()
        advanceTimeBy(1_000)
        assertTrue(assertNotNull(s.vm.ui.value.message).contains("Send the map"))
        assertNull(s.camera.route)
    }

    @Test
    fun aLinkWithWordsIsLookedFor() = onScreen { s ->
        s.vm.open(assertNotNull(GeoLink.parse("geo:0,0?q=Harpa")))
        advanceTimeBy(1_000)
        assertEquals("Harpa", s.vm.ui.value.results?.single()?.name)
        // Typed coordinates are a place too.
        s.vm.setQuery("64.1503, -21.9326")
        advanceTimeBy(1_000)
        assertEquals("position", s.vm.ui.value.results?.first()?.kind)
    }

    // ---- navigation as an add-on ----

    private val addonBytes = "navd, pretend".toByteArray()

    /** GitHub with one release, [version], and its add-on. */
    private inner class Releases(val version: String = "1.2.0") : UpdateHttp {
        var offline = false
        val asked = mutableListOf<String>()
        private val base = "https://github.example/v$version"

        override suspend fun get(url: String, headers: Map<String, String>): HttpReply {
            asked += url
            if (offline) throw IOException("no internet")
            return when (url) {
                "https://api.github.com/repos/o/r/releases/tags/v$version" -> HttpReply(200, """{"tag_name":"v$version","assets":[
                    {"name":"release.json","size":1,"browser_download_url":"$base/release.json"},
                    {"name":"nav.dttpkg","size":${addonBytes.size},"browser_download_url":"$base/nav.dttpkg"}]}""")
                "$base/release.json" -> HttpReply(200, """{"format":1,"tag":"v$version","version":"$version","app":[],"addons":[
                    {"name":"other","version":"$version","counter":10200,"asset":"nav.dttpkg","sha256":"${"0".repeat(64)}","size":5,"release_key_id":"b5b793aaa3814bcc"},
                    {"name":"navd","version":"$version","counter":10200,"asset":"nav.dttpkg","sha256":"${sha(addonBytes)}","size":${addonBytes.size},"release_key_id":"b5b793aaa3814bcc"}]}""")
                else -> HttpReply(404, null)
            }
        }

        override suspend fun open(url: String, from: Long, ifRange: String?) = object : RangeResponse {
            override val status = 200
            override val etag: String? = null
            override val rangeStart: Long? = null
            override val body = addonBytes.inputStream()
            override fun close() = Unit
        }
    }

    /** A camera without navigation until its add-on is sent and installed. */
    private class PlainCamera(private val inner: CameraRepository, var version: String = "1.2.0") : CameraRepository by inner {
        var there = false
        var guidance = false
        var refuse: String? = null
        val sent = mutableListOf<UpdatePackage>()

        override suspend fun navStatus() = NavStatus(addon = there, guidanceOn = guidance)
        override suspend fun updateStatus() = inner.updateStatus().copy(currentVersion = version, armed = false)
        override fun uploadUpdate(pkg: UpdatePackage) = flow {
            refuse?.let { throw CameraApiException(it, it, 409) }
            sent += pkg
            emit(TransferProgress(pkg.sizeBytes, pkg.sizeBytes, done = true))
        }
        override suspend fun installUpdate(sha256: String) { if (sent.last().sha256 == sha256) there = true }
        override suspend fun navRemoveAddon(): NavStatus { there = false; guidance = false; return navStatus() }
        override suspend fun updateSettings(values: Map<String, String>): Map<String, ApplyMode> {
            values["route_guidance"]?.let { guidance = it == "ON" }
            return emptyMap()
        }
    }

    private fun addon(body: suspend TestScope.(NavAddon, PlainCamera, Releases) -> Unit) = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(1_000)
        val camera = PlainCamera(rig.fake)
        val github = Releases()
        val dir = Files.createTempDirectory("addon").toFile()
        body(NavAddon(github, "o/r", dir, camera, rig.manager, backgroundScope, io = StandardTestDispatcher(testScheduler)), camera, github)
        rig.manager.release(Want.UI)
    }

    @Test
    fun navigationIsInstalledFromTheCamerasOwnReleaseAndRemoved() = addon { a, camera, github ->
        a.install()
        advanceTimeBy(5_000)
        assertNull(a.state.value.message)
        assertEquals(true, a.state.value.installed)
        assertTrue(camera.there && camera.guidance)
        val p = camera.sent.single()
        assertTrue(p.addon, "sent as an add-on: this camera cannot install updates over Wi-Fi")
        assertTrue(addonBytes.contentEquals(p.bytes().readBytes()))
        assertTrue(github.asked.first().endsWith("/releases/tags/v1.2.0"))
        // Again: nothing to send.
        a.install()
        advanceTimeBy(5_000)
        assertEquals(1, camera.sent.size)
        a.remove()
        advanceTimeBy(5_000)
        assertEquals(false, a.state.value.installed)
        assertTrue(!camera.guidance)
    }

    @Test
    fun navigationThatCannotBeInstalledSaysWhy() = addon { a, camera, github ->
        github.offline = true
        a.install()
        advanceTimeBy(5_000)
        assertTrue(assertNotNull(a.state.value.message).contains("internet"))
        github.offline = false
        camera.version = "0.0.0-dev"
        a.install()
        advanceTimeBy(5_000)
        assertTrue(assertNotNull(a.state.value.message).contains("0.0.0-dev"))
        camera.version = "1.3.0"
        a.install()
        advanceTimeBy(5_000)
        assertTrue(assertNotNull(a.state.value.message).contains("1.3.0"))
        camera.version = "1.2.0"
        camera.refuse = ErrorCodes.NO_SPACE
        a.install()
        advanceTimeBy(5_000)
        assertEquals("The camera has no room for navigation.", a.state.value.message)
        assertTrue(!camera.there && !camera.guidance && a.state.value.step == null)
    }

    @Test
    fun afterAnUpdateOfTheCameraNavigationComesBackOnlyWhenItIsWanted() = runTest {
        for (wanted in listOf(false, true)) {
            val rig = TestRig(this)
            rig.fake.features = Feature.entries.toSet()
            rig.pairDirectly()
            val camera = PlainCamera(rig.fake).apply { guidance = wanted }
            val a = NavAddon(Releases(), "o/r", Files.createTempDirectory("addon").toFile(), camera, rig.manager, backgroundScope, io = StandardTestDispatcher(testScheduler))
            a.start()
            rig.manager.want(Want.UI)
            advanceTimeBy(5_000)
            assertEquals(wanted, camera.there)
            assertEquals(wanted, a.state.value.installed)
            rig.manager.release(Want.UI)
        }
    }
}
