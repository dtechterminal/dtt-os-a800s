package dtt.a800s.ui

import androidx.compose.animation.EnterExitState
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.Easing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.LinearOutSlowInEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.snap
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
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.compose.ui.util.lerp
import androidx.navigation3.runtime.NavEntryDecorator
import androidx.navigation3.ui.LocalNavAnimatedContentScope
import androidx.navigationevent.DirectNavigationEventInput
import androidx.navigationevent.NavigationEvent
import androidx.navigationevent.NavigationEventDispatcher
import androidx.navigationevent.NavigationEventDispatcherOwner
import androidx.navigationevent.NavigationEventHandler
import androidx.navigationevent.NavigationEventInfo
import androidx.navigationevent.compose.LocalNavigationEventDispatcherOwner
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/**
 * The back gesture between screens. The screen shrinks to 90 % within the finger's first 100 dp and
 * moves half as far as the finger, sideways and up and down, with nothing between the finger and
 * what is drawn. The screen underneath lies still in its place, a little darker. Let go, the upper
 * screen slides out to the right, from whichever edge the swipe came, while the lower one gets its
 * light back; cancelled, the upper one goes back the way it came.
 *
 * Nothing moves before the lower screen is there ([composed]): building it can take several frames,
 * and a flick is over sooner. The upper screen would shrink, stand still, and then leave.
 *
 * Navigation 3 can only run a finished transition back and forth: on release it plays what is left
 * of the same curve. So the gesture does not reach it ([BackRelay]): it gets one fixed position,
 * for which it keeps both screens composed, and hears of the release when the upper one has left.
 */
@Stable
class BackMotion(private val scope: CoroutineScope) {
    /** The content keys of the two screens that move; null: no gesture, nothing is drawn differently. */
    private var upper by mutableStateOf<Any?>(null)
    private var lower by mutableStateOf<Any?>(null)

    /** The gesture's first event: the finger's way counts from there. */
    private var first by mutableStateOf(NavigationEvent())
    private var last by mutableStateOf(NavigationEvent())

    /** After letting go: 0–1 of the way out, or of the way back. */
    private val leaving = Animatable(0f)
    private val returning = Animatable(0f)
    private var gone by mutableStateOf(false)
    private var ending: Job? = null

    /** 0–1: the upper screen catches up with a finger that went ahead while the lower one was built. */
    private val catching = Animatable(1f)
    private var beginning: Job? = null

    /** The keys of the screens that are composed, and what the gesture waits for. */
    private val present = mutableSetOf<Any>()
    private var awaited: Pair<Any, CompletableDeferred<Unit>>? = null

    /** From a gesture's start until its screens rest. */
    var active = false
        private set

    fun start(e: NavigationEvent, upperKey: Any, lowerKey: Any) {
        ending?.cancel()
        beginning?.cancel()
        active = true
        first = e
        last = e
        gone = false
        val below = CompletableDeferred<Unit>()
        awaited = lowerKey to below
        if (lowerKey in present) below.complete(Unit)
        beginning = scope.launch {
            // A gesture begun during the one before: its screens rest until this one begins.
            upper = null
            lower = null
            withTimeoutOrNull(BUILD_MS) { below.await() }
            // The keys last: a screen must not be drawn with the values of the gesture before.
            leaving.snapTo(0f)
            returning.snapTo(0f)
            catching.snapTo(0f)
            upper = upperKey
            lower = lowerKey
            scope.launch { catching.animateTo(1f, tween(CATCH_MS, easing = LinearOutSlowInEasing)) }
        }
    }

    fun drag(e: NavigationEvent) {
        last = e
    }

    /** [left]: called when the upper screen is out of sight. */
    fun commit(left: () -> Unit) = end {
        // A flick ends before the lower screen is built.
        beginning?.join()
        leaving.animateTo(1f, tween(LEAVE_MS, easing = LEAVE))
        // The upper one stays away until it is [removed]: how long that takes is not ours.
        gone = true
        left()
    }

    fun cancel() = end {
        beginning?.cancelAndJoin()
        returning.animateTo(1f, tween(RETURN_MS, easing = RETURN))
        upper = null
    }

