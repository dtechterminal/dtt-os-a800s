package dtt.a800s.ui

import androidx.compose.animation.core.tween
import androidx.compose.runtime.MonotonicFrameClock
import androidx.compose.ui.unit.Density
import androidx.navigation3.runtime.NavEntry
import androidx.navigationevent.DirectNavigationEventInput
import androidx.navigationevent.NavigationEvent
import androidx.navigationevent.NavigationEventDispatcher
import dtt.a800s.ui.ScreenMotion.Companion.upperPose
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.math.abs
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Changes between screens: which are composed, how they are drawn, and when the back stack changes. */
class ScreenStackTest {
    private val d = Density(3f)
    private val w = 1080f

    private class Rig(test: TestScope) {
        private val clock = object : MonotonicFrameClock {
            override suspend fun <R> withFrameNanos(onFrame: (Long) -> R): R {
                delay(8)
                return onFrame(test.testScheduler.currentTime * 1_000_000)
            }
        }
        private val scope = CoroutineScope(test.backgroundScope.coroutineContext + clock)
        val motion = ScreenMotion<String>(scope)
        val stack = mutableListOf("home", "lower", "upper")
        var letGo = 0
        var buttons = 0
        val finger = DirectNavigationEventInput()

        /** The screens composed, as [ScreenStack] would. */
        var shown: List<String> = emptyList()
            private set
        private var running: ScreenMotion.Moving<String>? = null
        private var run: Job? = null

        init {
            val back = BackHandling(motion, ::close, { buttons++; stack.removeAt(stack.lastIndex) }, { letGo++ })
            back.isBackEnabled = true
            NavigationEventDispatcher().apply { addInput(finger); addHandler(back) }
            compose()
        }

        private fun close(key: Any): Boolean = (stack.last() == key).also { if (it) stack.removeAt(stack.lastIndex) }

        /** One composition; [built] false: the new screens are not there yet. */
        fun compose(built: Boolean = true) {
            val now = motion.screens(stack.map { k -> NavEntry(k, contentKey = k) {} }).map { it.contentKey as String }
            (shown - now.toSet()).forEach(motion::removed)
            if (built) now.forEach(motion::composed)
            shown = now
            val m = motion.moving
            if (m !== running) {
                run?.cancel()
                run = m?.let { scope.launch { motion.run(it, tween(200), tween(200)) } }
                running = m
            }
        }

        fun open(key: String) { stack += key; compose() }

        /** Swipes [far] of the width and holds there. */
        fun TestScope.swipe(far: Float = 0.5f, edge: Int = NavigationEvent.EDGE_LEFT) {
            finger.backStarted(at(0f, edge = edge))
            compose()
            finger.backProgressed(at(far, edge = edge))
            advanceTimeBy(100)
        }

        fun pose(key: Any) = motion.pose(key, 1080f, Density(3f))
    }

    private fun held(wayX: Float, wayY: Float = 0f, edge: Int = NavigationEvent.EDGE_LEFT, leaving: Float = 0f, returning: Float = 0f): ScreenMotion.Pose {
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
    fun atRestOnlyTheTopScreenIsComposedAndDrawnAsItIs() = runTest {
        val r = Rig(this)
        assertEquals(listOf("upper"), r.shown)
        assertNull(r.pose("upper"))
    }

    @Test
    fun aSwipeMovesBothScreensAndTheUpperOneGoesOnlyWhenItIsOut() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.compose()
        assertEquals(listOf("lower", "upper"), r.shown)
        for (i in 1..20) { r.finger.backProgressed(at(i * 0.02f)); advanceTimeBy(8) }
        advanceTimeBy(100)
        val held = assertNotNull(r.pose("upper"))
        assertEquals(0.9f, held.scale, 0.0001f)
        assertEquals(0.4f * 1080 / 2, held.x, 0.01f)
        assertEquals(1f, held.alpha)
        assertEquals(ScreenMotion.Pose(dim = 0.3f), r.pose("lower"), "in its place, darker")
        assertNull(r.pose("another screen"))
        r.finger.backCompleted()
        assertEquals(1, r.letGo)
        advanceTimeBy(100)
        assertEquals("upper", r.stack.last(), "nothing is removed while it moves")
        assertTrue(r.pose("upper")!!.x in 500f..1080f)
        advanceTimeBy(130)
        assertEquals(listOf("home", "lower"), r.stack)
        r.compose()
        assertEquals(listOf("lower"), r.shown, "and no closing plays after it")
        assertNull(r.pose("lower"))
    }

