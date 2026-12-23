package dtt.a800s.ui.library

import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroid
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.input.pointer.positionChanged

/**
 * How far a playing video is zoomed in and where to: [scale] about the middle of its [box], moved by
 * [offset] pixels. The [picture] (the video fitted into the box) never leaves a gap at an edge that
 * it could fill.
 */
@Stable
class VideoZoom {
    var scale by mutableFloatStateOf(1f)
        private set
    var offset by mutableStateOf(Offset.Zero)
        private set
    private var box = Size.Zero
    private var picture = Size.Zero
    /** Well between the limits since one was last reached: fingers that tremble at a limit reach it once. */
    private var between = false

    val zoomed: Boolean get() = scale > 1f

    /** Another size (full screen, or another video) starts unzoomed. */
    fun resize(box: Size, aspect: Float) {
        val p = if (box.width / aspect <= box.height) Size(box.width, box.width / aspect) else Size(box.height * aspect, box.height)
        if (box == this.box && p == picture) return
        this.box = box
        picture = p
        reset()
    }

    /** Fingers around [centroid] (in the box) spread by [by] and moved by [pan]: what is under them stays under them. True: that reached the whole picture or the closest zoom. */
    fun change(centroid: Offset, pan: Offset, by: Float): Boolean {
        val to = (scale * by).coerceIn(1f, MAX)
        val c = centroid - Offset(box.width / 2, box.height / 2)
        set(to, c + (offset - c) * (to / scale) + pan)
        if (to > LIMIT_NEAR && to < MAX / LIMIT_NEAR) between = true
        val reached = between && (to == 1f || to == MAX)
        if (reached) between = false
        return reached
    }

    /** A double tap: closer at that point, or the whole picture again. */
    fun toggle(at: Offset) {
        if (zoomed) reset() else change(at, Offset.Zero, DOUBLE_TAP)
    }

    fun reset() {
        between = false
        set(1f, Offset.Zero)
    }

    private fun set(to: Float, at: Offset) {
        val x = ((picture.width * to - box.width) / 2).coerceAtLeast(0f)
        val y = ((picture.height * to - box.height) / 2).coerceAtLeast(0f)
        scale = to
        offset = Offset(at.x.coerceIn(-x, x), at.y.coerceIn(-y, y))
    }

    companion object {
        /** 4K on a phone held upright is one pixel for one at about 3.5. */
        const val MAX = 8f
        const val DOUBLE_TAP = 2.5f
        private const val LIMIT_NEAR = 1.05f
    }
}

/** Two fingers zoom and move; one finger moves a zoomed picture. A touch that does neither is left to the taps. [onLimit]: [VideoZoom.change] reached one. */
suspend fun PointerInputScope.zoomGestures(zoom: VideoZoom, onLimit: () -> Unit = {}) = awaitEachGesture {
    awaitFirstDown(requireUnconsumed = false)
    var moved = Offset.Zero
    var active = false
    do {
        val e = awaitPointerEvent()
        val two = e.changes.count { it.pressed } >= 2
        val pan = e.calculatePan()
        moved += pan
        if (two || (zoom.zoomed && moved.getDistance() > viewConfiguration.touchSlop)) active = true
        if (active) {
            val c = e.calculateCentroid(useCurrent = false)
            if (c != Offset.Unspecified && (two || zoom.zoomed)) if (zoom.change(c, pan, if (two) e.calculateZoom() else 1f)) onLimit()
            e.changes.forEach { if (it.positionChanged()) it.consume() }
        }
    } while (e.changes.any { it.pressed })
}
