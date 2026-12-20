package dtt.a800s

import android.app.Notification
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Feature
import dtt.a800s.camera.Feed
import dtt.a800s.camera.FeedState
import dtt.a800s.camera.Recording
import dtt.a800s.camera.RecordingMode
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.SdCard
import dtt.a800s.camera.SdState
import dtt.a800s.camera.Thermal
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.JoinFailure
import dtt.a800s.connection.LinkContent.Status
import dtt.a800s.connection.LinkProgress
import dtt.a800s.connection.LinkStatus
import dtt.a800s.connection.LinkTone
import dtt.a800s.connection.Notifications
import dtt.a800s.connection.WifiSharingWords
import org.testng.annotations.Test
import java.time.Instant
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The link notification: Lock clip (A44), and its Live Update content (status, tone, chip, bar). */
class LinkNotificationTest {
    private val connected = ConnectionState.Connected(1L, Instant.EPOCH)

    private fun state(
        rec: RecordingState? = RecordingState.RECORDING,
        sd: SdState = SdState.OK,
        loopOk: Boolean? = true,
        front: FeedState = FeedState.OK,
        heatStep: Int? = 0,
    ) = CameraState(
        recording = rec?.let { Recording(it, RecordingMode.NORMAL, audio = false, since = null, eventActive = false) },
        cameras = mapOf(CameraSide.FRONT to Feed(front, "2160p", 30, "h265")),
        sd = SdCard(sd, 128L shl 30, 64L shl 30, 0, null, loopOk),
        thermal = Thermal(heatStep, if ((heatStep ?: 0) >= 2) "hot" else null, 61.0, 52.0, emptySet()),
    )

    @Test
    fun lockClipOnlyWhenTheCameraCanMarkAMoment() {
        assertTrue(Notifications.showsLockClip(connected, setOf(Feature.MOMENTS, Feature.ACTIONS)))
        // Phase 1 (stock cardv) has no `moments`: the button did nothing on the A800S.
        assertFalse(Notifications.showsLockClip(connected, setOf(Feature.ACTIONS, Feature.SETTINGS)))
        assertFalse(Notifications.showsLockClip(ConnectionState.Connecting(1), setOf(Feature.MOMENTS)))
        assertFalse(Notifications.showsLockClip(ConnectionState.Disconnected(null), setOf(Feature.MOMENTS)))
    }

    @Test
    fun recordingIsSafeWithARecChip() {
        val m = LinkStatus.content(connected, state(), setOf(Feature.MOMENTS))
        assertEquals(Status.RECORDING, m.status)
        assertEquals(LinkTone.SAFE, m.tone)
        assertEquals("REC", m.chip)
        assertNull(m.detail, "the default explainer")
        assertTrue(m.promote)
        assertTrue(m.lockClip)
        assertFalse(m.pairAgain)
        assertEquals(100, m.bar.progress)
        assertFalse(m.bar.indeterminate)
        assertEquals(listOf(100 to LinkTone.SAFE), m.bar.segments)
    }

    @Test
    fun cameraTrouble() {
        fun check(s: CameraState, tone: LinkTone, detail: String?) {
            val m = LinkStatus.content(connected, s, emptySet())
            assertEquals(tone, m.tone, "$detail")
            assertEquals(detail, m.detail)
            assertEquals(listOf(100 to tone), m.bar.segments)
        }
        check(state(rec = RecordingState.STOPPED), LinkTone.DANGER, null)
        assertEquals("No rec", LinkStatus.content(connected, state(rec = RecordingState.STOPPED), emptySet()).chip)
        assertEquals(Status.NOT_RECORDING, LinkStatus.content(connected, state(rec = RecordingState.STOPPED), emptySet()).status)
        check(state(rec = RecordingState.ERROR), LinkTone.DANGER, "Recording error")
        check(state(sd = SdState.MISSING), LinkTone.DANGER, "No SD card")
        check(state(sd = SdState.ERROR), LinkTone.DANGER, "SD card error")
        check(state(sd = SdState.NEEDS_FORMAT), LinkTone.DANGER, "SD card needs formatting")
        check(state(sd = SdState.FULL), LinkTone.DANGER, "SD card full")
        check(state(front = FeedState.ERROR), LinkTone.DANGER, "Front camera fault")
        check(state(heatStep = 3), LinkTone.DANGER, "Critical heat · 52°")
        check(state(sd = SdState.SLOW), LinkTone.CAUTION, "SD card is slow")
        check(state(loopOk = false), LinkTone.CAUTION, "SD card isn't looping: old clips stay")
        check(state(heatStep = 2), LinkTone.CAUTION, "Hot · 52°")
        check(state(heatStep = 1), LinkTone.CAUTION, "Warm · 52°")
        check(state(rec = RecordingState.STARTING), LinkTone.CAUTION, "Starting to record")
        // The worst wins: a card error while the heat is up is red.
        check(state(sd = SdState.ERROR, heatStep = 2), LinkTone.DANGER, "SD card error")
        // Phase 1: no heat steps, no loop state → still green.
        check(state(loopOk = null, heatStep = null), LinkTone.SAFE, null)
        // Nothing known yet.
        val unknown = LinkStatus.content(connected, null, emptySet())
        assertEquals(LinkTone.INFO, unknown.tone)
        assertEquals(Status.CONNECTED, unknown.status)
        assertNull(unknown.chip)
    }