    /** The owner's own swipes: the finger is up again before the lower screen is built. */
    @Test
    fun aFlickMovesNothingUntilTheLowerScreenIsThereAndThenTheWholeWay() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.compose(built = false)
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
        val way = List(24) { advanceTimeBy(8); r.pose("upper")!!.x }
        assertTrue(way[3] < 540f, "no part of the way is skipped: $way")
        assertTrue(way.zipWithNext().all { (a, b) -> b >= a }, "always outwards: $way")
        advanceTimeBy(80)
        assertEquals("lower", r.stack.last())
    }

    /** What went wrong on the clip page: the owner dragged it back while it was still opening. */
    @Test
    fun aSwipeWhileTheScreenStillOpensMovesItWholeAndVisible() = runTest {
        val r = Rig(this)
        r.open("clip")
        assertEquals(listOf("upper", "clip"), r.shown)
        advanceTimeBy(60)
        assertTrue(r.pose("clip")!!.alpha in 0.01f..0.9f, "still opening")
        with(r) { swipe() }
        assertEquals(listOf("upper", "clip"), r.shown)
        assertEquals(1f, r.pose("clip")!!.alpha)
        assertEquals(270f, r.pose("clip")!!.x)
        r.finger.backCancelled()
        advanceTimeBy(ScreenMotion.RETURN_MS + 50L)
        r.compose()
        assertEquals(listOf("clip"), r.shown)
        assertNull(r.pose("clip"), "as it is, with nothing of the opening left")
    }

    @Test
    fun swipesOneAfterTheOtherWithCancelsAllShowTheScreen() = runTest {
        val r = Rig(this)
        repeat(5) { i ->
            with(r) { swipe(edge = if (i % 2 == 0) NavigationEvent.EDGE_LEFT else NavigationEvent.EDGE_RIGHT) }
            assertEquals(listOf("lower", "upper"), r.shown)
            assertEquals(1f, r.pose("upper")!!.alpha)
            r.finger.backCancelled()
            // Now and then the next swipe comes before this one is back.
            advanceTimeBy(if (i % 2 == 0) 60 else 500)
            r.compose()
        }
        assertEquals("upper", r.stack.last())
    }

    @Test
    fun aSwipeCancelledBeforeTheLowerScreenIsThereMovesNothing() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.compose(built = false)
        r.finger.backProgressed(at(0.3f))
        advanceTimeBy(20)
        r.finger.backCancelled()
        advanceTimeBy(20)
        r.motion.composed("lower")
        repeat(60) { advanceTimeBy(8); assertNull(r.pose("upper")) }
        assertNull(r.motion.moving)
    }

    @Test
    fun aLowerScreenThatNeverSaysItIsThereDoesNotHoldTheGesture() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f))
        r.compose(built = false)
        r.finger.backProgressed(at(0.3f))
        r.finger.backCompleted()
        advanceTimeBy(ScreenMotion.BUILD_MS + 300)
        assertEquals("lower", r.stack.last())
    }

    @Test
    fun aCancelledSwipeIsBackWhenTheLowerScreenGoes() = runTest {
        val r = Rig(this)
        with(r) { swipe() }
        r.finger.backCancelled()
        advanceTimeBy(150)
        assertTrue(r.pose("upper")!!.x in 0f..100f)
        advanceTimeBy(200)
        r.compose()
        assertEquals(listOf("upper"), r.shown)
        assertEquals("upper", r.stack.last())
    }

    @Test
    fun aSwipeWhileAScreenLeavesFindsItGoneAndTakesTheNext() = runTest {
        val r = Rig(this)
        with(r) { swipe() }
        r.finger.backCompleted()
        advanceTimeBy(50)
        r.finger.backStarted(at(0f, edge = NavigationEvent.EDGE_RIGHT))
        assertEquals("lower", r.stack.last())
        r.compose()
        assertEquals(listOf("home", "lower"), r.shown)
        advanceTimeBy(1_000)
        assertEquals(0f, r.pose("lower")!!.x, "the first one's end does not end this one")
        r.finger.backCompleted()
        advanceTimeBy(300)
        assertEquals(listOf("home"), r.stack, "each swipe closed one")
    }

    @Test
    fun aScreenOpenedWhileAnotherLeavesStays() = runTest {
        val r = Rig(this)
        with(r) { swipe() }
        r.finger.backCompleted()
        advanceTimeBy(50)
        r.open("new")
        advanceTimeBy(500)
        r.compose()
        assertEquals(listOf("home", "lower", "upper", "new"), r.stack)
        assertEquals(listOf("new"), r.shown)
    }

    @Test
    fun aScreenOpensFromTheEndSideAndClosesTheSameWay() = runTest {
        val r = Rig(this)
        r.open("new")
        assertEquals(ScreenMotion.Pose(x = 216f, alpha = 0f), r.pose("new"))
        assertEquals(1f, r.pose("upper")!!.alpha)
        assertEquals(-216f, r.motion.pose("new", 1080f, d, end = -1)!!.x, "right to left")
        advanceTimeBy(300)
        r.compose()
        assertEquals(listOf("new"), r.shown)
        r.stack.removeAt(r.stack.lastIndex)
        r.compose()
        assertEquals(listOf("upper", "new"), r.shown, "the closed one is still drawn")
        assertEquals(1f, r.pose("new")!!.alpha)
        advanceTimeBy(300)
        r.compose()
        assertEquals(listOf("upper"), r.shown)
    }

    @Test
    fun aBackWithoutASwipeIsTheNormalPop() = runTest {
        val r = Rig(this)
        r.finger.backStarted(at(0f, edge = NavigationEvent.EDGE_NONE))
        r.finger.backCompleted()
        assertEquals(1, r.buttons)
        assertEquals(0, r.letGo)
        r.compose()
        assertEquals(listOf("lower", "upper"), r.shown, "it closes as with the arrow")
    }

    private companion object {
        fun at(progress: Float, y: Float = 1_000f, edge: Int = NavigationEvent.EDGE_LEFT) =
            NavigationEvent(touchX = progress * 1080f, touchY = y, progress = progress, swipeEdge = edge)
    }
}
