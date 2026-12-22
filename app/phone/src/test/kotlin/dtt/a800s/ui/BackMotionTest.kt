package dtt.a800s.ui

import androidx.compose.runtime.MonotonicFrameClock
import androidx.compose.ui.unit.Density
import androidx.navigationevent.DirectNavigationEventInput
import androidx.navigationevent.NavigationEvent
import androidx.navigationevent.NavigationEventDispatcher
import androidx.navigationevent.NavigationEventHandler
import androidx.navigationevent.NavigationEventInfo
import dtt.a800s.ui.BackMotion.Companion.lowerPose
import dtt.a800s.ui.BackMotion.Companion.upperPose
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The back gesture between screens: what is drawn, and what Navigation 3 is told of it. */
class BackMotionTest {
    private val d = Density(3f)
    private val w = 1080f
    private val h = 2340f

    /** What Navigation 3 would hear. */
    private class Heard : NavigationEventHandler<NavigationEventInfo>(NavigationEventInfo.None, isBackEnabled = true, isForwardEnabled = false) {
        val events = mutableListOf<String>()
        override fun onBackStarted(event: NavigationEvent) { events += "started ${event.progress}" }
        override fun onBackProgressed(event: NavigationEvent) { events += "progressed" }
        override fun onBackCompleted() { events += "completed" }
        override fun onBackCancelled() { events += "cancelled" }
    }

    private class Rig(test: TestScope) {
        private val clock = object : MonotonicFrameClock {
            override suspend fun <R> withFrameNanos(onFrame: (Long) -> R): R {
                delay(8)
                return onFrame(test.testScheduler.currentTime * 1_000_000)
            }
        }
        val motion = BackMotion(CoroutineScope(test.backgroundScope.coroutineContext + clock))
        var below = true
        val relay = BackRelay(motion) { if (below) "upper" to "lower" else null }.also { it.isBackEnabled = true }
        val finger = DirectNavigationEventInput()
        val heard = Heard()

        init {
            NavigationEventDispatcher().apply { addInput(finger); addHandler(relay) }
            relay.owner.navigationEventDispatcher.addHandler(heard)
        }

        fun pose(key: Any) = motion.pose(key, 1080f, 2340f, Density(3f))
    }

    private fun at(progress: Float, y: Float = 1_000f, edge: Int = NavigationEvent.EDGE_LEFT) =
        NavigationEvent(touchX = progress * 1080f, touchY = y, progress = progress, swipeEdge = edge)

    @Test
    fun theUpperScreenKeepsAMarginToTheEdgeItMovesTo() {
        val p = upperPose(1f, 0f, 0f, 0f, 1, w, h, d)
        assertEquals(0.9f, p.scale)
        assertEquals(w - 24f, w / 2 + p.x + w * p.scale / 2, 0.5f, "8 dp from the right edge")
        assertEquals(-p.x, upperPose(1f, 0f, 0f, 0f, -1, w, h, d).x, "mirrored from the right edge")
    }

    @Test
    fun itFollowsTheFingerUpAndDownInsideTheScreen() {
        fun y(lift: Float) = upperPose(1f, lift, 0f, 0f, 1, w, h, d).y
        assertEquals(0f, y(0f))
        assertTrue(y(200f) > 0 && y(-200f) < 0)
        assertTrue(y(400f) - y(200f) < y(200f), "less the further it is")
        assertEquals(h * 0.05f - 24f, y(5_000f), 0.5f)
        assertEquals(0f, upperPose(0f, 900f, 0f, 0f, 1, w, h, d).y, "a full-size screen has no room")
    }

    @Test
    fun theLowerScreenEndsAsItIs() {
        assertEquals(BackMotion.Pose(1f, 0f, 0f, 1f, 0f), lowerPose(1f, 1, d).let { it.copy(x = it.x + 0f) })
        val waiting = lowerPose(0f, 1, d)
        assertTrue(waiting.scale < 1 && waiting.x < 0 && waiting.dim == 1f)
    }

    @Test
    fun aSwipeMovesTheScreensAndNavigationHearsOnlyItsStartAndEnd() = runTest {
        val r = Rig(this)
        assertNull(r.pose("upper"))
        r.finger.backStarted(at(0f))
        for (i in 1..20) { r.finger.backProgressed(at(i * 0.02f)); advanceTimeBy(8) }
        advanceTimeBy(100)
        val held = assertNotNull(r.pose("upper"))
        assertTrue(held.scale in 0.9f..0.93f, "most of the way at 40 %: ${held.scale}")
        assertEquals(1f, r.pose("lower")!!.dim)
        assertNull(r.pose("another screen"))
        r.finger.backCompleted()
        assertEquals(listOf("started 0.5", "completed"), r.heard.events)
        advanceTimeBy(BackMotion.HOLD_MS.toLong())
        assertEquals(0f, r.pose("upper")!!.alpha, "gone before Navigation 3 removes it")
        assertTrue(r.pose("upper")!!.x > 1080f * 1.5f, "nor does it take the taps meant for the screen below")
        advanceTimeBy(300)
        assertNull(r.pose("lower"), "at rest: drawn as it is")
        assertFalse(r.motion.active)
        assertEquals(0f, r.pose("upper")!!.alpha, "however long Navigation 3 keeps it")
        r.motion.removed("upper")
        assertNull(r.pose("upper"), "opened again, it shows")
    }

    @Test
    fun aScreenOpenedAgainBeforeItWasRemovedShows() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.finger.backProgressed(at(0.5f))
        advanceTimeBy(100)
        r.finger.backCompleted()
        advanceTimeBy(150)
        r.motion.opened("lower")
        assertEquals(0f, r.pose("upper")!!.alpha)
        r.motion.opened("upper")
        assertNull(r.pose("upper"))
    }

    @Test
    fun aCancelledSwipeIsBackBeforeTheLowerScreenIsRemoved() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.finger.backProgressed(at(0.5f, y = 1_400f))
        advanceTimeBy(200)
        assertTrue(r.pose("upper")!!.y > 0)
        r.finger.backCancelled()
        advanceTimeBy(BackMotion.HOLD_MS.toLong())
        assertNull(r.pose("upper"))
        assertEquals(listOf("started 0.5", "cancelled"), r.heard.events)
    }

    @Test
    fun aSecondSwipeDuringTheFirstOnesEndStartsAfresh() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.finger.backProgressed(at(0.5f))
        advanceTimeBy(200)
        r.finger.backCompleted()
        advanceTimeBy(50)
        r.finger.backStarted(at(0f, edge = NavigationEvent.EDGE_RIGHT))
        runCurrent()
        advanceTimeBy(20)
        val p = assertNotNull(r.pose("upper"))
        assertEquals(1f, p.alpha)
        assertEquals(1f, p.scale, 0.001f)
        advanceTimeBy(1_000)
        assertTrue(r.motion.active, "the first one's end does not end this one")
    }

    @Test
    fun aBackWithoutASwipeIsTheNormalPop() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f, edge = NavigationEvent.EDGE_NONE))
        r.finger.backCompleted()
        r.finger.backCompleted()
        advanceTimeBy(50)
        assertEquals(listOf("completed", "completed"), r.heard.events)
        assertNull(r.pose("upper"))
        assertFalse(r.motion.active)
    }
}
