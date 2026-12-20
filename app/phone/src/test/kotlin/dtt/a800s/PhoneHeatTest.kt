package dtt.a800s

import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.LiveFrame
import dtt.a800s.connection.Want
import dtt.a800s.live.DecodeMode
import dtt.a800s.live.LiveFrameSink
import dtt.a800s.live.PhoneHeatReading
import dtt.a800s.live.PhoneLiveMode
import dtt.a800s.live.ThermalPolicy
import dtt.a800s.ui.live.LiveViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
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
import kotlin.test.assertTrue

/** The phone-heat policy for the live view: thresholds, hysteresis, tap to resume, and what the view model does with it. */
@OptIn(ExperimentalCoroutinesApi::class)
class PhoneHeatTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private fun r(status: Int, headroom: Float? = null, at: Long = 0) = PhoneHeatReading(status, headroom, at)

    @Test
    fun coolReadingsStayNormal() {
        val p = ThermalPolicy()
        assertEquals(PhoneLiveMode.NORMAL, p.onReading(r(0, 0.3f)))
        assertEquals(PhoneLiveMode.NORMAL, p.onReading(r(2, null)), "moderate, no headroom estimate (NaN)")
        assertEquals(PhoneLiveMode.NORMAL, p.onReading(r(1, 0.84f)), "just under the headroom threshold")
    }

    @Test
    fun headroomOrSevereReduces() {
        assertEquals(PhoneLiveMode.REDUCED, ThermalPolicy().onReading(r(1, 0.85f)))
        assertEquals(PhoneLiveMode.REDUCED, ThermalPolicy().onReading(r(3, null)), "SEVERE without a headroom")
        assertEquals(PhoneLiveMode.REDUCED, ThermalPolicy().onReading(r(0, 1.2f)))
    }

    @Test
    fun criticalPausesAndEveryWorseStatusToo() {
        for (s in 4..6) assertEquals(PhoneLiveMode.PAUSED, ThermalPolicy().onReading(r(s)), "status $s")
    }

    @Test
    fun reducedComesBackOnlyAfterStayingCool() {
        val p = ThermalPolicy(coolDwellMs = 30_000)
        p.onReading(r(3, 0.9f, at = 0))
        assertEquals(PhoneLiveMode.REDUCED, p.onReading(r(2, 0.8f, at = 60_000)), "between the thresholds: still reduced")
        assertEquals(PhoneLiveMode.REDUCED, p.onReading(r(2, 0.6f, at = 70_000)), "cool starts the clock")
        assertEquals(PhoneLiveMode.REDUCED, p.onReading(r(1, 0.6f, at = 99_999)))
        assertEquals(PhoneLiveMode.REDUCED, p.onReading(r(3, 0.6f, at = 100_000)), "hot again resets the clock")
        assertEquals(PhoneLiveMode.REDUCED, p.onReading(r(2, 0.6f, at = 110_000)))
        assertEquals(PhoneLiveMode.REDUCED, p.onReading(r(2, 0.6f, at = 139_999)))
        assertEquals(PhoneLiveMode.NORMAL, p.onReading(r(2, 0.6f, at = 140_000)), "30 s cool")
    }

    @Test
    fun pausedGoesToReducedAfterTheDwellNotStraightToNormal() {
        val p = ThermalPolicy(coolDwellMs = 30_000)
        p.onReading(r(4, at = 0))
        assertEquals(PhoneLiveMode.PAUSED, p.onReading(r(2, at = 10_000)))
        assertEquals(PhoneLiveMode.PAUSED, p.onReading(r(4, at = 20_000)), "critical again")
        assertEquals(PhoneLiveMode.PAUSED, p.onReading(r(1, at = 30_000)))
        assertEquals(PhoneLiveMode.REDUCED, p.onReading(r(1, 0.2f, at = 60_000)))
        assertEquals(PhoneLiveMode.REDUCED, p.onReading(r(1, 0.2f, at = 70_000)), "a fresh dwell for normal")
        assertEquals(PhoneLiveMode.NORMAL, p.onReading(r(1, 0.2f, at = 100_000)))
    }

    @Test
    fun tapToResumeHoldsUntilTheStatusClimbsFurther() {
        val p = ThermalPolicy()
        p.onReading(r(4))
        assertEquals(PhoneLiveMode.REDUCED, p.resume())
        assertEquals(PhoneLiveMode.REDUCED, p.onReading(r(4, at = 5_000)), "same status: the owner's choice holds")
        assertEquals(PhoneLiveMode.PAUSED, p.onReading(r(5, at = 6_000)), "emergency: paused again")
        assertEquals(PhoneLiveMode.REDUCED, p.resume())
        p.onReading(r(2, at = 7_000))
        assertEquals(PhoneLiveMode.PAUSED, p.onReading(r(4, at = 8_000)), "after cooling below critical the override is gone")
        assertEquals(PhoneLiveMode.NORMAL, ThermalPolicy().resume(), "resume does nothing unless paused")
    }

    private class Sink : LiveFrameSink {
        val modes = mutableListOf<DecodeMode>()
        var frames = 0
        var stops = 0
        override fun onFrame(frame: LiveFrame) { frames++ }
        override fun stop() { stops++ }
        override fun setDecodeMode(mode: DecodeMode) { modes += mode }
    }

    @Test
    fun theViewModelReducesPausesAndResumesWithoutTouchingRecording() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = TestRig(this)
        rig.pairDirectly()
        var streams = 0
        val repo = object : CameraRepository by rig.fake {
            override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
                streams++
                emit(LiveFrame.Meta("avc1.640028", 640, 360, "h264"))
                emit(LiveFrame.Init(byteArrayOf(1)))
                emit(LiveFrame.Media(byteArrayOf(2), keyFrame = true))
                awaitCancellation()
            }
        }
        val heat = MutableSharedFlow<PhoneHeatReading>(extraBufferCapacity = 8)
        val vm = LiveViewModel(rig.manager, repo, heat)
        val sink = Sink()
        vm.attachVideo(sink)
        rig.manager.want(Want.UI)
        vm.setForeground(true)
        advanceTimeBy(500)
        assertTrue(vm.ui.value.streaming)
        val recording = rig.manager.state.value?.recording?.state

        heat.tryEmit(r(3, 0.9f, at = 1))
        runCurrent()
        assertEquals(PhoneLiveMode.REDUCED, vm.ui.value.phoneHeat)
        assertEquals(DecodeMode.KEY_FRAMES, sink.modes.last())
        assertEquals(1, streams, "reducing keeps the same stream")

        heat.tryEmit(r(4, at = 2))
        runCurrent()
        assertEquals(PhoneLiveMode.PAUSED, vm.ui.value.phoneHeat)
        assertTrue(!vm.ui.value.streaming && sink.stops > 0, "paused: the stream and decoder stop")

        vm.resumeAfterHeat()
        advanceTimeBy(500)
        assertEquals(PhoneLiveMode.REDUCED, vm.ui.value.phoneHeat)
        assertTrue(vm.ui.value.streaming)
        assertEquals(2, streams, "a tap starts the stream again")
        assertEquals(recording, rig.manager.state.value?.recording?.state, "recording on the camera is untouched")

        vm.setPresented(false)
        runCurrent()
        assertEquals(DecodeMode.NONE, sink.modes.last(), "covered: nothing decoded")
        vm.setPip(true)
        runCurrent()
        assertEquals(DecodeMode.KEY_FRAMES, sink.modes.last(), "in PiP the cover signal is ignored")
        vm.setForeground(false)
        runCurrent()
    }
}
