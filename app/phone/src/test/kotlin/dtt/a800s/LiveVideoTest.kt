package dtt.a800s

import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.LiveFrame
import dtt.a800s.connection.Want
import dtt.a800s.live.LiveFrameSink
import dtt.a800s.live.play
import dtt.a800s.ui.live.LiveVideo
import dtt.a800s.ui.live.LiveViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Live view goes to the screen's player in stream order, from a camera (fMP4) and from the simulated camera (JPEG). */
@OptIn(ExperimentalCoroutinesApi::class)
class LiveVideoTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private class Recorder : LiveFrameSink {
        val calls = mutableListOf<String>()
        override fun onFrame(frame: LiveFrame) {
            calls += when (frame) {
                is LiveFrame.Meta -> "meta:${frame.format}"
                is LiveFrame.Init -> "start:${frame.bytes.toList()}"
                is LiveFrame.Media -> "frag:${frame.bytes.toList()}:${frame.keyFrame}"
                is LiveFrame.End -> "end:${frame.code}"
            }
        }
        override fun stop() { calls += "stop" }
    }

    @Test
    fun metaInitAndFragmentsReachTheDecoder() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = TestRig(this)
        rig.pairDirectly()
        val repo = object : CameraRepository by rig.fake {
            override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
                emit(LiveFrame.Meta("avc1.640028", 640, 360, "h264"))
                emit(LiveFrame.Init(byteArrayOf(1)))
                emit(LiveFrame.Media(byteArrayOf(2), keyFrame = true))
                emit(LiveFrame.Media(byteArrayOf(3), keyFrame = false))
                awaitCancellation()
            }
        }
        val sink = Recorder()
        val vm = LiveViewModel(rig.manager, repo)
        vm.attachVideo(sink)
        rig.manager.want(Want.UI)
        vm.setForeground(true)
        advanceTimeBy(500)
        assertEquals(LiveVideo("avc1.640028", 640, 360), vm.ui.value.video)
        assertTrue(vm.ui.value.streaming)
        assertNull(vm.ui.value.note)
        assertEquals(listOf("meta:h264", "start:[1]", "frag:[2]:true", "frag:[3]:false"), sink.calls)

        // A new surface (rotation) gets Meta and Init at once; the decoder waits for a key frame.
        val again = Recorder()
        vm.attachVideo(again)
        assertEquals(listOf("meta:h264", "start:[1]"), again.calls)

        vm.setForeground(false)
        runCurrent()
        assertEquals("stop", again.calls.last(), "leaving the screen ends the stream and the decoder")
    }

    @Test
    fun theSimulatedCameraFeedsTheSamePlayerWithJpegFrames() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = TestRig(this)
        rig.pairDirectly()
        val sink = Recorder()
        val vm = LiveViewModel(rig.manager, rig.fake)
        vm.attachVideo(sink)
        rig.manager.want(Want.UI)
        vm.setForeground(true)
        advanceTimeBy(500)
        assertEquals(LiveVideo("jpeg", 640, 360), vm.ui.value.video)
        assertEquals("meta:jpeg", sink.calls.first())
        assertTrue(sink.calls.count { it.startsWith("frag:") } >= 2, sink.calls.toString())
        val late = Recorder()
        vm.attachVideo(late)
        assertEquals(2, late.calls.size, "Meta and the newest frame: ${late.calls}")
        vm.setForeground(false)
        runCurrent()
    }

    @Test
    fun playFeedsUntilTheCameraEndsTheStream() = runTest {
        val sink = Recorder()
        val end = sink.play(
            flow {
                emit(LiveFrame.Meta("jpeg", 640, 360, "jpeg"))
                emit(LiveFrame.Media(byteArrayOf(9), keyFrame = true))
                emit(LiveFrame.End("heat", "too hot"))
                emit(LiveFrame.Media(byteArrayOf(10), keyFrame = true))
            },
        )
        assertEquals("heat", end?.code)
        assertEquals(listOf("meta:jpeg", "frag:[9]:true", "end:heat", "stop"), sink.calls)
    }

    /** A37: a render time on another clock (the S23's) must not make the latency negative. */
    @Test
    fun renderTimeOnAnotherClockFallsBackToNow() {
        val now = 97_165_000_000_000L
        assertEquals(now - 30_000_000L, dtt.a800s.live.LiveClock.renderedAt(now - 30_000_000L, now), "on the same clock: kept")
        assertEquals(now, dtt.a800s.live.LiveClock.renderedAt(now - 96_994_580_000_000L, now), "27 h behind: the callback's time")
        assertEquals(now, dtt.a800s.live.LiveClock.renderedAt(now + 10_000_000_000L, now), "ahead: the callback's time")
    }
}
