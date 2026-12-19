package dtt.a800s.camera.logic

import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Thermal

/**
 * UI-10 and the normative client rules of API §6 (still) and §7 (live), as a pure function.
 *
 * - The still refreshes every `Dtt-Refresh-S`, clamped to 2–5 s, only while the picture is on
 *   screen: not when the sheet is raised, the app is in the background or the screen is off.
 * - Live starts only on tap, or when the picture stays in view for [DWELL_MS] (8 s, the API's
 *   suggestion). Stills stop while live plays. Live stops when the sheet is raised, the app goes
 *   to the background or the screen turns off.
 * - Heat: no live at step 2+ or when the camera lists `live_off` (the server would end it anyway).
 */
object PictureRules {
    const val DWELL_MS = 8_000L
    const val MIN_REFRESH_S = 2
    const val MAX_REFRESH_S = 5
    const val DEFAULT_REFRESH_S = 3

    enum class Mode { OFF, STILL, LIVE }

    data class Situation(
        /** Activity at least STARTED and the screen on. */
        val foreground: Boolean,
        /** The picture is the visible destination (Home on top of the back stack). */
        val pictureOnScreen: Boolean,
        val sheetRaised: Boolean,
        val connected: Boolean,
        val stillSupported: Boolean = true,
        val liveSupported: Boolean = true,
        /** Heat or a server refusal: live is not allowed now. */
        val liveBlocked: Boolean = false,
        /** The user tapped for live (full-screen Live is its own destination; this is the inline case). */
        val liveTapped: Boolean = false,
        /** When the picture became continuously visible, in the caller's monotonic clock; null if not visible. */
        val visibleSinceMs: Long? = null,
    )

    fun mode(s: Situation, nowMs: Long): Mode {
        val visible = s.foreground && s.pictureOnScreen && !s.sheetRaised && s.connected
        if (!visible) return Mode.OFF
        val liveAllowed = s.liveSupported && !s.liveBlocked
        if (liveAllowed) {
            if (s.liveTapped) return Mode.LIVE
            val since = s.visibleSinceMs
            if (since != null && nowMs - since >= DWELL_MS) return Mode.LIVE
        }
        return if (s.stillSupported) Mode.STILL else Mode.OFF
    }

    /** When [mode] may change by itself (the dwell running out), or null if only an input change can change it. */
    fun nextChangeAtMs(s: Situation, nowMs: Long): Long? {
        if (mode(s, nowMs) == Mode.LIVE) return null
        // OFF counts too while visible: a camera without stills (Phase 1) still goes live after the dwell.
        if (!(s.foreground && s.pictureOnScreen && !s.sheetRaised && s.connected)) return null
        if (!s.liveSupported || s.liveBlocked || s.liveTapped) return null
        val since = s.visibleSinceMs ?: return null
        return since + DWELL_MS
    }

    /** `Dtt-Refresh-S`, never faster than 2 s and never slower than 5 s while on screen. */
    fun refreshIntervalS(serverHintS: Int?): Int = (serverHintS ?: DEFAULT_REFRESH_S).coerceIn(MIN_REFRESH_S, MAX_REFRESH_S)

    fun liveBlockedByHeat(thermal: Thermal?): Boolean =
        thermal != null && ((thermal.step ?: 0) >= 2 || "live_off" in thermal.actions)

    /** What to do when the camera ends a live stream (API §7, "Server stop rules"). */
    sealed interface EndAction {
        /** Reconnect at once if the view is still visible (`session_limit`, `slow_client`, recorder restart). */
        data object Reconnect : EndAction

        /** Fall back to stills and do not retry live for [retryAfterMs]. */
        data class StillsFor(val retryAfterMs: Long) : EndAction

        /** Fall back to stills until the heat step drops. */
        data object StillsUntilCool : EndAction
    }

    fun onLiveEnded(code: String): EndAction = when (code) {
        ErrorCodes.SESSION_LIMIT, ErrorCodes.SLOW_CLIENT, "recorder_restart", "stream_restart" -> EndAction.Reconnect
        ErrorCodes.HEAT -> EndAction.StillsUntilCool
        ErrorCodes.TOO_MANY_VIEWERS -> EndAction.StillsFor(5_000)
        else -> EndAction.StillsFor(15_000)
    }
}
