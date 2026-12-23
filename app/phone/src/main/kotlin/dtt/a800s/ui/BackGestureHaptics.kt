package dtt.a800s.ui

import dtt.a800s.ui.haptics.HapticEvent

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
