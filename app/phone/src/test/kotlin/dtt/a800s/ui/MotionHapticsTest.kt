package dtt.a800s.ui

import android.view.HapticFeedbackConstants
import androidx.compose.ui.unit.LayoutDirection
import androidx.navigationevent.NavigationEvent
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.haptics.HapticGate
import dtt.a800s.ui.haptics.effectFor
import dtt.a800s.ui.haptics.minIntervalMs
import org.testng.annotations.BeforeMethod
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Haptic effect choice, throttling, the back-gesture haptic states, and predictive-back direction. */
class MotionHapticsTest {
    @BeforeMethod
    fun clearGate() = HapticGate.reset()

    @Test
    fun newEffectsOnCurrentPhones() {
        assertEquals(HapticFeedbackConstants.GESTURE_THRESHOLD_ACTIVATE, effectFor(HapticEvent.Armed, 36))
        assertEquals(HapticFeedbackConstants.GESTURE_END, effectFor(HapticEvent.Commit, 36))
        assertEquals(HapticFeedbackConstants.TOGGLE_ON, effectFor(HapticEvent.ToggleOn, 34))
        assertEquals(HapticFeedbackConstants.TOGGLE_OFF, effectFor(HapticEvent.ToggleOff, 34))
        assertEquals(HapticFeedbackConstants.CONFIRM, effectFor(HapticEvent.Success, 30))
        assertEquals(HapticFeedbackConstants.REJECT, effectFor(HapticEvent.Error, 30))
        assertEquals(HapticFeedbackConstants.SEGMENT_TICK, effectFor(HapticEvent.Tick, 34))
    }

    @Test
    fun fallbacksBelowTheApiThatAddedTheEffect() {
        // minSdk is 29: everything added in 30 and 34 needs a fallback that still does something.
        assertEquals(HapticFeedbackConstants.CLOCK_TICK, effectFor(HapticEvent.Armed, 33))
        assertEquals(HapticFeedbackConstants.VIRTUAL_KEY, effectFor(HapticEvent.Commit, 29))
        assertEquals(HapticFeedbackConstants.CLOCK_TICK, effectFor(HapticEvent.ToggleOn, 33))
        assertEquals(HapticFeedbackConstants.VIRTUAL_KEY, effectFor(HapticEvent.Success, 29))
        assertEquals(HapticFeedbackConstants.LONG_PRESS, effectFor(HapticEvent.Error, 29))
        assertEquals(HapticFeedbackConstants.CLOCK_TICK, effectFor(HapticEvent.Tick, 33))
        HapticEvent.entries.forEach { e -> assertTrue(effectFor(e, 29) in OLD_EFFECTS, "$e on API 29") }
    }

    @Test
    fun repeatsInsideTheIntervalAreDropped() {
        val t = 10_000L
        assertTrue(HapticGate.allow(HapticEvent.Press, t))
        assertFalse(HapticGate.allow(HapticEvent.Press, t + minIntervalMs(HapticEvent.Press) - 1))
        assertTrue(HapticGate.allow(HapticEvent.Tick, t + 1), "other events have their own interval")
        assertTrue(HapticGate.allow(HapticEvent.Press, t + minIntervalMs(HapticEvent.Press)))
    }

    @Test
    fun backGestureArmsOnceAndCommitsOnPop() {
        val g = BackGestureHaptics()
        val events = listOfNotNull(
            g.onProgress(0.2f, 1_000),
            g.onProgress(0.55f, 1_016),
            g.onProgress(0.4f, 1_032), // back under half way: no second tick
            g.onProgress(0.7f, 1_048),
            g.onPop(1_064),
        )
        g.onIdle()
        assertEquals(listOf(HapticEvent.Armed, HapticEvent.Commit), events)
    }

    @Test
    fun cancelledGestureThenLaterPopGivesNothing() {
        val g = BackGestureHaptics()
        assertNull(g.onProgress(0.3f, 1_000))
        g.onIdle() // cancelled
        // Later a pop with no gesture (3-button bar): no gesture haptics.
        assertNull(g.onPop(5_000))
        // A new gesture arms again.
        assertEquals(HapticEvent.Armed, g.onProgress(0.6f, 6_000))
    }

    @Test
    fun departingScreenMovesAwayFromTheSwipeEdge() {
        assertEquals(1, NavMotion.shiftSign(NavigationEvent.EDGE_LEFT, LayoutDirection.Ltr))
        assertEquals(-1, NavMotion.shiftSign(NavigationEvent.EDGE_RIGHT, LayoutDirection.Ltr))
        assertEquals(1, NavMotion.shiftSign(NavigationEvent.EDGE_NONE, LayoutDirection.Ltr))
        assertEquals(-1, NavMotion.shiftSign(NavigationEvent.EDGE_NONE, LayoutDirection.Rtl))
    }

    private companion object {
        val OLD_EFFECTS = setOf(
            HapticFeedbackConstants.LONG_PRESS,
            HapticFeedbackConstants.VIRTUAL_KEY,
            HapticFeedbackConstants.KEYBOARD_TAP,
            HapticFeedbackConstants.CLOCK_TICK,
        )
    }
}
