package dtt.a800s.library

import dtt.a800s.TestRig
import dtt.a800s.ZONE
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.GpsLog
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.connection.Want
import dtt.a800s.ui.library.ClipListCache
import dtt.a800s.ui.library.LibraryFilter
import dtt.a800s.ui.library.LibraryViewModel
import dtt.a800s.ui.library.PickedPlace
import dtt.a800s.ui.library.PlacePickViewModel
import dtt.a800s.ui.library.placeText
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.time.Instant
import java.time.LocalDate
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** A place picked on the map leaves the clips recorded near it in Library. */
@OptIn(ExperimentalCoroutinesApi::class)
class PlacePickTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    /** Ten clips of a minute each, and a made-up drive east along 10° N through all of them: 0.0001° (about 11 m) a second. */
    private class DriveCamera(rig: TestRig, val list: ListCamera) : CameraRepository by list {
        val startS = list.clips.minOf { it.localTime }.atZone(ZONE).toEpochSecond()
        override suspend fun gpsLogs() = listOf(GpsLog("GPSData000001.txt", 1_000, Instant.ofEpochSecond(startS + 600)))
        override suspend fun gpsTrack(name: String) =
            List(601) { GpsLines.Line.Point(startS + it, 10.0, 20.0 + it * 0.0001, 40.0, 90.0, emptyList(), null) }
    }

    private class Open(val picked: MutableStateFlow<PickedPlace?>, val library: LibraryViewModel, val pick: PlacePickViewModel) {
        val shown: List<String> get() = library.ui.value.groups.flatMap { it.clips }.map { it.id }
    }

    private suspend fun TestScope.open(clips: List<Clip>): Open {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        val camera = DriveCamera(rig, ListCamera(rig, clips))
        val trips = TripsRepository(camera, rig.manager, backgroundScope)
        trips.trips()
        val cache = ClipListCache()
        val picked = MutableStateFlow<PickedPlace?>(null)
        val library = LibraryViewModel(
            null, camera, rig.manager, trips, null, cache, { ZONE }, { LocalDate.of(2026, 12, 17) }, rig.clock, { null }, Dispatchers.Main, picked = picked,
        )
        advanceTimeBy(1_000)
        val pick = PlacePickViewModel(trips, rig.manager, cache, picked, { ZONE }, Dispatchers.Main)
        advanceTimeBy(200)
        return Open(picked, library, pick)
    }

    /** Clip 0 is the newest: the drive's minute 9. */
    private fun minutes() = (0 until 10).map { clip(it) }

    @Test
    fun theClipsNearThePlaceShowAndTheCrossBringsAllBack() = runTest {
        val clips = minutes()
        val o = open(clips)
        assertEquals(10, o.shown.size)
        // 270 s into the drive, a little off the road: in the middle of the drive's minute 4.
        o.pick.tap(10.0003, 20.027, metresPerDp = 3.0)
        advanceTimeBy(200)
        val ui = o.pick.ui.value
        assertEquals(10.0, assertNotNull(ui.place).lat, "on the road")
        assertEquals(1, ui.clips)
        assertEquals("1 clip within 250 m, on 1 day.", placeText(ui))
        assertNull(o.picked.value, "Library stays as it is until Show")
        o.pick.show()
        advanceTimeBy(200)
        assertEquals(listOf(clips[5].id), o.shown)
        o.library.setFilter(LibraryFilter.PHOTOS)
        advanceTimeBy(200)
        assertTrue(o.shown.isEmpty(), "both filters count")
        o.library.setFilter(LibraryFilter.ALL)
        o.library.clearPlace()
        advanceTimeBy(200)
        assertEquals(10, o.shown.size)
        assertNull(o.library.ui.value.near)
    }

    @Test
    fun theDistanceCountsAgainAndTheSamePlaceDoesNot() = runTest {
        val o = open(minutes())
        o.pick.tap(10.0, 20.027, 3.0)
        advanceTimeBy(200)
        assertEquals(1, o.pick.ui.value.clips)
        o.pick.tap(10.0, 20.027, 3.0)
        advanceTimeBy(200)
        assertEquals(1, o.pick.ui.value.clips, "not left at counting")
        o.pick.setRadius(500)
        advanceTimeBy(200)
        assertEquals(3, o.pick.ui.value.clips)
        o.pick.tap(11.0, 20.027, 3.0)
        advanceTimeBy(200)
        assertEquals(0, o.pick.ui.value.clips)
        assertEquals("No clips within 500 m. Try a place on a line or a ring.", placeText(o.pick.ui.value))
    }

    @Test
    fun aPhotoIsNearWhereItWasTaken() = runTest {
        val clips = minutes()
        val photo = clip(5, null).copy(id = "Photo/P", category = ClipCategory.PHOTO)
        val o = open(clips + photo)
        // The photo's moment is the start of its minute: 240 s into the drive.
        o.pick.tap(10.0, 20.024, 3.0)
        o.pick.setRadius(100)
        o.pick.show()
        advanceTimeBy(200)
        assertTrue("Photo/P" in o.shown)
    }
}
