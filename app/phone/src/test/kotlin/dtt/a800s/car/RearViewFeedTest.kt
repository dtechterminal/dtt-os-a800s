package dtt.a800s.car

import dtt.a800s.TestRig
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.LiveFrame
import dtt.a800s.connection.Want
import dtt.a800s.live.LiveFrameSink
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import org.testng.annotations.Test
import java.io.IOException
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** UI-11: the car rear view keeps itself live for a whole drive, without a tap. */
@OptIn(ExperimentalCoroutinesApi::class)
class RearViewFeedTest {

    private class Frames : LiveFrameSink {
        var media = 0
        var stops = 0
        override fun onFrame(frame: LiveFrame) { if (frame is LiveFrame.Media) media++ }
        override fun stop() { stops++ }
    }

    private suspend fun TestScope.connectedRig(limitMs: Long = 10 * 60_000L): TestRig {
        val rig = TestRig(this, liveSessionLimitMs = limitMs)
        rig.pairDirectly()
        rig.manager.want(Want.CAR)
        advanceTimeBy(2_000)
        return rig
    }

    @Test
    fun rearByDefaultAndReconnectsAfterTheSessionLimit() = runTest {
        val rig = connectedRig(limitMs = 2_000)
        val sink = Frames()
        val feed = RearViewFeed(rig.manager, rig.fake, sink)
        val visible = MutableStateFlow(true)
        backgroundScope.launch { feed.run(visible) }
        advanceTimeBy(1_000)
        assertEquals(CameraSide.REAR, feed.status.value.side)
        assertTrue(feed.status.value.live)
        assertEquals(1, rig.fake.liveViewerCount)

        advanceTimeBy(1_500) // the camera ends the stream at 2 s with session_limit
        assertEquals(2, feed.streamsStarted, "reconnected without a tap")
        assertTrue(feed.status.value.live)
        assertEquals(1, rig.fake.liveViewerCount, "the old stream's viewer slot was given back")

        advanceTimeBy(10_000)
        assertTrue(feed.streamsStarted >= 6, "keeps going: ${feed.streamsStarted}")
        assertTrue(feed.status.value.live)
    }

    @Test
    fun notVisibleFreesTheViewerSlotAtOnce() = runTest {
        val rig = connectedRig()
        val sink = Frames()
        val feed = RearViewFeed(rig.manager, rig.fake, sink)
        val visible = MutableStateFlow(true)
        backgroundScope.launch { feed.run(visible) }
        advanceTimeBy(1_000)
        assertEquals(1, rig.fake.liveViewerCount)
        visible.value = false
        runCurrent()
        assertEquals(0, rig.fake.liveViewerCount)
        assertFalse(feed.status.value.live)
        assertTrue(sink.stops >= 1, "the player let go of the stream")
        val shown = sink.media
        advanceTimeBy(5_000)
        assertEquals(shown, sink.media, "nothing streams while the surface is gone")
        visible.value = true
        advanceTimeBy(1_000)
        assertTrue(feed.status.value.live)
    }

    @Test
    fun switchingCamerasHoldsOneStream() = runTest {
        val rig = connectedRig()
        val feed = RearViewFeed(rig.manager, rig.fake, Frames())
        backgroundScope.launch { feed.run(MutableStateFlow(true)) }
        advanceTimeBy(1_000)
        feed.switchSide()
        advanceTimeBy(1_000)
        assertEquals(CameraSide.FRONT, feed.status.value.side)
        assertTrue(feed.status.value.live)
        assertEquals(1, rig.fake.liveViewerCount)
    }

