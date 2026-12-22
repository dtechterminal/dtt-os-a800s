package dtt.a800s.ui

import dtt.a800s.camera.CameraSide
import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticGate
import dtt.a800s.ui.haptics.LineDetent
import dtt.a800s.ui.haptics.SeekDetents
import dtt.a800s.ui.haptics.hapticEvents
import dtt.a800s.ui.haptics.linkHaptic
import dtt.a800s.ui.library.PlaybackUi
import dtt.a800s.ui.library.playbackHaptic
import dtt.a800s.ui.pair.PairStep
import dtt.a800s.ui.pair.pairHaptic
import dtt.a800s.ui.update.UpdateUi
import dtt.a800s.ui.update.updateHaptic
import dtt.a800s.update.AppJob
import dtt.a800s.update.AppRelease
import dtt.a800s.update.CameraJob
import dtt.a800s.update.CameraRelease
import dtt.a800s.update.UpdateProgress
import dtt.a800s.update.UpdateRecord
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.test.runTest
import org.testng.annotations.BeforeMethod
import org.testng.annotations.Test
import java.io.File
import java.time.Instant
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Where a continuous gesture ticks, and which changes of a screen's state are felt. */
class HapticDetentsTest {
    @BeforeMethod
    fun clearGate() = HapticGate.reset()

    private fun SeekDetents.ticks(from: Long, vararg to: Long): List<Long> { start(from); return to.filter { moveTo(it) } }

    @Test
    fun seekBarTicksPerFiveSecondsNotPerPixel() {
        val d = SeekDetents(60_000)
        assertEquals(listOf(5_000L, 10_100L), d.ticks(1_000, 1_400, 3_000, 4_999, 5_000, 5_300, 9_000, 10_100, 10_200))
        // Back over the same detent.
        assertEquals(listOf(9_900L), d.ticks(10_200, 9_900, 9_800))
        // A jump over many is one tick.
        assertEquals(listOf(48_000L), d.ticks(1_000, 48_000))
    }

    @Test
    fun seekBarTicksAtBothEndsOnce() {
        val d = SeekDetents(60_000)
        assertEquals(listOf(60_000L), d.ticks(58_000, 59_000, 60_000, 60_000))
        assertEquals(listOf(0L), d.ticks(2_000, 1_000, 0, 0))
        // Leaving an end is no detent.
        assertEquals(emptyList(), d.ticks(0, 200, 900))
        assertEquals(emptyList(), d.ticks(60_000, 59_500))
        assertEquals(listOf(60_000L), d.ticks(0, 60_000))
    }

    @Test
    fun seekBarTicksAtAMarkInPlaceOfTheStepBesideIt() {
        assertEquals(listOf(5_000L, 7_500L, 10_000L), SeekDetents(60_000, listOf(7_500)).ticks(4_000, 5_000, 7_500, 10_000))
        assertEquals(listOf(10_400L), SeekDetents(60_000, listOf(10_400)).ticks(9_000, 10_100, 10_400, 10_500))
        assertEquals(emptyList(), SeekDetents(60_000, listOf(-3L, 90_000)).ticks(1_000, 2_000), "marks outside the clip")
    }

    @Test
    fun seekStepSuitsTheLength() {
        assertEquals(1_000, SeekDetents.stepMs(10_000))
        assertEquals(5_000, SeekDetents.stepMs(60_000))
        assertEquals(10_000, SeekDetents.stepMs(180_000))
        assertEquals(30_000, SeekDetents.stepMs(600_000))
        // No length yet: no ticks.
        assertEquals(emptyList(), SeekDetents(0).ticks(0, 0, 1))
    }

    @Test
    fun seekBarWithoutAStartOnlyTakesItsPlace() {
        val d = SeekDetents(60_000)
        assertFalse(d.moveTo(30_000))
        assertTrue(d.moveTo(36_000))
    }

    @Test
    fun timelineTicksPerClipUnderAFinger() {
        val d = LineDetent<String>()
        assertFalse(d.onItem("a", dragged = true), "what it opens with")
        assertFalse(d.onItem("a", dragged = true))
        assertTrue(d.onItem("b", dragged = true))
        assertFalse(d.onItem(null, dragged = true), "a gap or a day")
        assertFalse(d.onItem("b", dragged = true), "back on the same clip")
        assertFalse(d.onItem("c", dragged = false), "a fling")
        assertFalse(d.onItem("c", dragged = true), "a finger stops the fling")
        assertTrue(d.onItem("d", dragged = true))
    }

    @Test
    fun onlyChangesAreFeltNotWhatAScreenOpensWith() = runTest {
        val event = { before: Int?, now: Int? -> if (now == null) HapticEvent.Warning else if (before == null) HapticEvent.Success else null }
        assertEquals(emptyList(), flowOf<Int?>(null).hapticEvents(event).toList())
        assertEquals(emptyList(), flowOf<Int?>(1).hapticEvents(event).toList())
        assertEquals(listOf(HapticEvent.Success, HapticEvent.Warning), flowOf(null, 1, 2, null).hapticEvents(event).toList())
    }

    @Test
    fun linkIsFeltOncePerChangeAndRetriesAreSilent() = runTest {
        val on = ConnectionState.Connected(1, Instant.EPOCH)
        val off = ConnectionState.Disconnected(null)
        val states = flowOf(
            off, ConnectionState.Connecting(1), on, on.copy(networkHandle = 2),
            ConnectionState.Connecting(1), off, ConnectionState.Connecting(2), off, on, ConnectionState.NotPaired,
        )
        assertEquals(listOf(HapticEvent.Success, HapticEvent.Warning, HapticEvent.Success), states.hapticEvents(::linkHaptic).toList())
    }

