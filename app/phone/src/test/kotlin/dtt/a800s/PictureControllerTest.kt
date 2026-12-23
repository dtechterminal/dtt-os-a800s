package dtt.a800s

import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.Feature
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.connection.Want
import dtt.a800s.live.LiveFrameSink
import dtt.a800s.ui.home.PictureController
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** UI-10 lifecycle on Home, against the simulated camera. */
@OptIn(ExperimentalCoroutinesApi::class)
class PictureControllerTest {

    private suspend fun TestScope.connected(): Pair<TestRig, PictureController> {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        val pc = PictureController(rig.manager, rig.fake, backgroundScope, { testScheduler.currentTime })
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
    fun homeLeavesTheSecondSlotAloneWhileTheCarShowsTheCamera() = runTest {
        val (rig, _) = connected()
        val car = MutableStateFlow(1)
        val pc = PictureController(rig.manager, rig.fake, backgroundScope, { testScheduler.currentTime }, car)
        pc.start()
        pc.setForeground(true)
        advanceTimeBy(60_000)
        assertEquals(0, rig.fake.liveViewerCount, "no live view without a tap")
        assertEquals(PictureRules.Mode.STILL, pc.picture.value.mode, "stills go on")
        pc.setLiveTapped(true)
        advanceTimeBy(200)
        assertEquals(1, rig.fake.liveViewerCount, "a tap still starts it")
        pc.setLiveTapped(false)
        runCurrent()
        assertEquals(0, rig.fake.liveViewerCount)
        // The car view closes: the dwell counts from here.
        car.value = 0
        advanceTimeBy(7_500)
        assertEquals(0, rig.fake.liveViewerCount)
        advanceTimeBy(1_000)
        assertEquals(1, rig.fake.liveViewerCount)
    }

    @Test
    fun aCarViewThatOpensEndsAHomeStreamNobodyAskedFor() = runTest {
        val (rig, _) = connected()
        val car = MutableStateFlow(0)
        val pc = PictureController(rig.manager, rig.fake, backgroundScope, { testScheduler.currentTime }, car)
        pc.start()
        pc.setForeground(true)
        advanceTimeBy(9_000)
        assertEquals(1, rig.fake.liveViewerCount)
        car.value = 1
        runCurrent()
        assertEquals(0, rig.fake.liveViewerCount)
        assertEquals(PictureRules.Mode.STILL, pc.picture.value.mode)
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

    /** A camera's stream (API §7): Meta, Init, then fMP4 fragments; never JPEG. */
    private class CameraVideo(private val fake: CameraRepository, private val fragments: Int) : CameraRepository by fake {
        override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
            emit(LiveFrame.Meta("avc1.4d001f", 1280, 720, "h264"))
            emit(LiveFrame.Init(byteArrayOf(1)))
            repeat(fragments) { emit(LiveFrame.Media(byteArrayOf(2, it.toByte()), keyFrame = it == 0)); kotlinx.coroutines.delay(33) }
            emit(LiveFrame.End("heat", "too hot"))
        }
    }

    private class Recorder : LiveFrameSink {
        val frames = mutableListOf<LiveFrame>()
        var stopped = 0
        override fun onFrame(frame: LiveFrame) { frames += frame }
        override fun stop() { stopped++ }
    }

    @Test
    fun cameraVideoGoesToTheDecoderNotTheJpegPicture() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        val pc = PictureController(rig.manager, CameraVideo(rig.fake, fragments = 30), backgroundScope, { testScheduler.currentTime })
        pc.start()
        pc.setForeground(true)
        pc.setLiveTapped(true)
        advanceTimeBy(200)
        assertEquals(PictureRules.Mode.LIVE, pc.picture.value.mode)
        assertTrue(pc.picture.value.video, "a camera stream is shown as video")
        // A surface that appears mid-stream gets Meta and Init first, then the fragments.
        val sink = Recorder()
        pc.attachVideo(sink)
        assertIs<LiveFrame.Meta>(sink.frames[0])
        assertIs<LiveFrame.Init>(sink.frames[1])
        advanceTimeBy(300)
        assertTrue(sink.frames.drop(2).all { it is LiveFrame.Media } && sink.frames.size > 4, "fragments: ${sink.frames.size}")
        val front = pc.picture.value.front
        assertTrue(front == null || front.size != 2, "fMP4 never reaches the JPEG picture")
        advanceTimeBy(1_500) // the camera ends the stream for heat: back to stills
        assertTrue(sink.stopped >= 1)
        assertFalse(pc.picture.value.video)
        pc.attachVideo(null)
    }

