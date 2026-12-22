package dtt.a800s.ui

import androidx.compose.animation.AnimatedContentTransitionScope
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.LayoutDirection
import androidx.navigation3.scene.Scene
import androidx.navigationevent.NavigationEvent
import dtt.a800s.ui.haptics.HapticEvent

/**
 * Screen-to-screen motion for [AppNav], replacing Navigation 3's defaults (a 700 ms cross-fade for
 * push and pop): Material shared axis X on the theme's expressive motion scheme (springs). The back
 * gesture is [BackMotion]'s; Navigation 3 itself moves nothing then ([predictivePop]).
 */
class NavMotion<T : Any>(
    val push: AnimatedContentTransitionScope<Scene<T>>.() -> ContentTransform,
    val pop: AnimatedContentTransitionScope<Scene<T>>.() -> ContentTransform,
    val predictivePop: AnimatedContentTransitionScope<Scene<T>>.(Int) -> ContentTransform,
) {
    companion object {
        /** +1 when content moves right: away from the edge the swipe began at. */
        fun shiftSign(swipeEdge: Int): Int = if (swipeEdge == NavigationEvent.EDGE_RIGHT) -1 else 1
    }
}

/** Builds the specs from the theme's motion scheme (Material 3 Expressive springs). */
@Composable
fun <T : Any> rememberNavMotion(): NavMotion<T> {
    val scheme = MaterialTheme.motionScheme
    val spatial = scheme.defaultSpatialSpec<IntOffset>()
    val effects = scheme.defaultEffectsSpec<Float>()
    val layout = LocalLayoutDirection.current
    return remember(scheme, layout) {
        // Forward means "towards the end": right in LTR, left in RTL.
        val fwd = if (layout == LayoutDirection.Ltr) 1 else -1
        NavMotion<T>(
            push = {
                (slideInHorizontally(spatial) { fwd * it / 5 } + fadeIn(effects)) togetherWith
                    (slideOutHorizontally(spatial) { -fwd * it / 10 } + fadeOut(effects))
            },
            pop = {
                ContentTransform(
                    targetContentEnter = slideInHorizontally(spatial) { -fwd * it / 10 } + fadeIn(effects),
                    initialContentExit = slideOutHorizontally(spatial) { fwd * it / 5 } + fadeOut(effects),
                    targetContentZIndex = -1f, // the departing screen stays on top
                    sizeTransform = null,
                )
            },
            predictivePop = { ContentTransform(EnterTransition.None, ExitTransition.None, targetContentZIndex = -1f, sizeTransform = null) },
        )
    }
}

/**
 * Haptics for the system back gesture, fed from the navigation-event dispatcher (public API):
 * [HapticEvent.Armed] once when the drag first passes half way, [HapticEvent.Commit] when a
 * gesture ends in a pop. A pop that no gesture led to (the 3-button bar) gives neither, since
 * Android gives its own feedback there; the app's own back buttons buzz [HapticEvent.Press].
 */
internal class BackGestureHaptics {
    private var armed = false
    private var lastProgressAtMs = Long.MIN_VALUE / 2

    /** A gesture frame at [progress] (0..1). */
    fun onProgress(progress: Float, nowMs: Long): HapticEvent? {
        lastProgressAtMs = nowMs
        if (armed || progress < ARM_AT) return null
        armed = true
        return HapticEvent.Armed
    }

    /** The gesture ended, committed or cancelled. */
    fun onIdle() { armed = false }

    /** Let go, or NavDisplay popped: a commit if a gesture was running just now, once for each. */
    fun onPop(nowMs: Long): HapticEvent? {
        armed = false
        val swiped = nowMs - lastProgressAtMs <= GESTURE_GAP_MS
        lastProgressAtMs = Long.MIN_VALUE / 2
        return if (swiped) HapticEvent.Commit else null
    }

    companion object {
        const val ARM_AT = 0.5f

        /** The pop follows the last gesture frame within a frame or two; allow for a slow frame. */
        const val GESTURE_GAP_MS = 500L
    }
}
