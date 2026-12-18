package dtt.a800s.car

import dtt.a800s.TestRig
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.LiveFrame
import dtt.a800s.connection.Want
import dtt.a800s.live.LiveFrameSink
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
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
        advanceTimeBy(3_000) // stalled for 3 s, then 1 s backoff
        assertEquals(2, calls)
        advanceTimeBy(1_001)
        assertEquals(3, calls)
        assertFalse(feed.status.value.live)
    }
}
