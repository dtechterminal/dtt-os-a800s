package dtt.a800s.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.AnimationSpec
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.Easing
import androidx.compose.animation.core.LinearOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.util.lerp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.rememberLifecycleOwner
import androidx.navigation3.runtime.NavEntry
import androidx.navigationevent.NavigationEvent
import androidx.navigationevent.NavigationEventHandler
import androidx.navigationevent.NavigationEventInfo
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Which screens of the back stack are composed, and how they are drawn while they change.
 *
 * At rest that is the screen on top. While screens change there are two, drawn from one [Moving]
 * made for that change alone, so nothing of one change is left over in the next: a swipe can begin
 * while a screen still opens, or while one goes back.
 *
 * - A screen **opened** or **closed** by a tap: Material's shared axis X.
 * - The **back gesture**: the screen shrinks to 90 % within the finger's first 100 dp and moves half
 *   as far as the finger, sideways and up and down, with nothing between the finger and what is
 *   drawn. The screen underneath lies still in its place, a little darker. Let go, the upper screen
 *   slides out to the right, from whichever edge the swipe came, while the lower one gets its light
 *   back; cancelled, the upper one goes back the way it came. Nothing moves before the lower screen
 *   is there ([composed]): building it can take several frames, and a flick is over sooner.
 *
 * Navigation 3's own NavDisplay did this before, with this gesture on top of it. It keeps a screen
 * that is opening as "not there yet": a swipe before that was over made the screen see-through, or
 * took it away under the finger.
 */
@Stable
class ScreenMotion<T : Any>(private val scope: CoroutineScope) {
    /** One change between two screens. */
    internal class Moving<T : Any>(val upper: NavEntry<T>, val lower: NavEntry<T>, val kind: Kind) {
        /** 0–1 of an opening or closing: the way, and the light. */
        val way = Animatable(0f)
        val fade = Animatable(0f)

        /** A swipe has something to show: the lower screen is there. */
        var begun by mutableStateOf(false)

        /** A swipe's first event, from which the finger's way counts, and its last. */
        var first by mutableStateOf(NavigationEvent())
        var last by mutableStateOf(NavigationEvent())

        /** 0–1: the upper screen catches up with a finger that went ahead of it. */
        val catching = Animatable(0f)

        /** After letting go: 0–1 of the way out, or of the way back. */
        val leaving = Animatable(0f)
        val returning = Animatable(0f)
    }

    internal enum class Kind { Open, Close, Swipe }

    internal var moving by mutableStateOf<Moving<T>?>(null)
        private set

    /** The entries as last composed, without what [close] took away since. */
    private var entries: List<NavEntry<T>> = emptyList()

    /** The keys of the screens that are composed, and what a swipe waits for. */
    private val present = mutableSetOf<Any>()
    private var awaited: Pair<Any, CompletableDeferred<Unit>>? = null
    private var beginning: Job? = null
    private var ending: Job? = null

    /** Closes the swiped screen, if it is still on top, and says whether it did; null: no screen is on its way out. */
    private var close: ((Any) -> Boolean)? = null

    /** The screens to compose for the back stack [now], the lower one first. */
    internal fun screens(now: List<NavEntry<T>>): List<NavEntry<T>> {
        val was = entries
        entries = now
        val top = now.last()
        val old = was.lastOrNull()
        if (old != null && old.contentKey != top.contentKey) {
            stop()
            val closed = now.none { it.contentKey == old.contentKey } && was.any { it.contentKey == top.contentKey }
            moving = if (closed) Moving(old, top, Kind.Close) else Moving(top, old, Kind.Open)
        }
        val m = moving ?: return listOf(top)
        // A screen that was closed is not in the stack any more: its entry as it was.
        return listOf(m.lower, m.upper).map { e -> now.lastOrNull { it.contentKey == e.contentKey } ?: e }
    }

    /** Runs an opening or closing to its end. */
    internal suspend fun run(m: Moving<T>, way: AnimationSpec<Float>, fade: AnimationSpec<Float>) {
        if (m.kind == Kind.Swipe) return
        coroutineScope {
            launch { m.fade.animateTo(1f, fade) }
            launch { m.way.animateTo(1f, way) }
        }
        if (moving === m) moving = null
    }

