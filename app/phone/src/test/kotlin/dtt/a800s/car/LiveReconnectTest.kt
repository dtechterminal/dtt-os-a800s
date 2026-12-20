package dtt.a800s.car

import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Gps
import dtt.a800s.camera.GpsFix
import dtt.a800s.camera.Recording
import dtt.a800s.camera.RecordingMode
import dtt.a800s.camera.RecordingState
import dtt.a800s.connection.ConnectionState
import org.testng.annotations.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.time.Instant
import java.time.LocalDateTime
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

/**
 * Android Auto items 4/5 (drive of 20 Dec 2026): the live view rides through short gaps, the
 * pipe between the two apps comes back quietly, and the car overlay is the same for both cameras.
 */
class LiveReconnectTest {

    // ---- LiveGap: hold the last picture, reconnect only after a long silence ----

    private fun LiveGap.quiet(ms: Long): List<LiveGap.Event> =
        (1..ms / LiveGap.TICK_MS).map { tick(false, LiveGap.TICK_MS) }.filter { it != LiveGap.Event.NONE }

    @Test
    fun aRecorderStallOfTwoPointSevenSecondsIsHeldNotReconnected() {
        val gap = LiveGap()
        assertEquals(LiveGap.Event.NONE, gap.tick(true, LiveGap.TICK_MS))
        assertEquals(listOf(LiveGap.Event.HOLD), gap.quiet(2_750), "marked after 1.5 s, never ended")
        assertEquals(LiveGap.Event.RESUMED, gap.tick(true, LiveGap.TICK_MS))
        assertEquals(LiveGap.Event.NONE, gap.tick(true, LiveGap.TICK_MS))
    }

    @Test
    fun aGapUnderTheHoldTimeChangesNothing() {
        val gap = LiveGap()
        gap.tick(true, LiveGap.TICK_MS)
        assertEquals(emptyList(), gap.quiet(1_250))
        assertEquals(LiveGap.Event.NONE, gap.tick(true, LiveGap.TICK_MS), "nothing to clear")
    }

    @Test
    fun sixSecondsOfNothingEndsTheStream() {
        val gap = LiveGap()
        gap.tick(true, LiveGap.TICK_MS)
        assertEquals(listOf(LiveGap.Event.HOLD, LiveGap.Event.STALLED), gap.quiet(RearViewPolicy.STALL_MS))
    }

    @Test
    fun theQuietTimeStartsAgainAfterEveryFrame() {
        val gap = LiveGap()
        repeat(10) {
            assertEquals(emptyList(), gap.quiet(1_000))
            gap.tick(true, LiveGap.TICK_MS)
        }
    }

    @Test
    fun theStallLimitIsAboveTheCamerasOwnAndTheGapsSeenOnTheDrive() {
        assertEquals(true, RearViewPolicy.STALL_MS > 5_000, "recorderd ends a stream itself after 5 s without frames")
        assertEquals(true, RearViewPolicy.STALL_MS >= 2 * 2_700, "twice the longest recorder stall seen")
    }

    // ---- RearViewPolicy ----

    @Test
    fun camwebsUnavailableIsRetriedLikeAStallNotLikeARefusal() {
        assertEquals(RearViewPolicy.Next.Retry(500, RearViewPolicy.RECONNECTING), RearViewPolicy.next(RearViewPolicy.UNAVAILABLE, 0))
        assertEquals(RearViewPolicy.Next.Retry(1_000, RearViewPolicy.RECONNECTING), RearViewPolicy.next(RearViewPolicy.UNAVAILABLE, 1))
    }

    @Test
    fun aHeldPictureKeepsTheCardsWords() {
        val held = RearViewStatus(live = true, note = RearViewPolicy.WAITING)
        assertEquals("Rear camera · live", RearViewFeed.describe(held))
    }

    // ---- BridgeRetry: the full app restarting ----

    @Test
    fun thePipeIsRetriedQuicklyAndSaysReconnectingFirst() {
        assertEquals(listOf(250L, 1_000L, 2_000L, 2_000L), (0..3).map(BridgeRetry::delayMs))
        assertEquals(RearViewPolicy.RECONNECTING, BridgeRetry.words(RemoteLiveView.UNREACHABLE, 0))
        assertEquals(RearViewPolicy.RECONNECTING, BridgeRetry.words(RemoteLiveView.UNREACHABLE, 1))
        assertEquals(RemoteLiveView.UNREACHABLE, BridgeRetry.words(RemoteLiveView.UNREACHABLE, 2))
        assertEquals(RemoteLiveView.MISMATCH, BridgeRetry.words(RemoteLiveView.MISMATCH, 5))
    }

