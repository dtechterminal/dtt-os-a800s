package dtt.a800s

import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.connection.Want
import dtt.a800s.ui.home.PictureController
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

/** UI-10 lifecycle on Home, against the simulated camera. */
@OptIn(ExperimentalCoroutinesApi::class)
class PictureControllerTest {

    private suspend fun TestScope.connected(): Pair<TestRig, PictureController> {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        val pc = PictureController(rig.manager, rig.fake, backgroundScope) { testScheduler.currentTime }
        pc.start()
        return rig to pc
    }

    @Test
    fun stillsRefreshWhileVisible() = runTest {
        val (rig, pc) = connected()
        pc.setForeground(true)
        runCurrent()
        val start = rig.fake.stillRequests
        advanceTimeBy(6_500) // under the 8 s dwell
        val n = rig.fake.stillRequests - start
        assertEquals(PictureRules.Mode.STILL, pc.picture.value.mode)
        assertNotNull(pc.picture.value.front)
        // Front and rear each refresh every ~3 s: three rounds in 6.5 s.
        assertTrue(n in 4..8, "still requests in 6.5 s: $n")
    }

    @Test
    fun nothingRunsInTheBackground() = runTest {
        val (rig, pc) = connected()
        pc.setForeground(false)
        runCurrent()
        val start = rig.fake.stillRequests
        advanceTimeBy(30_000)
        assertEquals(start, rig.fake.stillRequests)
        assertEquals(0, rig.fake.liveViewerCount)
        assertEquals(PictureRules.Mode.OFF, pc.picture.value.mode)
    }

    @Test
    fun raisedSheetStopsThePicture() = runTest {
        val (rig, pc) = connected()
        pc.setForeground(true)
        advanceTimeBy(1_000)
        pc.setSheetRaised(true)
        runCurrent()
        val start = rig.fake.stillRequests
        advanceTimeBy(20_000)
        assertEquals(start, rig.fake.stillRequests)
        assertEquals(0, rig.fake.liveViewerCount)
        assertEquals(PictureRules.Mode.OFF, pc.picture.value.mode)
    }

    @Test
    fun liveStartsAfterEightSecondsOfViewAndStopsWhenTheSheetRises() = runTest {
        val (rig, pc) = connected()
        pc.setForeground(true)
        advanceTimeBy(7_500)
        assertEquals(0, rig.fake.liveViewerCount, "stills before the dwell")
        advanceTimeBy(1_000)
        assertEquals(PictureRules.Mode.LIVE, pc.picture.value.mode)
        assertEquals(1, rig.fake.liveViewerCount)
        pc.setSheetRaised(true)
        runCurrent()
        assertEquals(0, rig.fake.liveViewerCount, "live stops when the sheet is raised")
    }

    @Test
    fun tapStartsLiveAtOnce() = runTest {
        val (rig, pc) = connected()
        pc.setForeground(true)
        runCurrent()
        pc.setLiveTapped(true)
        advanceTimeBy(200)
        assertEquals(1, rig.fake.liveViewerCount)
    }

    @Test
    fun anotherScreenOnTopStopsThePicture() = runTest {
        val (rig, pc) = connected()
        pc.setForeground(true)
        pc.setLiveTapped(true)
        advanceTimeBy(200)
        pc.setOnScreen(false)
        runCurrent()
        assertEquals(0, rig.fake.liveViewerCount)
    }

    @Test
    fun heatEndsLiveAndFallsBackToStills() = runTest {
        val (rig, pc) = connected()
        pc.setForeground(true)
        pc.setLiveTapped(true)
        advanceTimeBy(500)
        assertEquals(1, rig.fake.liveViewerCount)
        rig.fake.setHeatStep(2)
        advanceTimeBy(500)
        assertEquals(0, rig.fake.liveViewerCount)
        assertEquals(PictureRules.Mode.STILL, pc.picture.value.mode)
        assertNotNull(pc.picture.value.note)
    }
}