    /** The screen with [key] is composed: from the next frame on it is drawn. */
    fun composed(key: Any) {
        present += key
        awaited?.takeIf { it.first == key }?.second?.complete(Unit)
    }

    /** The screen with [key] is no longer composed. */
    fun removed(key: Any) {
        present -= key
        if (key == upper) upper = null
    }

    /** The screen with [key] came on top; it may be the one that just left, opened again before it was [removed]. */
    fun opened(key: Any) {
        if (key == upper) upper = null
    }

    private fun end(animation: suspend CoroutineScope.() -> Unit) {
        ending?.cancel()
        ending = scope.launch {
            coroutineScope(animation)
            lower = null
            active = false
        }
    }

    /** How the screen with [key] is drawn now, or null: as it is. Read while drawing, so a frame composes nothing. */
    internal fun pose(key: Any, width: Float, density: Density): Pose? = when (key) {
        upper -> if (gone) Pose(x = 2 * width) else upperPose(first, last, leaving.value, 1 - catching.value * (1 - returning.value), width, density)
        lower -> Pose(dim = DIM * (1 - leaving.value))
        else -> null
    }

    /**
     * Scaled around ([pivotX], [pivotY]), then moved by [x], [y]; [corner]: the corners' radius. All
     * in px, but [dim]: how much black lies over the screen, 0–1.
     */
    internal data class Pose(
        val scale: Float = 1f,
        val x: Float = 0f,
        val y: Float = 0f,
        val pivotX: Float = 0f,
        val pivotY: Float = 0f,
        val corner: Float = 0f,
        val dim: Float = 0f,
    )

    companion object {
        const val LEAST = 0.9f

        /** The finger's way until the screen is that small. */
        private val SHRINK_WITHIN = 100.dp

        /** How far the screen goes for the finger's way. */
        const val FOLLOW = 0.5f

        /** Where the screen shrinks to, of its width: this far from the edge the swipe began at. */
        const val PIVOT = 0.8f

        /** How far out the screen goes, of its width; shrunk, it is out of sight before. */
        const val OUT = 1.05f

        const val DIM = 0.3f
        private val CORNER_LEAST = 4.dp
        private val CORNER_MOST = 28.dp

        /** The longest wait for the lower screen, should it never say that it is there. */
        const val BUILD_MS = 400L
        const val CATCH_MS = 80

        const val LEAVE_MS = 200
        const val RETURN_MS = 310

        /** Navigation 3 keeps both screens this long after a cancelled swipe: longer than the way back. */
        const val HOLD_MS = 340

        /** Material's "standard decelerate". */
        private val SHRINK = CubicBezierEasing(0f, 0f, 0f, 1f)

        /** Android's own for the back gesture. */
        private val ROUND = CubicBezierEasing(0.1f, 0.1f, 0f, 1f)

        /** Quadratic and quintic ease-out. */
        private val LEAVE = Easing { 1 - (1 - it) * (1 - it) }
        private val RETURN = CubicBezierEasing(0.22f, 1f, 0.36f, 1f)

        internal fun upperPose(first: NavigationEvent, last: NavigationEvent, leaving: Float, returning: Float, width: Float, d: Density): Pose = with(d) {
            val side = NavMotion.shiftSign(first.swipeEdge)
            // The way back is the finger's way undone, so the size follows from it as in the swipe.
            val left = 1 - returning
            val wayX = (last.touchX - first.touchX) * left
            val wayY = (last.touchY - first.touchY) * left
            val small = SHRINK.transform((side * wayX / SHRINK_WITHIN.toPx()).coerceIn(0f, 1f))
            val round = ROUND.transform((last.progress * left).coerceIn(0f, 1f))
            Pose(
                scale = 1 - (1 - LEAST) * lerp(small, 1f, leaving),
                x = lerp(wayX * FOLLOW, width * OUT, leaving),
                y = wayY * FOLLOW,
                pivotX = width * if (side > 0) PIVOT else 1 - PIVOT,
                pivotY = first.touchY,
                corner = lerp(CORNER_LEAST.toPx(), CORNER_MOST.toPx(), round),
            )
        }
    }
}

