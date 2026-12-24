package dtt.a800s.library

import dtt.a800s.T0
import dtt.a800s.TestRig
import dtt.a800s.ZONE
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipFile
import dtt.a800s.camera.GpsLog
import dtt.a800s.connection.CameraSession
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.data.InMemoryPrefs
import dtt.a800s.data.PairedCamera
import dtt.a800s.ui.home.HomeViewModel
import dtt.a800s.ui.library.ClipListCache
import dtt.a800s.ui.library.ClipLists
import dtt.a800s.ui.library.LibraryFilter
import dtt.a800s.ui.library.LibraryStore
import dtt.a800s.ui.library.LibraryViewModel
import dtt.a800s.ui.library.ThumbnailCache
import dtt.a800s.ui.library.Timeline
import dtt.a800s.ui.library.ViewerViewModel
import dtt.a800s.ui.library.listTime
import dtt.a800s.ui.common.Format
import dtt.a800s.ui.settings.SettingsViewModel
import dtt.a800s.ui.trips.TripsRepository
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.io.File
import java.nio.file.Files
import java.time.LocalDate
import java.util.concurrent.TimeUnit
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Library shows the kept clips at once and the camera's list behind them, whatever else the camera is busy with. */
@OptIn(ExperimentalCoroutinesApi::class)
class LibraryListTest {
    private val dirs = mutableListOf<File>()

    @AfterMethod
    fun tearDown() {
        Dispatchers.resetMain()
        dirs.forEach { it.deleteRecursively() }
        dirs.clear()
    }

    private fun dir(): File = Files.createTempDirectory("library").toFile().also { dirs += it }

    private suspend fun TestScope.paired(): TestRig {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        return TestRig(this).also { it.pairDirectly() }
    }

    private suspend fun TestScope.connected(): TestRig = paired().also {
        it.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(it.manager.connection.value)
    }

    private fun TestScope.kept(dir: File) = ClipListCache(dir, backgroundScope, StandardTestDispatcher(testScheduler))

    private fun library(rig: TestRig, camera: CameraRepository, cache: ClipListCache? = null, trips: TripsRepository? = null, session: CameraSession = rig.manager, thumbs: ThumbnailCache? = null) =
        LibraryViewModel(null, camera, session, trips, null, cache, { ZONE }, { LocalDate.of(2026, 12, 17) }, rig.clock, { null }, Dispatchers.Main, thumbs = thumbs)

    private fun TestScope.thumbs(rig: TestRig, camera: CameraRepository, dir: File = dir(), connection: StateFlow<ConnectionState> = rig.manager.connection): ThumbnailCache {
        val main = StandardTestDispatcher(testScheduler)
        return ThumbnailCache(
            camera, { rig.manager.paired.value?.cameraId }, connection, File(dir, "thumbs"), backgroundScope,
            io = main, cpu = main, decode = { FakePicture(it) },
        )
    }

    /**
     * The session with its connection as it is now. The trips are read on another thread, which must
     * not be woken by the link going down when the test ends.
     */
    private class Steady(inner: CameraSession) : CameraSession by inner {
        override val connection: StateFlow<ConnectionState> = MutableStateFlow(inner.connection.value)
    }

    private val LibraryViewModel.ids get() = ui.value.groups.flatMap { g -> g.clips.map { it.id } }
    private val TestRig.cameraId get() = manager.paired.value!!.cameraId
    private fun ids(minutes: Iterable<Int>) = minutes.map { clip(it).id }

