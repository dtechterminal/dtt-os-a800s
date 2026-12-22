package dtt.a800s.ui.haptics

import android.annotation.SuppressLint
import android.os.Build
import android.os.SystemClock
import android.view.HapticFeedbackConstants
import android.view.View
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalView

/**
 * Semantic haptic events: screens say what happened, [Haptics] picks the platform effect.
 * The same contract as another app of ours, trimmed to what this app does.
 */
enum class HapticEvent {
    /** A button, card or row press. */
    Press,

    /** A digit or key of a code entry. */
    Key,

    /** A detent: tab, segment, chip, picker step, camera switch. */
    Tick,

    /** A gesture crossed its commit threshold: predictive back past 50 %. */
    Armed,

    /** A gesture committed: back gesture released past the threshold. */
    Commit,
    ToggleOn,
    ToggleOff,

    /** Long press, e.g. starting a selection. */
    LongPress,

    /** A finished outcome: paired, clip locked, update installed. */
    Success,

    /** A soft failure or a serious arrival: heat warning, SD card full. */
    Warning,

    /** A failure: wrong code, action refused. */
    Error,
}

/**
 * The one entry point for haptics. It uses [View.performHapticFeedback], which needs no VIBRATE
 * permission and honours the system's touch-feedback setting. Each event maps to a
 * [HapticFeedbackConstants] effect, with a fallback below the API level that added it, and a
 * minimum interval so fast repeats (a fling through a list, a held key) do not buzz.
 *
 * The shared components (`ui/common`: BoardRow, GroupButton, BigButton, PictureIconButton, Segmented,
 * the back button, PressTextButton) give their own touch, so their callers don't. AppNav's `go` and
 * `back` press too, for what is clickable without such a component; the interval makes one touch of
 * both. An outcome (Success, Warning, Error) comes from [HapticOutcomes] or [HapticChanges].
 */
class Haptics internal constructor(private val view: View) {
    fun perform(event: HapticEvent) {
        if (!HapticGate.allow(event, SystemClock.uptimeMillis())) return
        view.performHapticFeedback(effectFor(event))
    }
}

/** A switch the user moved to [on]. */
fun Haptics.toggle(on: Boolean) = perform(if (on) HapticEvent.ToggleOn else HapticEvent.ToggleOff)

/** [action] for an onClick, with [event] first. */
fun Haptics.onClick(event: HapticEvent = HapticEvent.Press, action: () -> Unit): () -> Unit = { perform(event); action() }

/** A [Haptics] bound to the current window's view. */
@Composable
fun rememberHaptics(): Haptics {
    val view = LocalView.current
    return remember(view) { Haptics(view) }
}

/**
 * The effect for [event] on API level [sdk]. Every constant is a plain int: on a phone older than
 * the constant, performHapticFeedback just does nothing, so gating here is about choosing a
 * fallback that does something, not about avoiding a crash (hence the InlinedApi suppression).
 */
@SuppressLint("InlinedApi")
internal fun effectFor(event: HapticEvent, sdk: Int = Build.VERSION.SDK_INT): Int = when (event) {
    HapticEvent.Press -> HapticFeedbackConstants.VIRTUAL_KEY
    HapticEvent.Key -> HapticFeedbackConstants.KEYBOARD_TAP
    HapticEvent.Tick -> if (sdk >= 34) HapticFeedbackConstants.SEGMENT_TICK else HapticFeedbackConstants.CLOCK_TICK
    HapticEvent.Armed -> if (sdk >= 34) HapticFeedbackConstants.GESTURE_THRESHOLD_ACTIVATE else HapticFeedbackConstants.CLOCK_TICK
    HapticEvent.Commit -> if (sdk >= 30) HapticFeedbackConstants.GESTURE_END else HapticFeedbackConstants.VIRTUAL_KEY
    HapticEvent.ToggleOn -> if (sdk >= 34) HapticFeedbackConstants.TOGGLE_ON else HapticFeedbackConstants.CLOCK_TICK
    HapticEvent.ToggleOff -> if (sdk >= 34) HapticFeedbackConstants.TOGGLE_OFF else HapticFeedbackConstants.CLOCK_TICK
    HapticEvent.LongPress -> HapticFeedbackConstants.LONG_PRESS
    HapticEvent.Success -> if (sdk >= 30) HapticFeedbackConstants.CONFIRM else HapticFeedbackConstants.VIRTUAL_KEY
    HapticEvent.Warning, HapticEvent.Error ->
        if (sdk >= 30) HapticFeedbackConstants.REJECT else HapticFeedbackConstants.LONG_PRESS
}

/** Minimum time between two of the same event (the same intervals). */
internal fun minIntervalMs(event: HapticEvent): Long = when (event) {
    HapticEvent.Press -> 100
    HapticEvent.Key, HapticEvent.Tick -> 70
    HapticEvent.Armed, HapticEvent.Commit, HapticEvent.ToggleOn, HapticEvent.ToggleOff -> 90
    HapticEvent.LongPress -> 120
    HapticEvent.Success -> 140
    HapticEvent.Warning -> 160
    HapticEvent.Error -> 180
}

/** Per-event throttle shared by the whole app (one motor). */
internal object HapticGate {
    private val last = LongArray(HapticEvent.entries.size) { Long.MIN_VALUE / 2 }

    @Synchronized
    fun allow(event: HapticEvent, nowMs: Long): Boolean {
        val i = event.ordinal
        if (nowMs - last[i] < minIntervalMs(event)) return false
        last[i] = nowMs
        return true
    }

    @Synchronized
    internal fun reset() = last.fill(Long.MIN_VALUE / 2)
}
