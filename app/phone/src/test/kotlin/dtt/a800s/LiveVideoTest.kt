package dtt.a800s

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.Still
import dtt.a800s.camera.StillSize
import dtt.a800s.car.RearViewPolicy
import dtt.a800s.connection.Want
import dtt.a800s.live.LiveFrameSink
import dtt.a800s.live.play
import dtt.a800s.ui.live.LiveVideo
import dtt.a800s.ui.live.LiveViewModel
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.FlowCollector
import kotlinx.coroutines.flow.flow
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
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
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

    // ---- the Live screen keeps itself going ----

    /** Each open of the stream runs the next of [streams]; the last one repeats. Stills come from [picture]. */
    private class Script(
        private val rig: TestRig,
        private vararg val streams: suspend FlowCollector<LiveFrame>.() -> Unit,
    ) : CameraRepository by rig.fake {
        var opens = 0
        var stills = 0
        var picture: suspend (CameraSide) -> Still = { Still.Frame(byteArrayOf(it.ordinal.toByte()), "e", T0, 3) }
        override fun live(camera: CameraSide): Flow<LiveFrame> = flow { streams[minOf(opens++, streams.size - 1)]() }
        override suspend fun still(camera: CameraSide, size: StillSize, ifNoneMatch: String?): Still {
            stills++
            return picture(camera)
        }
    }

    private val plays: suspend FlowCollector<LiveFrame>.() -> Unit = {
        start()
        while (true) { emit(LiveFrame.Media(byteArrayOf(3), keyFrame = false)); delay(40) }
    }

    private suspend fun FlowCollector<LiveFrame>.start() {
        emit(LiveFrame.Meta("avc1.640028", 640, 360, "h264"))
        emit(LiveFrame.Init(byteArrayOf(1)))
        emit(LiveFrame.Media(byteArrayOf(2), keyFrame = true))
    }

    private fun fails(code: String): suspend FlowCollector<LiveFrame>.() -> Unit = { throw CameraApiException(code, "refused", 503) }

    /** The Live screen in front, connected, on [repo]. */
    private suspend fun TestScope.live(rig: TestRig, repo: CameraRepository): LiveViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        rig.pairDirectly()
        val vm = LiveViewModel(rig.manager, repo)
        rig.manager.want(Want.UI)
        vm.setForeground(true)
        return vm
    }

    @Test
    fun aRefusedStreamIsTriedAgainByItself() = runTest {
        // Android Auto and a browser hold the two slots, then one goes. It used to stay refused
        // until the owner left the screen.
        val rig = TestRig(this)
        val full = fails(ErrorCodes.TOO_MANY_VIEWERS)
        val repo = Script(rig, full, full, plays)
        val vm = live(rig, repo)
        advanceTimeBy(1_000) // one quick try, then the camera is really full
        assertEquals(2, repo.opens)
        assertEquals("Two viewers are already watching live (Android Auto counts)", vm.ui.value.note)
        assertFalse(vm.ui.value.streaming)
        advanceTimeBy(5_000)
        assertEquals(3, repo.opens)
        assertTrue(vm.ui.value.streaming)
        assertNull(vm.ui.value.note)
        vm.setForeground(false)
        runCurrent()
    }

    @Test
    fun aSwapWithTheOtherSlotInTheCarWaitsForItsOwnSlot() = runTest {
        // The car has the other slot, and the camera has not yet noticed that this phone closed
        // the front camera's stream when the rear one is asked for.
        val rig = TestRig(this)
        val repo = Script(rig, plays, fails(ErrorCodes.TOO_MANY_VIEWERS), plays)
        val vm = live(rig, repo)
        val notes = mutableListOf<String?>()
        backgroundScope.launch { vm.ui.collect { notes += it.note } }
        advanceTimeBy(1_000)
        assertTrue(vm.ui.value.streaming)
        vm.swap()
        advanceTimeBy(1_000)
        assertEquals(3, repo.opens)
        assertEquals(CameraSide.REAR, vm.ui.value.main)
        assertTrue(vm.ui.value.streaming, "back within a second")
        assertTrue(notes.none { it?.contains("viewers") == true }, "only the car is watching: $notes")
        vm.setForeground(false)
        runCurrent()
    }

    @Test
    fun aBrokenLinkIsTriedAgainAndTheNoteDoesNotBlink() = runTest {
        // camweb restarts: refused a few times while the Wi-Fi stays up.
        val rig = TestRig(this)
        val lost = fails(ErrorCodes.NOT_CONNECTED)
        val repo = Script(rig, lost, lost, lost, plays)
        val vm = live(rig, repo)
        val notes = mutableListOf<String?>()
        backgroundScope.launch { vm.ui.collect { if (notes.lastOrNull() != it.note) notes += it.note } }
        advanceTimeBy(5_000) // 0.5 + 1 + 2 s
        assertEquals(4, repo.opens)
        assertTrue(vm.ui.value.streaming)
        assertEquals(listOf("Lost the connection to the camera · reconnecting", null), notes.dropWhile { it == null })
        assertEquals(1, repo.stills, "a retry does not ask for another still of the other camera")
        vm.setForeground(false)
        runCurrent()
    }

    @Test
    fun anUnpairedPhoneIsNotTriedAgain() = runTest {
        val rig = TestRig(this)
        val repo = Script(rig, fails(ErrorCodes.REVOKED))
        val vm = live(rig, repo)
        advanceTimeBy(60_000)
        assertEquals(1, repo.opens)
        assertEquals("This phone was unpaired from the camera", vm.ui.value.note)
        vm.setForeground(false)
        runCurrent()
    }

    @Test
    fun aStreamThatGoesQuietIsMarkedAndThenOpenedAgain() = runTest {
        // The link died without closing: core's read only gives up after 40 s.
        val rig = TestRig(this)
        val repo = Script(rig, { start(); awaitCancellation() }, plays)
        val vm = live(rig, repo)
        advanceTimeBy(1_000)
        assertTrue(vm.ui.value.streaming)
        assertNull(vm.ui.value.note)
        advanceTimeBy(1_500)
        assertEquals(RearViewPolicy.WAITING, vm.ui.value.note, "the picture is not current")
        assertEquals(1, repo.opens)
        advanceTimeBy(5_000) // ended after 6 s, tried again 0.5 s later
        assertEquals(2, repo.opens)
        assertTrue(vm.ui.value.streaming)
        assertNull(vm.ui.value.note)
        vm.setForeground(false)
        runCurrent()
    }

    @Test
    fun theVideoDoesNotWaitForTheStillOfTheOtherCamera() = runTest {
        val rig = TestRig(this)
        val repo = Script(rig, plays)
        val answers = mutableMapOf<CameraSide, CompletableDeferred<Still>>()
        repo.picture = { s -> CompletableDeferred<Still>().also { answers[s] = it }.await() }
        val vm = live(rig, repo)
        advanceTimeBy(500)
        assertTrue(vm.ui.value.streaming, "live while the still hangs")
        answers.getValue(CameraSide.REAR).complete(Still.Frame(byteArrayOf(7), "e", T0, 3))
        runCurrent()
        assertContentEquals(byteArrayOf(7), vm.ui.value.pipFrame)
        // Swapped before the still came: it would show the main camera in the small picture.
        vm.swap()
        advanceTimeBy(500)
        val late = answers.getValue(CameraSide.FRONT)
        vm.swap()
        late.complete(Still.Frame(byteArrayOf(8), "e", T0, 3))
        advanceTimeBy(500)
        assertContentEquals(byteArrayOf(7), vm.ui.value.pipFrame)
        vm.setForeground(false)
        runCurrent()
    }

    @Test
    fun aDecoderThatGaveUpIsNotCalledLive() = runTest {
        val rig = TestRig(this)
        val vm = live(rig, Script(rig, plays))
        advanceTimeBy(500)
        assertTrue(vm.ui.value.streaming)
        vm.videoFailed("Live video stopped: the decoder failed")
        advanceTimeBy(1_000) // frames keep coming
        assertFalse(vm.ui.value.streaming)
        assertEquals("Live video stopped: the decoder failed", vm.ui.value.note)
        vm.attachVideo(Recorder()) // a new surface, a new decoder
        advanceTimeBy(100)
        assertTrue(vm.ui.value.streaming)
        assertNull(vm.ui.value.note)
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