    /** A swipe begins; false when there is no screen to go back to. */
    fun swipe(e: NavigationEvent): Boolean {
        finish()
        stop()
        val upper = entries.lastOrNull() ?: return false
        val lower = entries.getOrNull(entries.lastIndex - 1) ?: return false
        val m = Moving(upper, lower, Kind.Swipe).also { it.first = e; it.last = e }
        moving = m
        val below = CompletableDeferred<Unit>()
        awaited = lower.contentKey to below
        if (lower.contentKey in present) below.complete(Unit)
        beginning = scope.launch {
            withTimeoutOrNull(BUILD_MS) { below.await() }
            m.begun = true
            scope.launch { m.catching.animateTo(1f, tween(CATCH_MS, easing = LinearOutSlowInEasing)) }
        }
        return true
    }

    fun drag(e: NavigationEvent) {
        moving?.takeIf { it.kind == Kind.Swipe }?.last = e
    }

    /**
     * Let go: the upper screen leaves, and then [close] takes it (by its content key) off the back
     * stack. Only then: composing without it takes several frames' time, which would be missing from its way out.
     */
    fun commit(close: (Any) -> Boolean) {
        val m = moving?.takeIf { it.kind == Kind.Swipe } ?: return
        this.close = close
        ending = scope.launch {
            // A flick ends before the lower screen is built.
            beginning?.join()
            m.leaving.animateTo(1f, tween(LEAVE_MS, easing = LEAVE))
            finish()
        }
    }

    fun cancel() {
        val m = moving?.takeIf { it.kind == Kind.Swipe } ?: return
        ending = scope.launch {
            beginning?.cancelAndJoin()
            if (m.begun) m.returning.animateTo(1f, tween(RETURN_MS, easing = RETURN))
            if (moving === m) moving = null
        }
    }

    /** Takes a screen on its way out off the back stack now. */
    private fun finish() {
        val close = close ?: return
        this.close = null
        val upper = moving?.upper?.contentKey
        // The stack is composed after this: by then its top is what is on top here already.
        if (upper != null && close(upper) && entries.lastOrNull()?.contentKey == upper) entries = entries.dropLast(1)
        moving = null
    }

    private fun stop() {
        beginning?.cancel()
        ending?.cancel()
        close = null
    }

    /** The screen with [key] is composed: from the next frame on it is drawn. */
    fun composed(key: Any) {
        present += key
        awaited?.takeIf { it.first == key }?.second?.complete(Unit)
    }

    /** The screen with [key] is no longer composed. */
    fun removed(key: Any) {
        present -= key
    }

    /** How the screen with [key] is drawn now, or null: as it is. Read while drawing, so a frame composes nothing. [end]: 1 when the text runs to the right, else -1. */
    internal fun pose(key: Any, width: Float, density: Density, end: Int = 1): Pose? {
        val m = moving ?: return null
        val upper = key == m.upper.contentKey
        if (!upper && key != m.lower.contentKey) return null
        if (m.kind == Kind.Swipe) return when {
            !m.begun -> null
            upper -> upperPose(m.first, m.last, m.leaving.value, 1 - m.catching.value * (1 - m.returning.value), width, density)
            else -> Pose(dim = DIM * (1 - m.leaving.value))
        }
        // How open the upper screen is: its way, and its light.
        val open = m.kind == Kind.Open
        val way = if (open) m.way.value else 1 - m.way.value
        val light = (if (open) m.fade.value else 1 - m.fade.value).coerceIn(0f, 1f)
        return if (upper) Pose(x = end * (1 - way) * width / 5, alpha = light) else Pose(x = -end * way * width / 10, alpha = 1 - light)
    }

