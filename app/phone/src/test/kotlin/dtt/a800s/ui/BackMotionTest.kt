package dtt.a800s.ui

import androidx.compose.runtime.MonotonicFrameClock
import androidx.compose.ui.unit.Density
import androidx.navigationevent.DirectNavigationEventInput
import androidx.navigationevent.NavigationEvent
import androidx.navigationevent.NavigationEventDispatcher
import androidx.navigationevent.NavigationEventHandler
import androidx.navigationevent.NavigationEventInfo
import dtt.a800s.ui.BackMotion.Companion.upperPose
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.math.abs
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The back gesture between screens: what is drawn, and what Navigation 3 is told of it. */
class BackMotionTest {
    private val d = Density(3f)
    private val w = 1080f

    /** What Navigation 3 would hear. */
    private class Heard : NavigationEventHandler<NavigationEventInfo>(NavigationEventInfo.None, isBackEnabled = true, isForwardEnabled = false) {
        val events = mutableListOf<String>()
        var onStarted = {}
        override fun onBackStarted(event: NavigationEvent) { events += "started ${event.progress}"; onStarted() }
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
        var screens: Pair<Any, Any>? = "upper" to "lower"
        var letGo = 0
        val relay = BackRelay(motion, onLetGo = { letGo++ }) { screens }.also { it.isBackEnabled = true }
        val finger = DirectNavigationEventInput()
        val heard = Heard()

        init {
            NavigationEventDispatcher().apply { addInput(finger); addHandler(relay) }
            relay.owner.navigationEventDispatcher.addHandler(heard)
            motion.composed("upper")
            heard.onStarted = { motion.composed("lower") }
        }

        fun pose(key: Any) = motion.pose(key, 1080f, Density(3f))
    }

    private fun at(progress: Float, y: Float = 1_000f, edge: Int = NavigationEvent.EDGE_LEFT) =
        NavigationEvent(touchX = progress * 1080f, touchY = y, progress = progress, swipeEdge = edge)

    private fun held(wayX: Float, wayY: Float = 0f, edge: Int = NavigationEvent.EDGE_LEFT, leaving: Float = 0f, returning: Float = 0f): BackMotion.Pose {
        val x0 = if (edge == NavigationEvent.EDGE_LEFT) 10f else w - 10f
        val first = NavigationEvent(touchX = x0, touchY = 1_000f, progress = 0f, swipeEdge = edge)
        val last = NavigationEvent(touchX = x0 + wayX, touchY = 1_000f + wayY, progress = abs(wayX) / w, swipeEdge = edge)
        return upperPose(first, last, leaving, returning, w, d)
    }

    @Test
    fun theScreenGoesHalfTheFingersWay() {
        val p = held(600f, 300f)
        assertEquals(300f, p.x)
        assertEquals(150f, p.y)
        assertEquals(-300f, held(-600f, edge = NavigationEvent.EDGE_RIGHT).x)
        assertEquals(-200f, held(600f, -400f).y, "up as well")
    }

    @Test
    fun itShrinksWithinTheFirst100DpTowardsTheFarSide() {
        assertEquals(1f, held(0f).scale)
        assertTrue(held(100f).scale < 0.93f, "most of it at once: ${held(100f).scale}")
        assertEquals(0.9f, held(300f).scale, 0.0001f)
        assertEquals(0.9f, held(900f).scale, 0.0001f)
        assertEquals(1f, held(-50f).scale, "back past where it began")
        assertEquals(w * 0.8f, held(300f).pivotX, 0.01f)
        assertEquals(w * 0.2f, held(-300f, edge = NavigationEvent.EDGE_RIGHT).pivotX, 0.01f)
        assertEquals(1_000f, held(300f, 500f).pivotY, "at the height the finger began")
    }

    @Test
    fun theCornersGetRounderWithTheSwipe() {
        assertEquals(4 * 3f, held(0f).corner)
        assertEquals(28 * 3f, held(w).corner, 0.01f)
        assertTrue(held(300f).corner in 40f..70f)
    }

    @Test
    fun letGoItLeavesToTheRightFromEitherEdge() {
        for (p in listOf(held(500f, 80f, leaving = 1f), held(-500f, 80f, NavigationEvent.EDGE_RIGHT, leaving = 1f))) {
            assertEquals(w * 1.05f, p.x, 0.01f)
            assertEquals(40f, p.y, "at the height it was")
            assertTrue(p.pivotX * (1 - p.scale) + p.x > w, "out of sight")
        }
    }

    @Test
    fun cancelledItGoesBackTheSameWay() {
        val half = held(200f, 100f, returning = 0.5f)
        assertEquals(50f, half.x)
        assertEquals(25f, half.y)
        assertEquals(held(100f).scale, half.scale)
        assertEquals(1f, held(200f, 100f, returning = 1f).scale)
    }

