package dtt.a800s.ui

import android.os.Build
import android.view.RoundedCorner
import androidx.compose.animation.EnterExitState
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.navigation3.runtime.NavEntryDecorator
import androidx.navigation3.ui.LocalNavAnimatedContentScope
import androidx.navigationevent.DirectNavigationEventInput
import androidx.navigationevent.NavigationEvent
import androidx.navigationevent.NavigationEventDispatcher
import androidx.navigationevent.NavigationEventDispatcherOwner
import androidx.navigationevent.NavigationEventHandler
import androidx.navigationevent.NavigationEventInfo
import androidx.navigationevent.compose.LocalNavigationEventDispatcherOwner
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sign

/**
 * The back gesture between screens, as Android animates it between activities: the screen shrinks
 * to 90 % quickly at first and then resists, moves to the side away from the finger and a little up
 * or down with it, with the corners of the phone's own screen. The screen underneath waits
 * smaller, to the side and dimmed. Let go, the upper screen fades within a few frames while the
 * lower one comes to its place, fast first; cancelled, the upper one goes back.
 *
 * Navigation 3 can only run a finished transition back and forth: on release it plays what is left
 * of the same curve. So the gesture does not reach it ([BackRelay]): it gets one fixed position,
 * for which it keeps both screens composed, and time enough to finish ([HOLD_MS]) on release.
 */
@Stable
class BackMotion(private val scope: CoroutineScope) {
    /** The content keys of the two screens that move; null: no gesture, nothing is drawn differently. */
    private var upper by mutableStateOf<Any?>(null)
    private var lower by mutableStateOf<Any?>(null)

    /** +1: content moves right (a swipe from the left edge). */
    private var side = 1
    private var startY = 0f

    /** How far the gesture is, eased, 0–1. */
    private val pull = Animatable(0f)

    /** The finger's way up or down since the start, px. */
    private val lift = Animatable(0f)

    /** After letting go: the lower screen on its way to its place, 0–1, and the upper one's fading. */
    private val settle = Animatable(0f)
    private val fade = Animatable(0f)
    private var ending: Job? = null

    /** From a gesture's start until its screens rest. */
    var active = false
        private set

    fun start(e: NavigationEvent, upperKey: Any, lowerKey: Any) {
        ending?.cancel()
        active = true
        side = NavMotion.shiftSign(e.swipeEdge)
        startY = e.touchY
        scope.launch {
            // The keys last: a screen must not be drawn with the values of the gesture before.
            for (a in listOf(pull, lift, settle, fade)) a.snapTo(0f)
            if (!active) return@launch
            upper = upperKey
            lower = lowerKey
        }
        drag(e)
    }

    fun drag(e: NavigationEvent) {
        // A stiff spring, as Android has between the touch events and what is drawn: no steps.
        scope.launch { pull.animateTo(PULL.transform(e.progress.coerceIn(0f, 1f)), FOLLOW) }
        scope.launch { lift.animateTo(e.touchY - startY, FOLLOW) }
    }

    fun commit() = end {
        launch { fade.animateTo(1f, tween(FADE_MS, easing = LinearEasing)) }
        settle.animateTo(1f, tween(SETTLE_MS, easing = ARRIVE))
        // The upper one stays faded until it is [removed]: how long that takes is not ours.
    }

    fun cancel() = end {
        launch { lift.animateTo(0f, tween(RETURN_MS, easing = RETURN)) }
        pull.animateTo(0f, tween(RETURN_MS, easing = RETURN))
        upper = null
    }

    /** The screen with [key] is no longer composed. */
    fun removed(key: Any) {
        if (key == upper) upper = null
    }

    /** The screen with [key] came on top; it may be the one that just left, opened again before it was [removed]. */
    fun opened(key: Any) = removed(key)

    private fun end(animation: suspend CoroutineScope.() -> Unit) {
        ending?.cancel()
        ending = scope.launch {
            coroutineScope(animation)
            lower = null
            active = false
        }
    }

    /** How the screen with [key] is drawn now, or null: as it is. Read while drawing, so a frame composes nothing. */
    internal fun pose(key: Any, width: Float, height: Float, density: Density): Pose? = when (key) {
        upper -> upperPose(pull.value, lift.value, settle.value, fade.value, side, width, height, density)
        lower -> lowerPose(settle.value, side, density)
        else -> null
    }

    /** Scale around the middle, then the way in px; [dim] 0–1 of the scrim. */
    internal data class Pose(val scale: Float, val x: Float, val y: Float, val alpha: Float, val dim: Float)