    @Test
    fun aHomeStreamThatGoesQuietIsMarkedAndThenOpenedAgain() = runTest {
        val (rig, _) = connected()
        var opens = 0
        val repo = object : CameraRepository by rig.fake {
            override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
                opens++
                emit(LiveFrame.Meta("avc1.4d001f", 1280, 720, "h264"))
                emit(LiveFrame.Init(byteArrayOf(1)))
                emit(LiveFrame.Media(byteArrayOf(2), keyFrame = true))
                if (opens == 1) kotlinx.coroutines.awaitCancellation()
                while (true) { emit(LiveFrame.Media(byteArrayOf(3), keyFrame = false)); kotlinx.coroutines.delay(33) }
            }
        }
        val pc = PictureController(rig.manager, repo, backgroundScope, { testScheduler.currentTime })
        pc.start()
        pc.setForeground(true)
        pc.setLiveTapped(true)
        advanceTimeBy(1_000)
        assertTrue(pc.picture.value.video)
        assertNull(pc.picture.value.note)
        advanceTimeBy(1_000)
        assertEquals("Waiting for the camera…", pc.picture.value.note)
        assertEquals(1, opens)
        advanceTimeBy(5_500) // ended after 6 s, opened again 1 s later
        assertEquals(2, opens)
        assertTrue(pc.picture.value.video)
        assertNull(pc.picture.value.note)
    }

    @Test
    fun aRearStillFromAnEarlierBootIsDroppedWhenTheCameraReportsNoRear() = runTest {
        // A52, run 3: a recorderd switch boot (stills, rear stream), then back on cardv (no stills,
        // rear not connected). Home kept the switch boot's rear inset while Health said no rear.
        val (rig, pc) = connected()
        pc.setForeground(true)
        advanceTimeBy(1_000)
        assertNotNull(pc.picture.value.rear, "the switch boot's rear still")
        assertTrue(pc.picture.value.rearAvailable)
        rig.manager.release(Want.UI)
        advanceTimeBy(20_000)
        // The camera comes back as a cardv boot: no stills, no rear camera.
        rig.fake.features = Feature.entries.toSet() - Feature.STILL
        rig.fake.setRearCamera(FeedState.ABSENT)
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        assertEquals(FeedState.ABSENT, rig.manager.state.value!!.cameras[CameraSide.REAR]?.state)
        assertNull(pc.picture.value.rear, "no stale rear inset")
        assertFalse(pc.picture.value.rearAvailable)
        rig.manager.release(Want.UI)
    }

    @Test
    fun theRearInsetFollowsTheCamerasSectionWhileConnected() = runTest {
        val (rig, pc) = connected()
        pc.setForeground(true)
        advanceTimeBy(1_000)
        assertNotNull(pc.picture.value.rear)
        val requests = rig.fake.stillRequests
        rig.fake.setRearCamera(FeedState.ABSENT)
        advanceTimeBy(100)
        assertNull(pc.picture.value.rear)
        assertFalse(pc.picture.value.rearAvailable)
        advanceTimeBy(3_100) // one more still round, under the 8 s dwell
        assertEquals(1, rig.fake.stillRequests - requests, "the front still only")
        rig.fake.setRearCamera(FeedState.OK)
        advanceTimeBy(3_100)
        assertEquals(PictureRules.Mode.STILL, pc.picture.value.mode)
        assertNotNull(pc.picture.value.rear, "back once the camera reports it")
        rig.manager.release(Want.UI)
    }
}