    @Test
    fun fullQualityIsFeltWhenItTakesThePreviewsPlace() {
        val preview = PlaybackUi(CameraSide.FRONT, lowRes = true, file = File("p.mp4"))
        val fetching = preview.copy(upgrading = true)
        val full = PlaybackUi(CameraSide.FRONT, lowRes = false, file = File("f.mp4"))
        assertNull(playbackHaptic(null, preview), "Play itself was felt")
        assertNull(playbackHaptic(preview, fetching))
        assertNull(playbackHaptic(fetching, fetching.copy(fraction = 0.5f)))
        assertEquals(HapticEvent.Success, playbackHaptic(fetching, full))
        assertNull(playbackHaptic(full, full.copy(stalled = true)))
        assertEquals(HapticEvent.Error, playbackHaptic(fetching, preview), "it did not come, the preview plays on")
        assertNull(playbackHaptic(fetching, full.copy(side = CameraSide.REAR)), "the other camera")
        assertEquals(HapticEvent.Error, playbackHaptic(full, full.copy(error = "x")))
        assertNull(playbackHaptic(full.copy(error = "x"), full.copy(error = "y")))
        assertNull(playbackHaptic(full, null))
    }

    @Test
    fun pairingStepsAreFeltOnce() {
        val scan = PairStep.Scan()
        val approval = PairStep.Approval("DTT", "1234", 90)
        val code = PairStep.EnterCode(null, 5, needsPassphrase = true)
        assertNull(pairHaptic(PairStep.Intro(), scan))
        assertEquals(HapticEvent.Error, pairHaptic(scan, PairStep.Scan("not a pairing code")))
        assertEquals(HapticEvent.Tick, pairHaptic(PairStep.Joining("DTT"), approval))
        assertNull(pairHaptic(approval, approval.copy(expiresInS = 89)), "the countdown")
        assertEquals(HapticEvent.Success, pairHaptic(approval, PairStep.Done("DTT")))
        assertEquals(HapticEvent.Error, pairHaptic(approval, PairStep.Failed("Denied", "")))
        assertNull(pairHaptic(scan, code))
        assertEquals(HapticEvent.Error, pairHaptic(code, code.copy(error = "Wrong code", attemptsLeft = 4)))
    }

    @Test
    fun updateIsFeltPerStepAndAtItsEnd() {
        val release = CameraRelease("1.2.0", 42, 40, "p", "0".repeat(64), 1, "b5b793aaa3814bcc", "reboot", "https://x/p")
        fun at(stage: CameraJob.Stage?) = UpdateUi(UpdateRecord(camera = stage?.let { CameraJob(release, it) }))
        fun felt(a: CameraJob.Stage?, b: CameraJob.Stage?) = updateHaptic(at(a), at(b))
        assertNull(felt(null, CameraJob.Stage.DOWNLOADING))
        assertEquals(HapticEvent.Tick, felt(CameraJob.Stage.DOWNLOADING, CameraJob.Stage.DOWNLOADED))
        assertNull(felt(CameraJob.Stage.DOWNLOADED, CameraJob.Stage.UPLOADING), "the same step")
        assertNull(felt(CameraJob.Stage.READY, CameraJob.Stage.INSTALLING), "the button was felt")
        assertEquals(HapticEvent.Tick, felt(CameraJob.Stage.INSTALLING, CameraJob.Stage.RESTARTING))
        assertEquals(HapticEvent.Success, felt(CameraJob.Stage.RESTARTING, CameraJob.Stage.DONE))
        assertEquals(HapticEvent.Error, felt(CameraJob.Stage.DONE, CameraJob.Stage.ROLLED_BACK))
        assertEquals(HapticEvent.Error, felt(CameraJob.Stage.UPLOADING, CameraJob.Stage.FAILED))
        assertNull(felt(CameraJob.Stage.DONE, null), "dismissed")
    }

    @Test
    fun updateProblemsAndTheEndOfACheckAreFeltOnce() {
        val app = AppRelease("full", "dtt.a800s", 2, "1.2.0", "a.apk", "0".repeat(64), 1, "0".repeat(64), "https://x/a.apk")
        fun apps(stage: AppJob.Stage) = UpdateUi(UpdateRecord(apps = listOf(AppJob(app, stage))))
        assertEquals(HapticEvent.Error, updateHaptic(apps(AppJob.Stage.DOWNLOADING), apps(AppJob.Stage.FAILED)))
        assertNull(updateHaptic(apps(AppJob.Stage.FAILED), apps(AppJob.Stage.FAILED).copy(connected = true)))
        val idle = UpdateUi()
        val checking = UpdateUi(progress = UpdateProgress(checking = true))
        assertNull(updateHaptic(idle, checking))
        assertEquals(HapticEvent.Tick, updateHaptic(checking, idle))
        val stopped = UpdateUi(progress = UpdateProgress(message = "App download stopped"))
        assertEquals(HapticEvent.Error, updateHaptic(checking, stopped))
        assertNull(updateHaptic(stopped, stopped.copy(connected = true)))
        assertNull(updateHaptic(stopped, idle))
    }

    @Test
    fun aRowThatAlsoNavigatesIsOneTouch() {
        // BoardRow presses, then AppNav.go does, in the same tap.
        assertTrue(HapticGate.allow(HapticEvent.Press, 1_000))
        assertFalse(HapticGate.allow(HapticEvent.Press, 1_002))
    }
}