    // ---- LiveWire version 2: the overlay record ----

    private fun roundTrip(recs: List<LiveWire.Rec>): List<LiveWire.Rec> {
        val bytes = ByteArrayOutputStream()
        DataOutputStream(bytes).use { out -> recs.forEach { LiveWire.write(out, it) } }
        val inp = DataInputStream(ByteArrayInputStream(bytes.toByteArray()))
        return generateSequence { LiveWire.read(inp) }.toList()
    }

    @Test
    fun theOverlayRecordSurvivesThePipe() {
        val recs = listOf(LiveWire.Rec.Overlay(54, "REC"), LiveWire.Rec.Overlay(null, ""), LiveWire.Rec.Overlay(0, "Saving clip"))
        assertEquals(recs, roundTrip(recs))
    }

    @Test
    fun onlyReadersThatAskForVersionTwoGetIt() {
        assertEquals(1, LiveWire.versionOf(null), "an older live app sends no query")
        assertEquals(1, LiveWire.versionOf(""))
        assertEquals(2, LiveWire.versionOf("v=2"))
        assertEquals(2, LiveWire.versionOf("x=1&v=2"))
        assertEquals(1, LiveWire.versionOf("v=two"))
        assertEquals("session?v=${LiveWire.VERSION}", LiveWire.SESSION_PATH)
        assertEquals(LiveWire.SESSION, LiveWire.SESSION_PATH.substringBefore('?'), "an older full app sees the same path")
    }

    @Test
    fun anOlderReaderFailsOnTheOverlayRecordHenceTheVersionGate() {
        val bytes = ByteArrayOutputStream().also { DataOutputStream(it).use { o -> LiveWire.write(o, LiveWire.Rec.Overlay(1, "REC")) } }
        // A version 1 reader knows records 1–11 only: the type byte is what it would trip on.
        assertEquals(12, bytes.toByteArray()[0].toInt())
        assertFailsWith<IOException> { LiveWire.read(DataInputStream(ByteArrayInputStream(byteArrayOf(13)))) }
    }

    // ---- CarOverlay: one overlay for both cameras ----

    private val connected = ConnectionState.Connected(1L, Instant.EPOCH)
    private fun state(rec: RecordingState?, event: Boolean = false, fix: GpsFix = GpsFix.FIX_3D, mps: Double? = 15.0) = CameraState(
        recording = rec?.let { Recording(it, RecordingMode.NORMAL, audio = false, since = null, eventActive = event) },
        gps = Gps(fix, 9, speedMps = mps),
    )

    @Test
    fun theOverlayComesFromTheCameraStateNotTheStream() {
        assertEquals(LiveWire.Rec.Overlay(54, "REC"), CarOverlay.of(connected, state(RecordingState.RECORDING)))
        assertEquals(LiveWire.Rec.Overlay(54, "Saving clip"), CarOverlay.of(connected, state(RecordingState.RECORDING, event = true)))
        assertEquals(LiveWire.Rec.Overlay(null, "Not recording"), CarOverlay.of(connected, state(RecordingState.STOPPED, fix = GpsFix.NONE)))
        assertEquals(LiveWire.Rec.Overlay(null, ""), CarOverlay.of(connected, state(null, mps = null)))
        assertEquals(LiveWire.Rec.Overlay(null, ""), CarOverlay.of(ConnectionState.Disconnected(null), state(RecordingState.RECORDING)), "no stale speed without a link")
        assertEquals(LiveWire.Rec.Overlay(null, ""), CarOverlay.of(connected, null))
    }

    @Test
    fun theOverlayLine() {
        val t = LocalDateTime.of(2026, 12, 20, 21, 5, 42)
        assertEquals("54 km/h  ·  21:05  ·  REC", CarOverlay.text(LiveWire.Rec.Overlay(54, "REC"), t))
        assertEquals("21:05  ·  Not recording", CarOverlay.text(LiveWire.Rec.Overlay(null, "Not recording"), t))
        assertEquals("21:05", CarOverlay.text(LiveWire.Rec.Overlay(null, ""), t))
        assertEquals("21:05", CarOverlay.text(null, t), "full app older or not reachable: the clock alone")
    }
}