    @Test
    fun theListDoesNotWaitForTheTrips() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, (0 until 100).map { clip(it) }).apply { gps = CompletableDeferred() }
        val page = CompletableDeferred<Unit>()
        camera.hold[1] = page
        val session = Steady(rig.manager)
        val vm = library(rig, camera, trips = TripsRepository(camera, session, backgroundScope), session = session)
        advanceTimeBy(1_000)
        assertEquals(ids(0 until 60), vm.ids, "the first page shows on arrival")
        assertTrue(vm.ui.value.loading, "the rest is on its way")
        assertEquals(1, camera.gpsAsked.count, "the GPS logs do not compete with the list")
        page.complete(Unit)
        runCurrent()
        assertEquals(ids(0 until 100), vm.ids)
        assertFalse(vm.ui.value.loading, "done, although the trips never come")
        assertEquals(listOf(60, 200), camera.asked.map { it.limit })
        assertTrue(camera.gpsAsked.await(10, TimeUnit.SECONDS), "the trips are asked for after the list")
    }

    @Test
    fun theTimelineShowsTheFiltersClipsAndIsRememberedForTheNextTime() = runTest {
        val rig = connected()
        val clips = (0 until 5).map { clip(it) } + clip(5, null).copy(category = ClipCategory.PHOTO)
        val prefs = InMemoryPrefs()
        fun open() = LibraryViewModel(null, ListCamera(rig, clips), rig.manager, null, null, null, { ZONE }, { LocalDate.of(2026, 12, 17) }, rig.clock, { null }, Dispatchers.Main, prefs = prefs)
        fun LibraryViewModel.pieces() = ui.value.timeline.filterIsInstance<Timeline.Piece>().map { it.clip.id }
        val vm = open()
        advanceTimeBy(1_000)
        assertFalse(vm.ui.value.asTimeline)
        assertTrue(vm.ui.value.timeline.isEmpty(), "not made while the grid shows")
        vm.toggle(clips[0].id)
        vm.setTimeline(true)
        assertEquals(clips.map { it.id }, vm.pieces(), "at once, not after a listing")
        assertFalse(vm.ui.value.selecting, "the timeline has no selection")
        vm.setFilter(LibraryFilter.PHOTOS)
        runCurrent()
        assertEquals(listOf(clips.last().id), vm.pieces())

        val again = open()
        advanceTimeBy(1_000)
        assertTrue(again.ui.value.asTimeline)
        assertEquals(clips.map { it.id }, again.pieces())
        again.setTimeline(false)
        assertFalse(prefs.libraryTimeline.value)
    }

    @Test
    fun theTripsGroupTheListWhenTheyArrive() = runTest {
        val rig = connected()
        val logs = CompletableDeferred<Unit>()
        val camera = object : CameraRepository by rig.fake {
            override suspend fun gpsLogs(): List<GpsLog> { logs.await(); return rig.fake.gpsLogs() }
        }
        val session = Steady(rig.manager)
        val vm = library(rig, camera, trips = TripsRepository(camera, session, backgroundScope), session = session)
        advanceTimeBy(1_000)
        val before = vm.ids
        assertTrue(before.isNotEmpty())
        assertTrue(vm.ui.value.groups.none { it.key.startsWith("t:") }, "by day until then")
        logs.complete(Unit)
        // Worked out on another thread: waited for in real time.
        for (i in 0 until 1_000) {
            runCurrent()
            if (vm.ui.value.groups.any { it.key.startsWith("t:") }) break
            Thread.sleep(10)
        }
        assertTrue(vm.ui.value.groups.any { it.key.startsWith("t:") })
        assertEquals(before.toSet(), vm.ids.toSet())
    }

    @Test
    fun theKeptListShowsAtOnceWhenConnected() = runTest {
        val rig = connected()
        val cache = ClipListCache()
        cache.put(rig.cameraId, (1..80).map { clip(it) }, T0)
        val camera = ListCamera(rig, (0..80).map { clip(it) })
        val page = CompletableDeferred<Unit>()
        camera.hold[0] = page
        val vm = library(rig, camera, cache)
        // Before anything has run: this is the first frame.
        assertEquals(ids(1..80), vm.ids)
        advanceTimeBy(1_000)
        assertEquals(ids(1..80), vm.ids)
        assertTrue(vm.ui.value.loading)
        assertNull(vm.ui.value.offline)
        page.complete(Unit)
        runCurrent()
        assertEquals(ids(0..80), vm.ids, "the new clip joins")
        assertFalse(vm.ui.value.loading)
    }

    @Test
    fun theListOutlivesTheProcess() = runTest {
        val rig = connected()
        val dir = dir()
        val clips = (0 until 70).map { clip(it, durationS = if (it == 3) null else 60.0) }
        val first = library(rig, ListCamera(rig, clips), kept(dir))
        advanceTimeBy(3_000)
        assertEquals(clips, first.ui.value.groups.flatMap { it.clips })
        rig.manager.disconnectNow()
        advanceTimeBy(100)

        // A new process: nothing in memory, the same storage, and no camera.
        val again = kept(dir)
        assertNull(again.get(rig.cameraId))
        val vm = library(rig, ListCamera(rig, emptyList()), again)
        assertTrue(vm.ui.value.reading, "read from storage in a moment: no spinner, not empty")
        runCurrent()
        assertFalse(vm.ui.value.reading)
        assertEquals(clips, vm.ui.value.groups.flatMap { it.clips }, "every field comes back")
        assertNotNull(vm.ui.value.listedAt)

        assertNull(kept(dir).load("another-camera"))
        assertNull(kept(dir).load(rig.cameraId), "and the other camera's pairing ended it")
    }

    @Test
    fun aDamagedOrOlderFileIsIgnored() = runTest {
        val rig = paired()
        val dir = dir()
        kept(dir).put(rig.cameraId, listOf(clip(1)), T0)
        advanceTimeBy(2_000)
        val file = dir.listFiles()!!.single()
        val good = file.readText()
        assertNotNull(kept(dir).load(rig.cameraId))
        for (bad in listOf("", "{", good.dropLast(20), good.replace("\"version\":1", "\"version\":0"), good.replace("Normal\"", "Nonsense\""))) {
            file.writeText(bad)
            assertNull(kept(dir).load(rig.cameraId), bad.take(40))
        }
        // The next list replaces it.
        kept(dir).put(rig.cameraId, listOf(clip(2)), T0)
        advanceTimeBy(2_000)
        assertEquals(listOf(clip(2)), kept(dir).load(rig.cameraId)?.clips)
    }

    @Test
    fun eachPageIsFollowedByTheOlderKeptClips() = runTest {
        val rig = connected()
        val cache = ClipListCache()
        // Deleted on the camera meanwhile: 10 (in the first page's range), 100 (in the second's), 299 (the oldest).
        cache.put(rig.cameraId, (5 until 300).map { clip(it) }, T0)
        val camera = ListCamera(rig, ((0 until 300) - setOf(10, 100, 299)).map { clip(it) })
        val second = CompletableDeferred<Unit>()
        val third = CompletableDeferred<Unit>()
        camera.hold[1] = second
        camera.hold[2] = third
        val vm = library(rig, camera, cache)
        advanceTimeBy(1_000)
        // The first page ends with clip 60 (59 less the deleted one).
        assertEquals(ids((0 until 300) - 10), vm.ids)
        second.complete(Unit)
        runCurrent()
        assertEquals(ids((0 until 300) - setOf(10, 100)), vm.ids)
        third.complete(Unit)
        runCurrent()
        assertEquals(camera.clips.map { it.id }, vm.ids, "exactly the camera's list")
    }

    @Test
    fun theListIsBounded() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, (0 until 2_500).map { clip(it) })
        val cache = ClipListCache()
        cache.put(rig.cameraId, (1 until 2_001).map { clip(it) }, T0)
        val last = CompletableDeferred<Unit>()
        camera.hold[1] = last
        val vm = library(rig, camera, cache)
        advanceTimeBy(1_000)
        assertEquals(ids(0 until 2_000), vm.ids, "with the kept ones, no more than a whole listing")
        last.complete(Unit)
        runCurrent()
        assertEquals(ids(0 until 2_000), vm.ids)
        assertEquals(2_000, camera.asked.sumOf { it.limit })
    }

    @Test
    fun aClipDeletedDuringARefreshStaysGone() = runTest {
        val rig = connected()
        val cache = ClipListCache()
        cache.put(rig.cameraId, (0 until 100).map { clip(it) }, T0)
        val camera = ListCamera(rig, (0 until 100).map { clip(it) })
        val pages = List(2) { CompletableDeferred<Unit>() }
        pages.forEachIndexed { i, p -> camera.hold[i] = p }
        val vm = library(rig, camera, cache)
        runCurrent()
        assertEquals(1, camera.asked.size, "the first page was read before the delete")
        vm.toggle(clip(5).id)
        vm.toggle(clip(80).id)
        vm.delete()
        runCurrent()
        val left = ids((0 until 100) - setOf(5, 80))
        assertEquals(left, vm.ids)
        pages[0].complete(Unit)
        runCurrent()
        assertEquals(left, vm.ids, "the page that still names it does not bring it back")
        pages[1].complete(Unit)
        runCurrent()
        assertFalse(vm.ui.value.loading)
        assertFalse(clip(5).id in vm.ids || clip(80).id in vm.ids)
    }

    @Test
    fun leavingTheScreenDuringADeleteStillTakesTheClipsOffTheKeptList() = runTest {
        val rig = connected()
        val dir = dir()
        val camera = ListCamera(rig, (0 until 10).map { clip(it) })
        val cache = kept(dir)
        val thumbs = thumbs(rig, camera)
        val vm = library(rig, camera, cache, thumbs = thumbs)
        advanceTimeBy(3_000)
        assertNotNull(thumbs.picture(clip(4).files[0]))
        val answer = CompletableDeferred<Unit>().also { camera.holdDelete = it }
        vm.toggle(clip(4).id)
        vm.delete()
        runCurrent()
        // Back: what clearing the ViewModel does.
        vm.viewModelScope.cancel()
        runCurrent()
        answer.complete(Unit)
        advanceTimeBy(3_000)
        assertEquals(ids((0 until 10) - 4), cache.get(rig.cameraId)?.clips?.map { it.id })
        assertEquals(ids((0 until 10) - 4), kept(dir).load(rig.cameraId)?.clips?.map { it.id }, "also after the process has gone")
        assertNull(thumbs.peek(clip(4).files[0]))
    }

    @Test
    fun tilesOnScreenBeforeTheCameraConnectsGetTheirPictures() = runTest {
        val rig = connected()
        val at = MutableStateFlow<ConnectionState>(ConnectionState.Connecting(1))
        val session = object : CameraSession by rig.manager { override val connection: StateFlow<ConnectionState> = at }
        val camera = ListCamera(rig, (0 until 6).map { clip(it) })
        val cache = ClipListCache()
        cache.put(rig.cameraId, camera.clips, T0)
        val thumbs = thumbs(rig, camera, connection = at)
        val vm = library(rig, camera, cache, session = session, thumbs = thumbs)
        runCurrent()
        assertEquals(ids(0 until 6), vm.ids)
        // What each tile on screen does (rememberThumb), once.
        val tiles = vm.ui.value.groups.flatMap { it.clips }.map { c -> async { thumbs.await(c.files[0]) } }
        advanceTimeBy(10_000)
        assertEquals(0, camera.pictures.size)
        at.value = ConnectionState.Connected(1, T0)
        runCurrent()
        assertTrue(tiles.all { it.isCompleted && it.await() != null })
        assertEquals(6, camera.pictures.size)
    }

    @Test
    fun homeReadsTheGpsLogsAfterTheListsAndPictures() = runTest {
        val rig = connected()
        val at = MutableStateFlow(rig.manager.connection.value)
        val session = object : CameraSession by rig.manager { override val connection: StateFlow<ConnectionState> = at }
        val camera = ListCamera(rig, (0 until 100).map { clip(it) }).apply { gps = CompletableDeferred() }
        val trips = TripsRepository(camera, session, backgroundScope)
        val cache = ClipListCache().also { it.put(rig.cameraId, camera.clips, T0) }
        val store = LibraryStore(cache, thumbs(rig, camera), camera, session, trips, backgroundScope, rig.clock).also { it.start() }
        val warmUp = CompletableDeferred<Unit>().also { camera.holdList = it }
        store.setForeground(true)
        HomeViewModel(session, camera, null, trips, { testScheduler.currentTime }, rig.clock, store.thumbs, store::quiet)
        fun asked(waitMs: Long) = camera.gpsAsked.await(waitMs, TimeUnit.MILLISECONDS)
        advanceTimeBy(1_000)
        assertFalse(asked(200), "the newest clips are on their way")

        // The Library is opened: its whole list goes first too.
        val whole = CompletableDeferred<Unit>().also { camera.holdList = it }
        library(rig, camera, store.clips, session = session)
        runCurrent()
        warmUp.complete(Unit)
        advanceTimeBy(1_000)
        assertEquals(LibraryStore.FIRST_SCREEN, camera.pictures.size, "the warm-up is over")
        assertFalse(asked(200), "the list is on its way")

        // The link goes and comes back meanwhile: Home does not wait for the old connection.
        at.value = ConnectionState.Disconnected(null)
        runCurrent()
        camera.holdList = null
        at.value = ConnectionState.Connected(2, T0)
        advanceTimeBy(1_000)
        assertTrue(asked(10_000))
        whole.complete(Unit)
    }

    @Test
    fun theNewestRefreshWins() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, (1..3).map { clip(it) })
        val old = CompletableDeferred<Unit>()
        camera.hold[0] = old
        val vm = library(rig, camera)
        runCurrent()
        camera.clips = (0..2).map { clip(it) }
        vm.reload()
        runCurrent()
        assertEquals(ids(0..2), vm.ids)
        old.complete(Unit)
        runCurrent()
        assertEquals(ids(0..2), vm.ids)
        assertFalse(vm.ui.value.loading)

        // Also when the older one is somebody else's (the warm-up).
        val cache = ClipListCache()
        val slow = ListCamera(rig, listOf(clip(9)))
        val held = CompletableDeferred<Unit>()
        slow.hold[0] = held
        val id = rig.cameraId
        val warm = backgroundScope.launch { cache.refresh(slow, { id }, rig.clock, firstPageOnly = true) }
        runCurrent()
        cache.refresh(camera, { id }, rig.clock)
        held.complete(Unit)
        warm.join()
        assertEquals(ids(0..2), cache.get(id)?.clips?.map { it.id })
    }

    @Test
    fun aReconnectDuringARefreshStartsOver() = runTest {
        val rig = connected()
        val at = MutableStateFlow(rig.manager.connection.value)
        val session = object : CameraSession by rig.manager { override val connection: StateFlow<ConnectionState> = at }
        val cache = ClipListCache()
        cache.put(rig.cameraId, (0 until 100).map { clip(it) }, T0)
        val camera = ListCamera(rig, (0 until 100).map { clip(it) })
        val held = CompletableDeferred<Unit>()
        camera.hold[1] = held
        val vm = library(rig, camera, cache, session = session)
        runCurrent()
        assertTrue(vm.ui.value.loading)

        at.value = ConnectionState.Disconnected(null)
        runCurrent()
        assertFalse(vm.ui.value.loading, "nothing is on its way without a link")
        assertNotNull(vm.ui.value.listedAt)
        assertEquals(ids(0 until 100), vm.ids)

        camera.clips = ((0 until 100) - 70).map { clip(it) }
        at.value = ConnectionState.Connected(2, T0)
        runCurrent()
        held.complete(Unit)
        runCurrent()
        assertEquals(ids((0 until 100) - 70), vm.ids)
        assertFalse(vm.ui.value.loading)
        assertNull(vm.ui.value.listedAt)
    }

    @Test
    fun aFailedRefreshKeepsWhatIsShown() = runTest {
        val rig = connected()
        val cache = ClipListCache()
        cache.put(rig.cameraId, (0 until 5).map { clip(it) }, T0)
        val camera = ListCamera(rig, emptyList()).apply { fails = CameraApiException("timeout", "no answer") }
        val vm = library(rig, camera, cache)
        advanceTimeBy(1_000)
        assertEquals(ids(0 until 5), vm.ids)
        assertEquals("Couldn't load clips (timeout)", vm.ui.value.error)
        assertFalse(vm.ui.value.loading)
    }

    @Test
    fun theSelectionStaysForClipsThatAreStillThere() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, (0 until 5).map { clip(it) })
        val vm = library(rig, camera)
        advanceTimeBy(100)
        vm.toggle(clip(2).id)
        vm.toggle(clip(3).id)
        camera.clips = ((0 until 5) - 3).map { clip(it) }
        vm.reload()
        runCurrent()
        assertEquals(setOf(clip(2).id), vm.ui.value.selected)
        assertTrue(vm.ui.value.selecting)
    }

    @Test
    fun aLengthTheCameraLeavesOutIsTheOneKnownForTheSameFiles() {
        fun merge(now: Clip, kept: Clip) = ClipLists.merge(listOf(now), listOf(kept), true, 10) { false }.single().durationS
        val known = clip(1, durationS = 41.0)
        val now = clip(1, durationS = null)
        assertEquals(41.0, merge(now, known))
        assertEquals(60.0, merge(clip(1), known), "the camera's own word counts")
        fun changed(f: (ClipFile) -> ClipFile) = now.copy(files = now.files.map(f))
        assertNull(merge(changed { it.copy(sizeBytes = it.sizeBytes + 1) }, known), "still growing then")
        assertNull(merge(changed { it.copy(modifiedAt = it.modifiedAt.plusSeconds(1)) }, known))
        assertNull(merge(changed { it.copy(path = "Event/Front/x.mp4") }, known))
    }

    @Test
    fun aListFromAnotherDaySaysWhich() {
        val today = LocalDate.of(2026, 12, 17)
        assertEquals(Format.time(T0, ZONE), listTime(T0, ZONE, today))
        assertEquals("Yesterday " + Format.time(T0, ZONE), listTime(T0, ZONE, today.plusDays(1)))
    }

    // ---- the warm-up, and forgetting the camera ----

    private fun TestScope.store(rig: TestRig, camera: ListCamera, dir: File, trips: TripsRepository? = null) =
        LibraryStore(kept(dir), thumbs(rig, camera, dir), camera, rig.manager, trips, backgroundScope, rig.clock).also { it.start() }

    @Test
    fun theNewestClipsAreFetchedAheadOncePerConnectionAndOnlyForAScreen() = runTest {
        val rig = paired()
        val camera = ListCamera(rig, (0 until 300).map { clip(it) })
        val store = store(rig, camera, dir())
        // Android Auto or the connection service: no screen.
        rig.manager.want(Want.SERVICE)
        advanceTimeBy(5_000)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        assertEquals(0, camera.asked.size + camera.pictures.size)

        store.setForeground(true)
        advanceTimeBy(100)
        assertEquals(listOf(60), camera.asked.map { it.limit }, "the newest clips only")
        assertEquals((0 until LibraryStore.FIRST_SCREEN).map { clip(it).files[0].path }, camera.pictures)
        assertNotNull(store.thumbs.peek(clip(0).files[0]), "decoded: the first frame has it")
        repeat(3) {
            store.setForeground(false)
            advanceTimeBy(100)
            store.setForeground(true)
            advanceTimeBy(100)
        }
        assertEquals(1, camera.asked.size)

        // Library opened now: clips and pictures in its first frame.
        val vm = library(rig, camera, store.clips, thumbs = store.thumbs)
        assertEquals(ids(0 until 60), vm.ids)

        // The next connection: again, once.
        rig.manager.disconnectNow()
        advanceTimeBy(100)
        val before = camera.asked.size
        vm.setOnScreen(false)
        rig.manager.want(Want.UI)
        advanceTimeBy(1_000)
        assertTrue(camera.asked.size > before)
    }

    @Test
    fun forgettingTheCameraDeletesTheListAndThePictures() = runTest {
        val rig = connected()
        val dir = dir()
        val camera = ListCamera(rig, (0 until 100).map { clip(it) })
        val store = store(rig, camera, dir)
        val vm = library(rig, camera, store.clips, thumbs = store.thumbs)
        vm.setOnScreen(true)
        advanceTimeBy(3_000)
        assertTrue(File(dir, "clips.json").isFile)
        assertEquals(100, File(dir, "thumbs").walk().count { it.isFile })
        assertNotNull(store.thumbs.picture(clip(0).files[0]))

        // A refresh is on its way when the camera is forgotten (Settings, after it was unpaired or reset).
        val held = CompletableDeferred<Unit>()
        camera.hold[camera.asked.size] = held
        vm.reload()
        runCurrent()
        val id = rig.cameraId
        SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link, forgetClips = store::forget).forgetOnThisPhoneOnly()
        held.complete(Unit)
        advanceTimeBy(5_000)
        assertEquals(ConnectionState.NotPaired, rig.manager.connection.value)
        assertNull(store.clips.get(id))
        assertNull(store.clips.load(id))
        assertTrue(vm.ids.isEmpty())
        assertNull(store.thumbs.peek(clip(0).files[0]))
        assertEquals(emptyList(), dir.walk().filter { it.isFile }.toList(), "nothing left on storage")
    }

    @Test
    fun pairingAnotherCameraOrBeingRemovedOnTheCameraDeletesThemToo() = runTest {
        val rig = connected()
        val dir = dir()
        val camera = ListCamera(rig, (0 until 30).map { clip(it) })
        val store = store(rig, camera, dir)
        store.setForeground(true)
        advanceTimeBy(3_000)
        val first = rig.store.load()!!
        assertEquals(30, store.clips.get(first.cameraId)?.clips?.size)
        assertTrue(dir.walk().count { it.isFile } > 1)

        // Another camera, without forgetting the first one before.
        val other = first.run { PairedCamera("another-camera", name, ssid, bssid, passphrase, security, address, port, deviceKey, deviceKeyId, credentials, associationId) }
        rig.manager.disconnectNow()
        rig.store.save(other)
        rig.manager.reloadPairing()
        advanceTimeBy(3_000)
        assertNull(store.clips.get(first.cameraId))
        assertEquals(emptyList(), dir.walk().filter { it.isFile }.toList())

        // The camera no longer knows this phone (reset or Forget all on its screen).
        rig.manager.want(Want.UI)
        advanceTimeBy(3_000)
        assertEquals(30, store.clips.get("another-camera")?.clips?.size)
        rig.fake.revokeFromCamera(other.credentials.kid)
        advanceTimeBy(3_000)
        assertTrue(assertIs<ConnectionState.Disconnected>(rig.manager.connection.value).needsPairing)
        assertNull(store.clips.get("another-camera"))
        assertEquals(emptyList(), dir.walk().filter { it.isFile }.toList())
    }

    @Test
    fun theViewerShowsTheKeptPicturesWithoutTheCamera() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, listOf(clip(0)))
        val store = store(rig, camera, dir())
        store.setForeground(true)
        advanceTimeBy(1_000)
        rig.manager.disconnectNow()
        advanceTimeBy(1_000)
        val asked = camera.pictures.size
        val vm = ViewerViewModel(clip(0).id, camera, rig.manager, null, library = store)
        advanceTimeBy(1_000)
        assertNotNull(vm.ui.value.front)
        assertEquals(clip(0).id, vm.ui.value.clip?.id, "with what the phone knows of the clip")
        assertNotNull(vm.ui.value.offline)
        assertEquals(asked, camera.pictures.size)
    }

    @Test
    fun theViewerAsksAgainWhenTheLinkDropsForAMoment() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, listOf(clip(0)))
        camera.fails = CameraApiException(ErrorCodes.NOT_CONNECTED, "Peer disconnected")
        val vm = ViewerViewModel(clip(0).id, camera, rig.manager, null)
        advanceTimeBy(4_000)
        assertNull(vm.ui.value.clip)
        assertTrue(vm.ui.value.retrying)
        assertNull(vm.ui.value.message, "no error code")
        assertTrue(camera.asked.size in 3..5, "${camera.asked.size} tries in 4 s")
        // The session never stopped counting as connected.
        camera.fails = null
        advanceTimeBy(5_000)
        assertEquals(clip(0).id, vm.ui.value.clip?.id)
        assertNotNull(vm.ui.value.front)
        assertFalse(vm.ui.value.retrying)
        val asked = camera.asked.size
        advanceTimeBy(60_000)
        assertEquals(asked, camera.asked.size, "once answered, no more")
    }

    @Test
    fun theViewerDropsAKeptClipTheCameraNoLongerHas() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, listOf(clip(0), clip(1)))
        val store = store(rig, camera, dir())
        store.setForeground(true)
        advanceTimeBy(1_000)
        camera.clips = listOf(clip(0))
        val vm = ViewerViewModel(clip(1).id, camera, rig.manager, null, library = store)
        advanceTimeBy(1_000)
        assertNull(vm.ui.value.clip)
        assertTrue(vm.ui.value.gone)
    }

    @Test
    fun theViewerStepsToTheClipsBesideIt() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, listOf(clip(0), clip(1), clip(2)))
        val vm = ViewerViewModel(clip(1).id, camera, rig.manager, null)
        advanceTimeBy(1_000)
        assertEquals(clip(0).id, vm.ui.value.next?.id, "recorded after it")
        assertEquals(clip(2).id, vm.ui.value.previous?.id)
        val asked = camera.asked.size

        vm.step(later = true)
        assertEquals(clip(0).id, vm.ui.value.clip?.id, "at once")
        assertNull(vm.ui.value.playback, "nothing played")
        advanceTimeBy(1_000)
        assertEquals(clip(0).files[0].path, vm.ui.value.front?.decodeToString())
        assertNull(vm.ui.value.next)
        assertEquals(clip(1).id, vm.ui.value.previous?.id)
        assertEquals(asked, camera.asked.size, "the list is known already")
        vm.step(later = true)
        assertEquals(clip(0).id, vm.ui.value.clip?.id, "the newest: stays")

        vm.step(later = false)
        vm.step(later = false)
        advanceTimeBy(1_000)
        assertEquals(clip(2).id, vm.ui.value.clip?.id)
        assertEquals(clip(2).files[0].path, vm.ui.value.front?.decodeToString(), "not the picture of the one skipped")
        assertNull(vm.ui.value.previous)
    }

    @Test
    fun theViewerStepsPastTheEndOfAPage() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, (0 until 450).map { clip(it) })
        val vm = ViewerViewModel(clip(198).id, camera, rig.manager, null)
        advanceTimeBy(1_000)
        for (n in 199..201) {
            // The last of a page: the one before it is on the next.
            assertEquals(clip(n).id, vm.ui.value.previous?.id)
            vm.step(later = false)
            advanceTimeBy(1_000)
            assertEquals(clip(n).id, vm.ui.value.clip?.id)
        }
        assertEquals(clip(200).id, vm.ui.value.next?.id)
    }

    @Test
    fun picturesAreFetchedAheadOnlyWhileTheScreenIsOpen() = runTest {
        val rig = connected()
        val camera = ListCamera(rig, (0 until 400).map { clip(it) })
        val vm = library(rig, camera, thumbs = thumbs(rig, camera))
        advanceTimeBy(1_000)
        assertEquals(0, camera.pictures.size)
        vm.setOnScreen(true)
        advanceTimeBy(1_000)
        assertEquals((0 until 300).map { clip(it).files[0].path }, camera.pictures, "newest first, a few hundred")
        vm.setOnScreen(false)
        vm.setOnScreen(true)
        advanceTimeBy(1_000)
        assertEquals(300, camera.pictures.size, "each once")
    }
}