    companion object {
        const val LEAST = 0.9f

        /** The lower screen's size and way aside while it waits. */
        const val WAITING = 0.92f
        private val WAITING_ASIDE = 64.dp

        /** How much further the upper screen goes while it fades. */
        private val LEAVE_BY = 96.dp

        /** What stays between the shrunk screen and the edge it moves to. */
        private val MARGIN = 8.dp

        const val FADE_MS = 100
        const val SETTLE_MS = 420
        const val RETURN_MS = 240

        /** Navigation 3 keeps both screens this long after the finger is gone: longer than the fade and the way back. */
        const val HOLD_MS = 320

        /** Android's own curves: the back gesture's, and the emphasized ones of Material. */
        private val PULL = CubicBezierEasing(0.1f, 0.1f, 0f, 1f)
        private val ARRIVE = CubicBezierEasing(0.05f, 0.7f, 0.1f, 1f)
        private val RETURN = CubicBezierEasing(0.2f, 0f, 0f, 1f)
        private val FOLLOW = spring<Float>(Spring.DampingRatioNoBouncy, stiffness = 1_500f)

        internal fun upperPose(pull: Float, lift: Float, settle: Float, fade: Float, side: Int, width: Float, height: Float, d: Density): Pose = with(d) {
            val scale = 1 - (1 - LEAST) * pull
            val roomX = max(0f, width * (1 - LEAST) / 2 - MARGIN.toPx())
            val roomY = max(0f, height * (1 - scale) / 2 - MARGIN.toPx())
            // Follows less the further it is: half the screen's height is all of the room.
            val way = min(1f, abs(lift) / (height / 2).coerceAtLeast(1f))
            val y = sign(lift) * roomY * (1 - (1 - way) * (1 - way))
            // Faded, it is out of the way too: a layer that shows nothing would still take the taps.
            val x = if (fade < 1) roomX * pull + LEAVE_BY.toPx() * settle else 2 * width
            Pose(scale, side * x, y, 1 - fade, 0f)
        }

        internal fun lowerPose(settle: Float, side: Int, d: Density): Pose =
            Pose(WAITING + (1 - WAITING) * settle, with(d) { -side * WAITING_ASIDE.toPx() * (1 - settle) }, 0f, 1f, 1 - settle)
    }
}

/**
 * Stands before Navigation 3's own handler: a swipe goes to [motion], and to Navigation 3 only as
 * "begun, half way", "done" or "cancelled". Half way, so that it takes [BackMotion.HOLD_MS] either
 * way from there. A back without a swipe (the 3-button bar) is passed on as done: the normal pop.
 *
 * [screens]: the content keys of the screen on top and the one below, or null when there is none.
 */
internal class BackRelay(private val motion: BackMotion, private val screens: () -> Pair<Any, Any>?) :
    NavigationEventHandler<NavigationEventInfo>(NavigationEventInfo.None, isBackEnabled = false, isForwardEnabled = false) {
    private val input = DirectNavigationEventInput()
    private var swiping = false

    /** What Navigation 3 listens to. */
    val owner = object : NavigationEventDispatcherOwner {
        override val navigationEventDispatcher = NavigationEventDispatcher().also { it.addInput(input) }
    }

    override fun onBackStarted(event: NavigationEvent) {
        val (upper, lower) = screens()?.takeIf { event.swipeEdge != NavigationEvent.EDGE_NONE } ?: return
        swiping = true
        motion.start(event, upper, lower)
        input.backStarted(NavigationEvent(touchX = event.touchX, touchY = event.touchY, progress = 0.5f, swipeEdge = event.swipeEdge))
    }

    override fun onBackProgressed(event: NavigationEvent) {
        if (swiping) motion.drag(event)
    }

    override fun onBackCompleted() {
        if (swiping) motion.commit()
        swiping = false
        input.backCompleted()
    }

    override fun onBackCancelled() {
        if (!swiping) return
        swiping = false
        motion.cancel()
        input.backCancelled()
    }
}

/**
 * Draws every screen as [motion] says, on an opaque background, so a smaller screen never shows the
 * one underneath through itself. [outer] is what the screens' own back handlers go to: before [BackRelay].
 */
@Composable
fun <T : Any> rememberBackMotionDecorator(motion: BackMotion, outer: NavigationEventDispatcherOwner?): NavEntryDecorator<T> {
    val background = MaterialTheme.colorScheme.background
    val scrim = Color.Black.copy(alpha = if (background.luminance() < 0.5f) 0.6f else 0.2f)
    val density = LocalDensity.current
    val corner = screenCorner(density)
    return remember(motion, outer, background, corner, density) {
        val rounded = RoundedCornerShape(corner)
        NavEntryDecorator(decorate = { entry ->
            DisposableEffect(entry.contentKey) { onDispose { motion.removed(entry.contentKey) } }
            // Nothing is drawn by it: it is how long Navigation 3 keeps the two screens.
            LocalNavAnimatedContentScope.current.transition.animateFloat(
                transitionSpec = { if (motion.active) tween(2 * BackMotion.HOLD_MS, easing = LinearEasing) else snap() }, label = "back gesture",
            ) { if (it == EnterExitState.Visible) 0f else 1f }
            val content = @Composable {
                Box(
                    Modifier
                        .graphicsLayer {
                            val p = motion.pose(entry.contentKey, size.width, size.height, density) ?: return@graphicsLayer
                            scaleX = p.scale
                            scaleY = p.scale
                            translationX = p.x
                            translationY = p.y
                            alpha = p.alpha
                            shape = rounded
                            clip = true
                        }
                        .background(background)
                        .drawWithContent {
                            drawContent()
                            val dim = motion.pose(entry.contentKey, size.width, size.height, density)?.dim ?: 0f
                            if (dim > 0) drawRect(scrim, alpha = dim)
                        },
                ) { entry.Content() }
            }
            if (outer == null) content() else CompositionLocalProvider(LocalNavigationEventDispatcherOwner provides outer, content)
        })
    }
}

/** The radius of the phone's own screen corners, px; phones that do not say (before Android 12) get a common one. */
@Composable
private fun screenCorner(density: Density): Float {
    val view = LocalView.current
    val own = if (Build.VERSION.SDK_INT >= 31) view.rootWindowInsets?.getRoundedCorner(RoundedCorner.POSITION_TOP_LEFT)?.radius else null
    return own?.takeIf { it > 0 }?.toFloat() ?: with(density) { 28.dp.toPx() }
}