    @Test
    fun connectingIsCautionAndIndeterminate() {
        val m = LinkStatus.content(ConnectionState.Connecting(1), null, setOf(Feature.MOMENTS))
        assertEquals(Status.CONNECTING, m.status)
        assertEquals(LinkTone.CAUTION, m.tone)
        assertEquals("Connecting", m.chip)
        assertTrue(m.promote)
        assertTrue(m.bar.indeterminate)
        assertFalse(m.lockClip)
        assertEquals("Camera not in range, or off", LinkStatus.content(ConnectionState.Connecting(3, JoinFailure.NOT_FOUND), null, emptySet()).detail)
        // Between attempts: still bringing the link up, same chip, still promoted.
        val between = LinkStatus.content(ConnectionState.Disconnected(null, "lost"), null, emptySet())
        assertEquals("Connecting", between.chip)
        assertTrue(between.promote)
    }

    @Test
    fun waitingForTheUserIsNotALiveUpdate() {
        val wrong = LinkStatus.content(ConnectionState.Disconnected(null, "refused", joinFailure = JoinFailure.AUTHENTICATION, retrying = false), null, emptySet())
        assertFalse(wrong.promote)
        assertNull(wrong.chip)
        assertTrue(wrong.pairAgain)
        assertEquals(LinkTone.DANGER, wrong.tone)
        assertEquals("Wrong camera Wi-Fi password — pair again", wrong.detail)
        assertFalse(wrong.bar.indeterminate)
        assertEquals(0, wrong.bar.progress)

        val cancelled = LinkStatus.content(ConnectionState.Disconnected(null, "x", joinFailure = JoinFailure.USER_REJECT, retrying = false), null, emptySet())
        assertFalse(cancelled.promote)
        assertFalse(cancelled.pairAgain)
        assertEquals("Cancelled — tap Connect to try again", cancelled.detail)

        val wifiOff = LinkStatus.content(ConnectionState.Disconnected(null, wifiOff = true), null, emptySet())
        assertFalse(wifiOff.promote)
        assertEquals("Wi-Fi is off on this phone", wifiOff.detail)

        val removed = LinkStatus.content(ConnectionState.Disconnected(null, "revoked: gone"), null, emptySet())
        assertFalse(removed.promote)
        assertTrue(removed.pairAgain)
        assertEquals("Removed from the camera — pair again", removed.detail)

        assertFalse(LinkStatus.content(ConnectionState.NotPaired, null, emptySet()).promote)
    }

    @Test
    fun progressSegmentsForLaterTransfers() {
        val p = LinkProgress()
        p.put(LinkProgress.Segment("a", "Saving clip", 40))
        p.put(LinkProgress.Segment("b", "Saving rear clip", 0))
        p.put(LinkProgress.Segment("a", "Saving clip", 140)) // replaced in place, clamped
        assertEquals(listOf("a", "b"), p.segments.value.map { it.id })
        assertEquals(100, p.segments.value[0].percent)
        val m = LinkStatus.content(connected, state(), emptySet(), p.segments.value)
        assertEquals(listOf(100 to LinkTone.INFO, 100 to LinkTone.INFO), m.bar.segments)
        assertEquals(100, m.bar.progress, "the first done, the second not started")
        assertEquals("Saving rear clip · 0%", m.detail, "the first unfinished")
        assertEquals("No SD card", LinkStatus.content(connected, state(sd = SdState.MISSING), emptySet(), p.segments.value).detail, "a camera warning comes first")
        p.remove("a")
        p.remove("b")
        assertTrue(p.segments.value.isEmpty())
        // While connecting the bar shows the link, not the queue.
        p.put(LinkProgress.Segment("c", "Saving", 50))
        assertTrue(LinkStatus.content(ConnectionState.Connecting(1), null, emptySet(), p.segments.value).bar.indeterminate)
    }

    @Test
    fun semanticStylesAndColours() {
        assertEquals(Notification.SEMANTIC_STYLE_SAFE, Notifications.semanticStyle(LinkTone.SAFE))
        assertEquals(Notification.SEMANTIC_STYLE_CAUTION, Notifications.semanticStyle(LinkTone.CAUTION))
        assertEquals(Notification.SEMANTIC_STYLE_DANGER, Notifications.semanticStyle(LinkTone.DANGER))
        assertEquals(Notification.SEMANTIC_STYLE_INFO, Notifications.semanticStyle(LinkTone.INFO))
        assertEquals(LinkTone.entries.size, LinkTone.entries.map(Notifications::toneColor).toSet().size)
    }

    @Test
    fun chipTextsFitTheChip() {
        // The chip shows whole texts under 7 characters (developer.android.com, "Live Updates").
        assertTrue(LinkStatus.CHIP_REC.length < 7)
        assertTrue(LinkStatus.CHIP_NOT_REC.length < 7)
    }

    @Test
    fun otherWifiWords() {
        assertNull(WifiSharingWords.note(true))
        assertEquals("On this phone, its other Wi-Fi drops while it is connected to the camera.", WifiSharingWords.note(false))
        assertTrue("two Wi-Fi networks" in WifiSharingWords.detail(true))
        assertTrue("mobile data" in WifiSharingWords.detail(false))
    }
}
