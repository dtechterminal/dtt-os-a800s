package dtt.a800s

import android.content.ContextWrapper
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.GpsLog
import dtt.a800s.camera.MomentAck
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.ui.common.DeviceFiles
import dtt.a800s.ui.library.ViewerViewModel
import dtt.a800s.ui.trips.TripsRepository
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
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
import java.io.IOException
import java.nio.file.Files
import java.time.Instant
import java.time.ZoneId
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The Viewer: where a clip was recorded, which moment Lock marks, and the Incident pack's file. */
@OptIn(ExperimentalCoroutinesApi::class)
class ViewerPlaceTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private suspend fun TestScope.connected(): TestRig {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        return rig
    }

    /** One GPS log with a fix a second, 10 m apart, from [start]: it grows as the test sets [until]. */
    private class GrowingLog(rig: TestRig, val start: Long, var until: Long) : CameraRepository by rig.fake {
        var listed = 0
        var fetched = 0
        var fails = false
        override suspend fun gpsLogs(): List<GpsLog> {
            listed++
            if (fails) throw dtt.a800s.camera.CameraApiException("timeout", "no answer")
            return listOf(GpsLog("GPSData000001.txt", (until - start) * 60, Instant.ofEpochSecond(until)))
        }
        override suspend fun gpsTrack(name: String): List<GpsLines.Line.Point> {
            fetched++
            return (start..until).map { t -> GpsLines.Line.Point(t, 52.0 + (t - start) * 0.00009, 13.0, 36.0, 0.0, emptyList(), null) }
        }
    }

    /**
     * The session with its connection as it is now. The trips are worked out on another thread,
     * and the test's time runs on meanwhile: a reconnect in it would drop what is known.
     */
    private class Steady(inner: CameraSession) : CameraSession by inner {
        override val connection: StateFlow<ConnectionState> = MutableStateFlow(inner.connection.value)
    }

    @Test
    fun aClipLaterThanTheKnownTripsIsNotShownParkedAtTheirEnd() = runTest {
        val rig = connected()
        val now0 = T0.epochSecond
        var now = T0
        val log = GrowingLog(rig, now0 - 1_200, now0)
        val trips = TripsRepository(log, Steady(rig.manager), backgroundScope, clock = { now })
        runCurrent() // its look at the connection, which drops what is known, comes before the first read
        assertEquals(1, trips.trips().size)

        // Half an hour later, driving on: an impact clip of the last minute. The logs can't be read again.
        now = T0.plusSeconds(1_800)
        val from = now.epochSecond - 60
        log.fails = true
        assertFailsWith<dtt.a800s.camera.CameraApiException> { trips.placeOf(from, from + 50, parked = false) }
        assertNull(trips.placeOf(from, from + 50, parked = false), "the known trips say nothing about it")
        assertEquals(2, log.listed, "at most once a minute")

        // Read again, but the log has not grown to the clip (no GPS there): still not Parked.
        log.fails = false
        now = now.plusSeconds(61)
        assertNull(trips.placeOf(from, from + 50, parked = false))
        assertEquals(1, log.fetched, "an unchanged log is not fetched again")

        // The log has reached a later clip: on the drive, where the car was.
        now = now.plusSeconds(61)
        log.until = now.epochSecond
        val place = assertNotNull(trips.placeOf(now.epochSecond - 30, now.epochSecond, parked = false))
        assertFalse(place.parked)
        assertEquals(4, log.listed)
        assertEquals(2, log.fetched)
        assertEquals(1, trips.trips().size)
        assertEquals(4, log.listed, "the trips are the ones just worked out")
    }

    @Test
    fun parkedNeedsLogsReadAfterTheClip() = runTest {
        val rig = connected()
        val end = T0.epochSecond - 3_600
        var now = T0
        val log = GrowingLog(rig, end - 1_200, end)
        val trips = TripsRepository(log, Steady(rig.manager), backgroundScope, clock = { now })
        runCurrent() // its look at the connection, which drops what is known, comes before the first read
        // Parking mode after the drive, the GPS off: where the drive ended.
        assertEquals(true, trips.placeOf(T0.epochSecond - 600, T0.epochSecond - 570, parked = true)?.parked)
        assertNull(trips.placeOf(T0.epochSecond - 600, T0.epochSecond - 570, parked = false), "no fix since: nobody knows")
        // A parking clip after the last read, within the minute: unknown, not a guess.
        now = T0.plusSeconds(20)
        assertNotNull(trips.placeOf(T0.epochSecond + 5, T0.epochSecond + 15, parked = true), "the first later clip reads the logs again")
        now = T0.plusSeconds(40)
        assertNull(trips.placeOf(T0.epochSecond + 25, T0.epochSecond + 35, parked = true))
        assertEquals(2, log.listed)
    }

    @Test
    fun theThumbnailsDoNotWaitForTheGpsLog() = runTest {
        val rig = connected()
        val asked = CountDownLatch(1)
        val never = CompletableDeferred<Unit>()
        val slow = object : CameraRepository by rig.fake {
            override suspend fun gpsLogs(): List<GpsLog> { asked.countDown(); never.await(); return emptyList() }
        }
        val clip = rig.fake.files(FileQuery(limit = 50)).items.first { c -> c.files.any { it.thumb } }
        val vm = ViewerViewModel(clip.id, slow, rig.manager, null, TripsRepository(slow, rig.manager, backgroundScope), { ZONE })
        advanceTimeBy(1_000)
        assertNotNull(vm.ui.value.front)
        assertNull(vm.ui.value.place)
        assertFalse(vm.ui.value.noPlace, "not known yet: the page must not say there is none")
        // The trips are worked out on another thread: it must be waiting there, not still on its way, when the test ends.
        assertTrue(asked.await(10, TimeUnit.SECONDS), "the logs are asked for after the thumbnails")
    }

    /** The session with the camera's own zone, as when the phone's changed after the camera was told. */
    private class Zoned(private val inner: CameraSession, offsetS: Int) : CameraSession by inner {
        override val state: StateFlow<CameraState?> =
            MutableStateFlow(inner.state.value!!.let { it.copy(device = it.device!!.copy(utcOffsetS = offsetS)) })
    }

    @Test
    fun lockMarksTheClipInTheCamerasZone() = runTest {
        val rig = connected()
        val marked = mutableListOf<Instant?>()
        val repo = object : CameraRepository by rig.fake {
            override suspend fun markMoment(at: Instant?, preS: Int, postS: Int): MomentAck { marked += at; return MomentAck(1, true) }
        }
        val clip: Clip = rig.fake.files(FileQuery(category = ClipCategory.NORMAL, limit = 1)).items.single()
        // The camera names clips at +05:30; the phone is in Los Angeles, 13.5 h behind.
        val vm = ViewerViewModel(clip.id, repo, Zoned(rig.manager, 19_800), null, phoneZone = { ZoneId.of("America/Los_Angeles") }, clock = rig.clock)
        advanceTimeBy(1_000)
        vm.lock()
        advanceTimeBy(100)
        val start = clip.localTime.atZone(ZONE).toInstant()
        val at = assertNotNull(marked.single())
        assertTrue(at in start..start.plusSeconds((clip.durationS ?: 60.0).toLong()), "$at is in the clip from $start")
        assertTrue(at <= rig.clock(), "never a moment to come")
    }

    @Test
    fun theZoneOfAClip() {
        val berlin = ZoneId.of("Europe/Berlin")
        val winter = Instant.parse("2026-12-20T10:00:00Z")
        assertEquals(berlin, ViewerViewModel.zoneOf(3_600, berlin, winter), "same offset now: the phone's rules, also for last summer's clips")
        assertEquals(19_800, ViewerViewModel.zoneOf(19_800, berlin, winter).rules.getOffset(winter).totalSeconds)
        assertEquals(berlin, ViewerViewModel.zoneOf(null, berlin, winter))
        assertEquals(berlin, ViewerViewModel.zoneOf(1_000_000, berlin, winter), "not an offset at all")
    }

    @Test
    fun theIncidentPackOfARealClipIdIsWrittenAndShared() = runTest {
        val rig = connected()
        val cache = Files.createTempDirectory("packs").toFile()
        val files = DeviceFiles(object : ContextWrapper(null) { override fun getCacheDir(): File = cache })
        val clip = rig.fake.files(FileQuery(limit = 50)).items.first { it.hashed }
        // The camera's ids are `<Category>/<name>` (API §8.1).
        val id = "Event/EV20261217-101642-000201"
        val repo = object : CameraRepository by rig.fake {
            override suspend fun files(query: FileQuery) = rig.fake.files(query).let { p -> p.copy(items = p.items.map { if (it.id == clip.id) it.copy(id = id) else it }) }
            override suspend fun buildIncidentPack(clipIds: List<String>, sink: dtt.a800s.camera.ByteSink): dtt.a800s.camera.IncidentPack {
                assertEquals(listOf(id), clipIds)
                return try {
                    rig.fake.buildIncidentPack(listOf(clip.id), sink)
                } catch (e: IOException) {
                    throw dtt.a800s.camera.CameraApiException("io_error", e.message.orEmpty())
                }
            }
        }
        val vm = ViewerViewModel(id, repo, rig.manager, files)
        advanceTimeBy(1_000)
        assertEquals(id, vm.ui.value.clip?.id)
        vm.incidentPack()
        advanceTimeBy(1_000)
        assertNull(vm.ui.value.message)
        assertNotNull(vm.ui.value.pack)
        val pack = File(cache, "packs").listFiles()!!.single()
        assertEquals("incident-Event-EV20261217-101642-000201.zip", pack.name)
        assertTrue(pack.length() > 0)
        assertEquals("incident-..-..-x.zip", ViewerViewModel.packName("../../x"), "one name, not a path")
    }
}