/**
 * Stands before Navigation 3's own handler: a swipe goes to [motion], and to Navigation 3 only as
 * "begun, half way", "done" or "cancelled". Half way, so that it takes [BackMotion.HOLD_MS] to go
 * back from there. "Done" comes when the upper screen has left: removing it takes several frames'
 * time, which would be missing from its way out. A back without a swipe (the 3-button bar) is
 * passed on as done: the normal pop.
 *
 * [screens]: the content keys of the screen on top and the one below, or null when there is none.
 * [onLetGo]: a swipe was let go and goes back.
 */
internal class BackRelay(private val motion: BackMotion, private val onLetGo: () -> Unit = {}, private val screens: () -> Pair<Any, Any>?) :
    NavigationEventHandler<NavigationEventInfo>(NavigationEventInfo.None, isBackEnabled = false, isForwardEnabled = false) {
    private val input = DirectNavigationEventInput()
    private var swiping = false
    private var last = NavigationEvent()

    /** The screen on its way out, which Navigation 3 still has on top. */
    private var leaving: Any? = null

    /** What Navigation 3 listens to. */
    val owner = object : NavigationEventDispatcherOwner {
        override val navigationEventDispatcher = NavigationEventDispatcher().also { it.addInput(input) }
    }

    override fun onBackStarted(event: NavigationEvent) {
        finish()
        val (upper, lower) = screens()?.takeIf { event.swipeEdge != NavigationEvent.EDGE_NONE } ?: return
        swiping = true
        last = event
        motion.start(event, upper, lower)
        input.backStarted(at(0.5f, event))
    }

    override fun onBackProgressed(event: NavigationEvent) {
        if (swiping) motion.drag(event)
        last = event
    }

    override fun onBackCompleted() {
        finish()
        if (!swiping) return input.backCompleted()
        swiping = false
        leaving = screens()?.first
        // Near its end, so that Navigation 3 lets go of the screen soon after it has left.
        input.backProgressed(at(0.95f, last))
        onLetGo()
        motion.commit(::finish)
    }

    /** Tells Navigation 3 of the back it has not heard of yet; not when another screen came on top since. */
    private fun finish() {
        val key = leaving ?: return
        leaving = null
        if (screens()?.first == key) input.backCompleted() else input.backCancelled()
    }

    private fun at(progress: Float, e: NavigationEvent) =
        NavigationEvent(touchX = e.touchX, touchY = e.touchY, progress = progress, swipeEdge = e.swipeEdge)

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
    val density = LocalDensity.current
    return remember(motion, outer, background, density) {
        NavEntryDecorator(decorate = { entry ->
            DisposableEffect(entry.contentKey) {
                motion.composed(entry.contentKey)
                onDispose { motion.removed(entry.contentKey) }
            }
            // Nothing is drawn by it: it is how long Navigation 3 keeps the two screens.
            LocalNavAnimatedContentScope.current.transition.animateFloat(
                transitionSpec = { if (motion.active) tween(2 * BackMotion.HOLD_MS, easing = LinearEasing) else snap() }, label = "back gesture",
            ) { if (it == EnterExitState.Visible) 0f else 1f }
            val content = @Composable {
                Box(
                    Modifier
                        .graphicsLayer {
                            val p = motion.pose(entry.contentKey, size.width, density) ?: return@graphicsLayer
                            if (size.width <= 0 || size.height <= 0) return@graphicsLayer
                            transformOrigin = TransformOrigin(p.pivotX / size.width, p.pivotY / size.height)
                            scaleX = p.scale
                            scaleY = p.scale
                            translationX = p.x
                            translationY = p.y
                            shape = RoundedCornerShape(p.corner)
                            clip = p.corner > 0
                        }
                        .background(background)
                        .drawWithContent {
                            drawContent()
                            val dim = motion.pose(entry.contentKey, size.width, density)?.dim ?: 0f
                            if (dim > 0) drawRect(Color.Black, alpha = dim)
                        },
                ) { entry.Content() }
            }
            if (outer == null) content() else CompositionLocalProvider(LocalNavigationEventDispatcherOwner provides outer, content)
        })
    }
}