    @Test
    fun aSwipeMovesTheScreensAndNavigationHearsOnlyItsStartAndEnd() = runTest {
        val r = Rig(this)
        assertNull(r.pose("upper"))
        r.finger.backStarted(at(0f))
        for (i in 1..20) { r.finger.backProgressed(at(i * 0.02f)); advanceTimeBy(8) }
        advanceTimeBy(100)
        val held = assertNotNull(r.pose("upper"))
        assertEquals(0.9f, held.scale, 0.0001f)
        assertEquals(0.4f * 1080 / 2, held.x, 0.01f)
        assertEquals(BackMotion.Pose(dim = 0.3f), r.pose("lower"), "in its place, darker")
        assertNull(r.pose("another screen"))
        r.finger.backCompleted()
        assertEquals(1, r.letGo)
        advanceTimeBy(100)
        assertEquals(listOf("started 0.5", "progressed"), r.heard.events, "nothing is removed while it moves")
        assertTrue(r.pose("upper")!!.x in 500f..1080f)
        advanceTimeBy(130)
        assertEquals(listOf("started 0.5", "progressed", "completed"), r.heard.events)
        assertEquals(2 * 1080f, r.pose("upper")!!.x, "gone before Navigation 3 removes it, and out of the taps' way")
        advanceTimeBy(300)
        assertNull(r.pose("lower"), "at rest: drawn as it is")
        assertFalse(r.motion.active)
        assertEquals(2 * 1080f, r.pose("upper")!!.x, "however long Navigation 3 keeps it")
        r.motion.removed("upper")
        assertNull(r.pose("upper"), "opened again, it shows")
    }

    /** The owner's own swipes: the finger is up again before the lower screen is built. */
    @Test
    fun aFlickMovesNothingUntilTheLowerScreenIsThereAndThenTheWholeWay() = runTest {
        val r = Rig(this)
        r.heard.onStarted = {}
        r.finger.backStarted(at(0f))
        r.finger.backProgressed(at(0.3f))
        advanceTimeBy(40)
        r.finger.backCompleted()
        advanceTimeBy(20)
        assertNull(r.pose("upper"), "not shrunk and standing still")
        r.motion.composed("lower")
        runCurrent()
        val start = assertNotNull(r.pose("upper"))
        assertEquals(1f, start.scale, "from where it was")
        assertEquals(0f, start.x)
        val way = List(27) { advanceTimeBy(8); r.pose("upper")!!.x }
        assertTrue(way[3] < 540f, "no part of the way is skipped: $way")
        assertTrue(way.zipWithNext().all { (a, b) -> b >= a }, "always outwards: $way")
        advanceTimeBy(50)
        assertEquals("completed", r.heard.events.last())
    }

    @Test
    fun aSwipeCancelledBeforeTheLowerScreenIsThereMovesNothing() = runTest {
        val r = Rig(this)
        r.heard.onStarted = {}
        r.finger.backStarted(at(0f))
        r.finger.backProgressed(at(0.3f))
        advanceTimeBy(20)
        r.finger.backCancelled()
        advanceTimeBy(20)
        r.motion.composed("lower")
        repeat(60) { advanceTimeBy(8); assertNull(r.pose("upper")) }
        assertFalse(r.motion.active)
    }

    @Test
    fun aLowerScreenThatNeverSaysItIsThereDoesNotHoldTheGesture() = runTest {
        val r = Rig(this)
        r.heard.onStarted = {}
        r.finger.backStarted(at(0f))
        r.finger.backProgressed(at(0.3f))
        r.finger.backCompleted()
        advanceTimeBy(BackMotion.BUILD_MS + 300)
        assertEquals("completed", r.heard.events.last())
    }

    @Test
    fun aScreenOpenedAgainBeforeItWasRemovedShows() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.finger.backProgressed(at(0.5f))
        advanceTimeBy(100)
        r.finger.backCompleted()
        advanceTimeBy(250)
        r.motion.opened("lower")
        assertEquals(2 * 1080f, r.pose("upper")!!.x)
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
        assertEquals(0f, p.x)
        assertEquals(1f, p.scale)
        advanceTimeBy(1_000)
        assertTrue(r.motion.active, "the first one's end does not end this one")
    }

    @Test
    fun aSwipeThatComesWhileTheScreenLeavesFindsItGone() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.finger.backProgressed(at(0.5f))
        advanceTimeBy(50)
        r.finger.backCompleted()
        advanceTimeBy(50)
        r.finger.backStarted(at(0f))
        assertEquals(listOf("started 0.5", "progressed", "completed", "started 0.5"), r.heard.events)
        r.finger.backCancelled()
        advanceTimeBy(1_000)
        assertEquals(1, r.heard.events.count { it == "completed" }, "once for each")
    }

    @Test
    fun aScreenOpenedWhileTheOtherLeavesStays() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.finger.backProgressed(at(0.5f))
        advanceTimeBy(50)
        r.finger.backCompleted()
        advanceTimeBy(50)
        r.screens = "new" to "upper"
        advanceTimeBy(500)
        assertEquals("cancelled", r.heard.events.last())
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
