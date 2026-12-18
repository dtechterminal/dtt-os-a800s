package dtt.a800s.ui

import androidx.compose.animation.AnimatedContentTransitionScope
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.EnterExitState
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateDp
import androidx.compose.animation.core.keyframes
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.navigation3.runtime.NavEntryDecorator
import androidx.navigation3.scene.Scene
import androidx.navigation3.ui.LocalNavAnimatedContentScope
import androidx.navigationevent.NavigationEvent
import dtt.a800s.ui.haptics.HapticEvent

/**
 * Screen-to-screen motion for [AppNav], replacing Navigation 3's defaults (a 700 ms cross-fade for
 * push and pop, and a scale-to-70 % with a cross-fade for predictive back, which drew two full
 * screens half-transparent for the whole gesture).
 *
 * - Push and pop: Material shared axis X on the theme's expressive motion scheme (springs).
 * - Predictive back (Material 3 pattern): the screen being left follows the finger, shrinking to
 *   90 % and shifting a little towards the gesture's side, with rounded corners
 *   ([predictiveBackDecorator]); the screen underneath is fully opaque from the first frame and
 *   moves in slightly, so only one screen is ever blended. The gesture maps linearly onto the
 *   transition (linear tweens), so the screen tracks the finger exactly; letting go plays the rest
 *   of the same curve, and the screen fades out only in its last quarter.
 */
class NavMotion<T : Any>(
    val push: AnimatedContentTransitionScope<Scene<T>>.() -> ContentTransform,
    val pop: AnimatedContentTransitionScope<Scene<T>>.() -> ContentTransform,
    val predictivePop: AnimatedContentTransitionScope<Scene<T>>.(Int) -> ContentTransform,
) {
    companion object {
        /** Length of the predictive-back curve; the gesture seeks through it, release plays the rest. */
        const val PREDICTIVE_MS = 400

        /** Material 3 predictive back: the departing screen ends at 90 % scale. */
        const val PREDICTIVE_SCALE = 0.9f

        /** Horizontal shift of the departing screen at full progress, as a fraction of its width. */
        const val PREDICTIVE_SHIFT = 1f / 20f

        /** Parallax of the screen underneath: it starts this fraction of its width off to the side. */
        const val UNDERNEATH_PARALLAX = 1f / 10f

        /**
         * +1 when content should move right: a swipe from the left edge, or from no edge (a button
         * or a 3-button navigation bar) in a left-to-right layout. Mirrored for right-to-left.
         */
        fun shiftSign(swipeEdge: Int, layout: LayoutDirection): Int = when (swipeEdge) {
            NavigationEvent.EDGE_LEFT -> 1
            NavigationEvent.EDGE_RIGHT -> -1
            else -> if (layout == LayoutDirection.Ltr) 1 else -1
        }

        /** Fades the departing screen out only over the last quarter of the curve. */
        fun lateFadeSpec(): FiniteAnimationSpec<Float> = keyframes {
            durationMillis = PREDICTIVE_MS
            1f at (PREDICTIVE_MS * 3 / 4) using LinearEasing
            0f at PREDICTIVE_MS
        }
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
            predictivePop = { edge ->
                val sign = NavMotion.shiftSign(edge, layout)
                val linearOffset = tween<IntOffset>(NavMotion.PREDICTIVE_MS, easing = LinearEasing)
                val linearFloat = tween<Float>(NavMotion.PREDICTIVE_MS, easing = LinearEasing)
                val underneath: EnterTransition =
                    slideInHorizontally(linearOffset) { -sign * (it * NavMotion.UNDERNEATH_PARALLAX).toInt() }
                val departing: ExitTransition =
                    scaleOut(linearFloat, NavMotion.PREDICTIVE_SCALE, TransformOrigin.Center) +
                        slideOutHorizontally(linearOffset) { sign * (it * NavMotion.PREDICTIVE_SHIFT).toInt() } +
                        fadeOut(NavMotion.lateFadeSpec())
                ContentTransform(underneath, departing, targetContentZIndex = -1f, sizeTransform = null)
            },
        )
    }
}

/**
 * Gives every screen an opaque background (so a shrinking screen never shows the one underneath
 * through itself) and rounds its corners while it is leaving: the corner follows the same
 * transition as the scale, so during a back gesture it grows with the finger. Read in the layer
 * phase only: no recomposition per frame.
 */
@Composable
fun <T : Any> rememberPredictiveBackDecorator(): NavEntryDecorator<T> {
    val background = MaterialTheme.colorScheme.background
    return remember(background) {
        NavEntryDecorator(decorate = { entry ->
            val transition = LocalNavAnimatedContentScope.current.transition
            val corner = transition.animateDp(
                transitionSpec = { tween(NavMotion.PREDICTIVE_MS, easing = LinearEasing) },
                label = "screen corner",
            ) { if (it == EnterExitState.PostExit) LEAVING_CORNER else 0.dp }
            Box(
                Modifier
                    .graphicsLayer {
                        val r = corner.value.toPx()
                        shape = RoundedCornerShape(r)
                        clip = r > 0f
                    }
                    .background(background),
            ) { entry.Content() }
        })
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

    /** NavDisplay popped: a commit if a gesture was running just now. */
    fun onPop(nowMs: Long): HapticEvent? {
        armed = false
        return if (nowMs - lastProgressAtMs <= GESTURE_GAP_MS) HapticEvent.Commit else null
    }

    companion object {
        const val ARM_AT = 0.5f

        /** The pop follows the last gesture frame within a frame or two; allow for a slow frame. */
        const val GESTURE_GAP_MS = 500L
    }
}

/** Corner radius of a leaving screen at the end of the curve (close to modern phones' screen corners). */
private val LEAVING_CORNER = 28.dp
