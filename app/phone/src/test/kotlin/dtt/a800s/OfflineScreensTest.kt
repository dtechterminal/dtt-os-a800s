package dtt.a800s

import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.FilePage
import dtt.a800s.camera.FileQuery
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.connection.WifiRadio
import dtt.a800s.connection.Want
import dtt.a800s.ui.common.SavedFiles
import dtt.a800s.ui.library.ClipListCache
import dtt.a800s.ui.library.LibraryViewModel
import dtt.a800s.ui.library.ViewerViewModel
import dtt.a800s.ui.live.LiveViewModel
import dtt.a800s.ui.perf.InMemoryPerfStore
import dtt.a800s.ui.perf.PerfHistoryViewModel
import dtt.a800s.ui.perf.PerfResultViewModel
import dtt.a800s.ui.settings.SettingsViewModel
import dtt.a800s.ui.trips.TripViewModel
import dtt.a800s.ui.trips.TripsRepository
import dtt.a800s.ui.trips.TripsViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.io.File
import java.nio.file.Files
import java.time.LocalDate
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * A35: with no camera link the camera-backed screens say why and offer what helps, instead of a
 * spinner that never ends; Library shows the last listing and the files saved on the phone.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class OfflineScreensTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    /** Reads something from the camera while briefly connected, then drops the link. */
    private suspend fun <T> TestScope.whileConnected(rig: TestRig, read: suspend () -> T): T {
        rig.manager.want(Want.UI)
        advanceTimeBy(500)
        return read().also {
            rig.manager.disconnectNow()
            advanceTimeBy(500)
        }
    }

    private suspend fun TestScope.paired(): TestRig {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        return TestRig(this).also { it.pairDirectly() }
    }

    /** Counts listings, so a test can tell nothing was asked of the camera while offline. */
    private class Counting(val inner: CameraRepository) : CameraRepository by inner {
        var listings = 0
        override suspend fun files(query: FileQuery): FilePage = inner.files(query).also { listings++ }
    }

    private fun library(rig: TestRig, repo: CameraRepository = rig.fake, cache: ClipListCache? = null, saved: File? = null) =
        LibraryViewModel(null, repo, rig.manager, null, null, cache, { ZONE }, { LocalDate.of(2026, 12, 17) }, rig.clock, { saved }, Dispatchers.Main)

    /** Trips are worked out on Dispatchers.Default (a real thread): wait for them in real time. */
    private fun TestScope.waitFor(what: String, done: () -> Boolean) {
        for (i in 0 until 500) {
            runCurrent()
            if (done()) return
            Thread.sleep(10)
        }
        error("timed out waiting for $what")
    }

    // ---- the note itself ----

    @Test
    fun theNoteFollowsTheConnectionState() {
        assertNull(Offline.note(ConnectionState.Connected(1, T0)))
        assertNull(Offline.note(ConnectionState.Connecting(1)), "first attempt: the screens say Connecting…")
        assertTrue(Offline.connecting(ConnectionState.Connecting(1)))
        assertFalse(Offline.connecting(ConnectionState.Connecting(2)))

        val retrying = assertNotNull(Offline.note(ConnectionState.Connecting(3)))
        assertEquals(Offline.NOT_CONNECTED, retrying.title)
        assertEquals(OfflineNote.Action.RECONNECT, retrying.action)

        val away = assertNotNull(Offline.note(ConnectionState.Disconnected(null)))
        assertEquals(Offline.NOT_CONNECTED, away.title)
        assertEquals(Offline.NOT_REACHED, away.detail)
        assertEquals(OfflineNote.Action.RECONNECT, away.action)

        val wifi = assertNotNull(Offline.note(ConnectionState.Disconnected(null, wifiOff = true, hotspotOn = true)))
        assertEquals(Offline.NOT_CONNECTED, wifi.title)
        assertEquals(OfflineNote.Action.WIFI_SETTINGS, wifi.action)
        assertEquals("Wi-Fi settings", wifi.action.label)
        assertTrue(wifi.detail!!.startsWith("Wi-Fi is off on this phone"))
        assertTrue("hotspot" in wifi.detail!!)
        assertEquals("Not connected to the camera · Wi-Fi is off", wifi.short)

        val removed = assertNotNull(Offline.note(ConnectionState.Disconnected(null, problem = "revoked: removed on the camera")))
        assertEquals(OfflineNote.Action.PAIR_AGAIN, removed.action)
        assertEquals(OfflineNote.Action.PAIR, Offline.note(ConnectionState.NotPaired)?.action)
    }

    // ---- Library ----

    @Test
    fun libraryOfflineSaysSoInsteadOfSpinning() = runTest {
        val rig = paired() // paired, nobody wants the link: Disconnected
        val repo = Counting(rig.fake)
        val vm = library(rig, repo)
        advanceTimeBy(60_000)
        val ui = vm.ui.value
        assertFalse(ui.loading, "no spinner without a link")
        assertFalse(ui.connecting)
        assertEquals(OfflineNote.Action.RECONNECT, ui.offline?.action)
        assertTrue(ui.groups.isEmpty())
        assertNull(ui.error)
        assertEquals(0, repo.listings, "nothing asked of the camera")
    }

    @Test
    fun libraryWithWifiOffGivesTheHint() = runTest {
        val rig = paired()
        rig.link.setRadio(WifiRadio(enabled = false, hotspotOn = true))
        rig.manager.want(Want.UI)
        val vm = library(rig)
        advanceTimeBy(5_000)
        val note = assertNotNull(vm.ui.value.offline)
        assertEquals(Offline.NOT_CONNECTED, note.title)
        assertEquals(OfflineNote.Action.WIFI_SETTINGS, note.action)
        assertTrue("hotspot" in note.detail!!)
        assertFalse(vm.ui.value.loading)
        // Wi-Fi back: the link comes up and the clips load by themselves.
        rig.link.setRadio(WifiRadio(enabled = true))
        advanceTimeBy(1_000)
        assertNull(vm.ui.value.offline)
        assertTrue(vm.ui.value.groups.isNotEmpty())
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    @Test
    fun theFirstAttemptSaysConnecting() = runTest {
        val rig = paired()
        val connection = MutableStateFlow<ConnectionState>(ConnectionState.Connecting(1))
        val session = object : CameraSession by rig.manager {
            override val connection: StateFlow<ConnectionState> = connection
        }
        val vm = LibraryViewModel(null, rig.fake, session, null, null, io = Dispatchers.Main)
        runCurrent()
        assertTrue(vm.ui.value.connecting)
        assertNull(vm.ui.value.offline)
        connection.value = ConnectionState.Connecting(2)
        runCurrent()
        assertFalse(vm.ui.value.connecting, "a retry is not news: the note says the camera wasn't reached")
        assertEquals(OfflineNote.Action.RECONNECT, vm.ui.value.offline?.action)
    }

    @Test
    fun libraryKeepsTheLastListingWhenTheLinkDrops() = runTest {
        val rig = paired()
        val cache = ClipListCache()
        rig.manager.want(Want.UI)
        val vm = library(rig, cache = cache)
        advanceTimeBy(1_000)
        val online = vm.ui.value.groups
        assertTrue(online.isNotEmpty())
        assertNull(vm.ui.value.listedAt)
        rig.manager.disconnectNow()
        advanceTimeBy(1_000)
        val ui = vm.ui.value
        assertEquals(online, ui.groups, "the clips stay")
        assertNotNull(ui.offline)
        assertNotNull(ui.listedAt, "said to be the earlier list")
        assertNull(ui.error, "no error code for a dropped link")

        // A Library opened later in the same process, still offline, shows the kept listing.
        val repo = Counting(rig.fake)
        val later = library(rig, repo, cache)
        advanceTimeBy(1_000)
        assertEquals(online.flatMap { it.clips }.map { it.id }, later.ui.value.groups.flatMap { it.clips }.map { it.id })
        assertEquals(ui.listedAt, later.ui.value.listedAt)
        assertEquals(0, repo.listings)
    }

    @Test
    fun anotherCamerasListingIsNeverShown() {
        val cache = ClipListCache()
        cache.put("camera-a", emptyList(), T0)
        assertNotNull(cache.get("camera-a"))
        assertNull(cache.get("camera-b"))
        assertNull(cache.get(null))
    }

    @Test
    fun libraryOfflineListsClipsSavedOnThePhone() = runTest {
        val rig = paired()
        val dir = Files.createTempDirectory("saved").toFile()
        File(dir, "2026_1217_133000_F.MP4").writeBytes(ByteArray(10))
        File(dir, "2026_1217_133000_F.JPG").writeBytes(ByteArray(5)).also { File(dir, "2026_1217_133000_F.JPG").setLastModified(0) }
        File(dir, "partial.mp4").createNewFile() // a download that never got a byte
        File(dir, "notes.txt").writeText("x")
        val vm = library(rig, saved = dir)
        advanceTimeBy(1_000)
        val saved = vm.ui.value.saved
        assertEquals(listOf("2026_1217_133000_F.MP4", "2026_1217_133000_F.JPG"), saved.map { it.name }, "newest first, clips and photos only")
        assertEquals(10, saved.first().bytes)
        assertEquals("video/mp4", SavedFiles.mime("a.MP4"))
        assertEquals("image/jpeg", SavedFiles.mime("a.jpg"))
        assertNull(SavedFiles.mime("a.txt"))
        assertTrue(SavedFiles.list(null).isEmpty())
    }

    // ---- Trips, Trip ----

    @Test
    fun tripsOfflineSayWhyThenKeepWhatWasWorkedOut() = runTest {
        val rig = paired()
        val repo = TripsRepository(rig.fake, rig.manager, backgroundScope)
        val offline = TripsViewModel(repo, rig.manager, rig.clock)
        advanceTimeBy(10_000)
        assertFalse(offline.ui.value.loading, "no spinner without a link")
        assertEquals(OfflineNote.Action.RECONNECT, offline.ui.value.offline?.action)
        assertNull(repo.cached())

        rig.manager.want(Want.UI)
        val vm = TripsViewModel(repo, rig.manager, rig.clock)
        advanceTimeBy(200)
        waitFor("trips") { !vm.ui.value.loading && !offline.ui.value.loading }
        val trips = vm.ui.value.trips
        assertTrue(trips.isNotEmpty())
        assertNull(vm.ui.value.offline)
        rig.manager.disconnectNow()
        advanceTimeBy(1_000)
        assertEquals(trips, vm.ui.value.trips)
        assertTrue(vm.ui.value.earlier)
        assertNotNull(vm.ui.value.offline)

        // Opened offline later: the trips worked out earlier, and one trip's detail.
        val later = TripsViewModel(repo, rig.manager, rig.clock)
        advanceTimeBy(1_000)
        assertEquals(trips.map { it.start }, later.ui.value.trips.map { it.start })
        assertFalse(later.ui.value.loading)
        val trip = TripViewModel(trips.first().start.epochSecond, repo, rig.manager)
        advanceTimeBy(1_000)
        assertEquals(trips.first().start, trip.ui.value.trip?.start)
        assertNotNull(trip.ui.value.offline)
        assertFalse(trip.ui.value.loading)
    }

    @Test
    fun tripOfflineWithNothingWorkedOutSaysSo() = runTest {
        val rig = paired()
        val vm = TripViewModel(T0.epochSecond, TripsRepository(rig.fake, rig.manager, backgroundScope), rig.manager)
        advanceTimeBy(5_000)
        assertNull(vm.ui.value.trip)
        assertFalse(vm.ui.value.loading)
        assertNotNull(vm.ui.value.offline)
    }

    // ---- Viewer, Live, Settings, Performance ----

    @Test
    fun viewerWaitsForTheLinkInsteadOfFailing() = runTest {
        val rig = paired()
        val clip = whileConnected(rig) { rig.fake.files(FileQuery(limit = 1)).items.first() }
        val repo = Counting(rig.fake)
        val vm = ViewerViewModel(clip.id, repo, rig.manager, null)
        advanceTimeBy(5_000)
        assertNull(vm.ui.value.clip)
        assertNull(vm.ui.value.message, "no error code")
        assertNotNull(vm.ui.value.offline)
        assertEquals(0, repo.listings)
        rig.manager.want(Want.UI)
        advanceTimeBy(1_000)
        assertEquals(clip.id, vm.ui.value.clip?.id)
        assertNull(vm.ui.value.offline)
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    @Test
    fun liveSaysWhyThePictureIsBlack() = runTest {
        val rig = paired()
        rig.link.setRadio(WifiRadio(enabled = false))
        rig.manager.want(Want.UI)
        val vm = LiveViewModel(rig.manager, rig.fake)
        advanceTimeBy(2_000)
        assertEquals(OfflineNote.Action.WIFI_SETTINGS, vm.ui.value.offline?.action)
        assertFalse(vm.ui.value.streaming)
        rig.link.setRadio(WifiRadio(enabled = true))
        advanceTimeBy(1_000)
        assertNull(vm.ui.value.offline)
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    @Test
    fun settingsCameraGroupsSayWhyTheyAreMissing() = runTest {
        val rig = paired()
        val vm = SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link)
        advanceTimeBy(1_000)
        assertNull(vm.ui.value.doc)
        assertEquals(OfflineNote.Action.RECONNECT, vm.ui.value.offline?.action)
        rig.manager.want(Want.UI)
        advanceTimeBy(1_000)
        assertNotNull(vm.ui.value.doc)
        assertNull(vm.ui.value.offline)
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    @Test
    fun performanceHistoryAndResultDoNotSpinOffline() = runTest {
        val rig = paired()
        val id = whileConnected(rig) { rig.fake.performanceResults(1, null).items.first().id }
        val history = PerfHistoryViewModel(rig.fake, rig.manager, InMemoryPerfStore())
        val result = PerfResultViewModel(id, rig.fake, rig.manager, InMemoryPerfStore(), Files.createTempDirectory("perf").toFile())
        advanceTimeBy(5_000)
        assertFalse(history.ui.value.loading)
        assertNotNull(history.ui.value.offline)
        assertFalse(result.ui.value.loading)
        assertNotNull(result.ui.value.offline)
        rig.manager.want(Want.UI)
        advanceTimeBy(1_000)
        assertTrue(history.ui.value.items.isNotEmpty())
        assertNotNull(result.ui.value.detail)
        assertNull(result.ui.value.offline)
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }
}