    /**
     * A camera with [slots] free viewer slots that counts a closed stream for [freeAfterMs] more,
     * as the real one does until it has noticed the closed socket.
     */
    private class SlowSlots(private val rig: TestRig, private val scope: TestScope, var slots: Int, private val freeAfterMs: Long) :
        CameraRepository by rig.fake {
        var refusals = 0
        override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
            if (slots == 0) {
                refusals++
                throw CameraApiException(ErrorCodes.TOO_MANY_VIEWERS, "At most 2 live viewers.", 503)
            }
            slots--
            try {
                emit(LiveFrame.Meta("jpeg", 640, 360, "jpeg"))
                while (true) { emit(LiveFrame.Media(byteArrayOf(1), keyFrame = true)); kotlinx.coroutines.delay(33) }
            } finally {
                scope.backgroundScope.launch { kotlinx.coroutines.delay(freeAfterMs); slots++ }
            }
        }
    }

    @Test
    fun aSwitchWithTheOtherSlotTakenWaitsForItsOwnSlotNotForStills() = runTest {
        // The phone's Live screen has the second slot: one is left for the car.
        val rig = connectedRig()
        val repo = SlowSlots(rig, this, slots = 1, freeAfterMs = 200)
        val feed = RearViewFeed(rig.manager, repo, Frames())
        val seen = mutableListOf<RearViewStatus>()
        backgroundScope.launch { feed.status.collect { seen += it } }
        backgroundScope.launch { feed.run(MutableStateFlow(true)) }
        advanceTimeBy(1_000)
        assertTrue(feed.status.value.live)
        feed.switchSide()
        advanceTimeBy(700)
        assertEquals(1, repo.refusals)
        assertTrue(feed.status.value.live, "back within a second: ${feed.status.value}")
        assertEquals(CameraSide.FRONT, feed.status.value.side)
        assertTrue(seen.none { it.note?.contains("viewers") == true }, "no two-viewers message")
    }

    @Test
    fun aCameraThatIsReallyFullSaysSoAndIsAskedEveryFiveSeconds() = runTest {
        val rig = connectedRig()
        val repo = SlowSlots(rig, this, slots = 0, freeAfterMs = 0)
        val feed = RearViewFeed(rig.manager, repo, Frames())
        backgroundScope.launch { feed.run(MutableStateFlow(true)) }
        advanceTimeBy(700)
        assertEquals(2, repo.refusals)
        assertEquals("Two viewers already watching live", feed.status.value.note)
        assertNotNull(feed.status.value.still, "stills meanwhile")
        advanceTimeBy(5_000)
        assertEquals(3, repo.refusals, "one quick try only")
        repo.slots = 1
        advanceTimeBy(8_000)
        assertTrue(feed.status.value.live)
    }

    @Test
    fun aNewCarFeedEndsTheOneBeforeItFirst() = runTest {
        val rig = connectedRig()
        val latest = LatestFeed()
        val order = mutableListOf<String>()
        fun open(side: CameraSide) = backgroundScope.launch {
            latest.takeOver(coroutineContext.job)
            order += "$side"
            val feed = RearViewFeed(rig.manager, rig.fake, Frames())
            feed.side.value = side
            try { feed.run(MutableStateFlow(true)) } finally { order += "$side ended" }
        }
        open(CameraSide.REAR)
        advanceTimeBy(1_000)
        open(CameraSide.FRONT)
        advanceTimeBy(1_000)
        assertEquals(listOf("REAR", "REAR ended", "FRONT"), order, "the old slot is free before the new stream asks for one")
        assertEquals(1, rig.fake.liveViewerCount)
    }

    @Test
    fun aFeedThatWillNotEndIsNotWaitedForLongerThanASecond() = runTest {
        val latest = LatestFeed()
        backgroundScope.launch {
            latest.takeOver(coroutineContext.job)
            withContext(NonCancellable) { kotlinx.coroutines.delay(60_000) } // a write or call that blocks
        }
        advanceTimeBy(100)
        val from = testScheduler.currentTime
        var started = -1L
        backgroundScope.launch { latest.takeOver(coroutineContext.job); started = testScheduler.currentTime }
        advanceTimeBy(5_000)
        assertEquals(LatestFeed.JOIN_MS, started - from)
    }

    @Test
    fun heatShowsWhyAndStillsThenLiveReturnsWhenItCools() = runTest {
        val rig = connectedRig()
        val feed = RearViewFeed(rig.manager, rig.fake, Frames())
        backgroundScope.launch { feed.run(MutableStateFlow(true)) }
        advanceTimeBy(1_000)
        val before = feed.streamsStarted
        rig.fake.setHeatStep(2)
        advanceTimeBy(1_000)
        assertFalse(feed.status.value.live)
        assertEquals(RearViewPolicy.HOT, feed.status.value.note)
        assertNotNull(feed.status.value.still, "still pictures while live is off (API §6)")
        assertEquals(0, rig.fake.liveViewerCount)
        advanceTimeBy(30_000)
        assertEquals(before, feed.streamsStarted, "no live tries while the camera is hot")

        rig.fake.setHeatStep(0)
        advanceTimeBy(6_000)
        assertTrue(feed.status.value.live, "back to live once the camera allows it")
        assertNull(feed.status.value.note)
    }

    @Test
    fun revokedStopsAndSaysPairAgain() = runTest {
        val rig = connectedRig()
        val repo = object : CameraRepository by rig.fake {
            override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
                emit(LiveFrame.Meta("jpeg", 640, 360, "jpeg"))
                emit(LiveFrame.End(ErrorCodes.REVOKED, "This phone was unpaired."))
            }
        }
        val feed = RearViewFeed(rig.manager, repo, Frames())
        backgroundScope.launch { feed.run(MutableStateFlow(true)) }
        advanceTimeBy(60_000)
        assertEquals(1, feed.streamsStarted)
        assertEquals("Pair again on your phone", feed.status.value.note)
        assertFalse(feed.status.value.live)
    }

    @Test
    fun aDroppedOrStalledLinkRetriesWithABackoff() = runTest {
        val rig = connectedRig()
        var calls = 0
        val repo = object : CameraRepository by rig.fake {
            override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
                calls++
                emit(LiveFrame.Meta("jpeg", 640, 360, "jpeg"))
                if (calls % 2 == 1) throw IOException("link dropped")
                kotlinx.coroutines.awaitCancellation() // stalls: no frame ever
            }
        }
        val feed = RearViewFeed(rig.manager, repo, Frames(), stallMs = 3_000)
        backgroundScope.launch { feed.run(MutableStateFlow(true)) }
        runCurrent()
        assertEquals(1, calls)
        assertEquals(RearViewPolicy.RECONNECTING, feed.status.value.note)
        advanceTimeBy(501) // backoff 0.5 s
        assertEquals(2, calls)
        advanceTimeBy(3_000) // stalled for 3 s (± one watchdog tick), then 1 s backoff
        assertEquals(2, calls)
        advanceTimeBy(1_300)
        assertEquals(3, calls)
        assertFalse(feed.status.value.live)
    }

    /** A stream that plays, goes quiet for [gapMs] (the camera's recorder stalled), then plays on. */
    private fun stallingRepo(rig: TestRig, gapMs: Long, calls: IntArray) = object : CameraRepository by rig.fake {
        override fun live(camera: CameraSide): Flow<LiveFrame> = flow {
            calls[0]++
            emit(LiveFrame.Meta("jpeg", 640, 360, "jpeg"))
            repeat(30) { emit(LiveFrame.Media(byteArrayOf(1), keyFrame = true)); kotlinx.coroutines.delay(33) }
            kotlinx.coroutines.delay(gapMs)
            while (true) { emit(LiveFrame.Media(byteArrayOf(2), keyFrame = true)); kotlinx.coroutines.delay(33) }
        }
    }

    @Test
    fun aFourSecondGapKeepsTheStreamAndThePicture() = runTest {
        // A 2.7 s recorder stall (drive of 20 Dec 2026) plus the Wi-Fi catching up: the old
        // 3 s stall limit reconnected and covered the picture here.
        val rig = connectedRig()
        val calls = intArrayOf(0)
        val sink = Frames()
        val feed = RearViewFeed(rig.manager, stallingRepo(rig, 4_000, calls), sink)
        backgroundScope.launch { feed.run(MutableStateFlow(true)) }
        advanceTimeBy(1_000)
        assertTrue(feed.status.value.live)
        assertNull(feed.status.value.note)

        advanceTimeBy(2_000) // 2 s into the gap
        assertTrue(feed.status.value.live, "the last picture stays up (no black cover)")
        assertEquals(RearViewPolicy.WAITING, feed.status.value.note, "marked as not current")
        assertEquals(0, sink.stops, "the decoder kept the stream")

        advanceTimeBy(2_500) // frames again
        assertTrue(feed.status.value.live)
        assertNull(feed.status.value.note)
        assertEquals(1, calls[0], "no reconnect")
        assertEquals(1, feed.streamsStarted)
    }

    @Test
    fun aGapLongerThanTheStallLimitReconnects() = runTest {
        val rig = connectedRig()
        val calls = intArrayOf(0)
        val feed = RearViewFeed(rig.manager, stallingRepo(rig, 60_000, calls), Frames())
        backgroundScope.launch { feed.run(MutableStateFlow(true)) }
        advanceTimeBy(1_000 + RearViewPolicy.STALL_MS - 500)
        assertEquals(1, calls[0], "still holding")
        assertTrue(feed.status.value.live)
        advanceTimeBy(1_500) // stalled: ended and retried after 0.5 s (it had played)
        assertEquals(2, calls[0])
    }
}