    /**
     * Scaled around ([pivotX], [pivotY]), then moved by [x], [y]; [corner]: the corners' radius. All
     * in px, but [dim]: how much black lies over the screen, and [alpha], both 0–1.
     */
    internal data class Pose(
        val scale: Float = 1f,
        val x: Float = 0f,
        val y: Float = 0f,
        val pivotX: Float = 0f,
        val pivotY: Float = 0f,
        val corner: Float = 0f,
        val dim: Float = 0f,
        val alpha: Float = 1f,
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

        /** Material's "standard decelerate". */
        private val SHRINK = CubicBezierEasing(0f, 0f, 0f, 1f)

        /** Android's own for the back gesture. */
        private val ROUND = CubicBezierEasing(0.1f, 0.1f, 0f, 1f)

        /** Quadratic and quintic ease-out. */
        private val LEAVE = Easing { 1 - (1 - it) * (1 - it) }
        private val RETURN = CubicBezierEasing(0.22f, 1f, 0.36f, 1f)

        /** +1 when the screen moves right: away from the edge the swipe began at. */
        fun shiftSign(swipeEdge: Int): Int = if (swipeEdge == NavigationEvent.EDGE_RIGHT) -1 else 1

        internal fun upperPose(first: NavigationEvent, last: NavigationEvent, leaving: Float, returning: Float, width: Float, d: Density): Pose = with(d) {
            val side = shiftSign(first.swipeEdge)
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
 * The system's back, for [motion]: a swipe moves the screens; a back without one (the 3-button bar)
 * is [onButton]. [onLetGo]: a swipe was let go and goes back. [close]: see [ScreenMotion.commit].
 */
internal class BackHandling(
    private val motion: ScreenMotion<*>, private val close: (Any) -> Boolean, private val onButton: () -> Unit, private val onLetGo: () -> Unit = {},
) : NavigationEventHandler<NavigationEventInfo>(NavigationEventInfo.None, isBackEnabled = false, isForwardEnabled = false) {
    private var swiping = false

    override fun onBackStarted(event: NavigationEvent) {
        swiping = event.swipeEdge != NavigationEvent.EDGE_NONE && motion.swipe(event)
    }

    override fun onBackProgressed(event: NavigationEvent) {
        if (swiping) motion.drag(event)
    }

    override fun onBackCompleted() {
        if (!swiping) return onButton()
        swiping = false
        onLetGo()
        motion.commit(close)
    }

    override fun onBackCancelled() {
        if (!swiping) return
        swiping = false
        motion.cancel()
    }
}

/** Shows the back stack [entries] (decorated, never empty) as [motion] says. Every screen lies on an opaque background, so a smaller one never shows the one underneath through itself. */
@Composable
fun <T : Any> ScreenStack(entries: List<NavEntry<T>>, motion: ScreenMotion<T>, modifier: Modifier = Modifier) {
    val shown = motion.screens(entries)
    val background = MaterialTheme.colorScheme.background
    val density = LocalDensity.current
    val end = if (LocalLayoutDirection.current == LayoutDirection.Ltr) 1 else -1
    val way = MaterialTheme.motionScheme.defaultSpatialSpec<Float>()
    val fade = MaterialTheme.motionScheme.defaultEffectsSpec<Float>()
    val moving = motion.moving
    LaunchedEffect(moving) { if (moving != null) motion.run(moving, way, fade) }
    Box(modifier.fillMaxSize()) {
        shown.forEach { entry ->
            val id = entry.contentKey
            key(id) {
                DisposableEffect(id) {
                    motion.composed(id)
                    onDispose { motion.removed(id) }
                }
                val lifecycle = rememberLifecycleOwner(maxLifecycle = if (moving == null) Lifecycle.State.RESUMED else Lifecycle.State.STARTED)
                Box(
                    Modifier
                        .fillMaxSize()
                        .graphicsLayer {
                            val p = motion.pose(id, size.width, density, end) ?: return@graphicsLayer
                            if (size.width <= 0 || size.height <= 0) return@graphicsLayer
                            transformOrigin = TransformOrigin(p.pivotX / size.width, p.pivotY / size.height)
                            scaleX = p.scale
                            scaleY = p.scale
                            translationX = p.x
                            translationY = p.y
                            alpha = p.alpha
                            shape = RoundedCornerShape(p.corner)
                            clip = p.corner > 0
                        }
                        .background(background)
                        .drawWithContent {
                            drawContent()
                            val dim = motion.pose(id, size.width, density, end)?.dim ?: 0f
                            if (dim > 0) drawRect(Color.Black, alpha = dim)
                        },
                ) { CompositionLocalProvider(LocalLifecycleOwner provides lifecycle) { entry.Content() } }
            }
        }
    }
}
