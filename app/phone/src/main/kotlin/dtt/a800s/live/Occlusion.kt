package dtt.a800s.live

import android.app.Activity
import android.os.Build
import android.view.WindowManager
import android.window.TrustedPresentationThresholds
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.emptyFlow
import java.util.function.Consumer

/**
 * When the live view's window counts as covered (pure; unit-tested).
 *
 * `WindowManager.registerTrustedPresentationListener` (Android 15) reports whether the app's own
 * window is on screen within thresholds. It sees the whole window, not the video inside it; Live
 * fills the window with video, so "less than [minFractionRendered] of the window shows" is "the
 * picture is covered" (a full-screen overlay, the pulled-down shade, another app on top in a split
 * that hides it). On Android 17 QPR2 the strict mode signals occlusion only when the system is
 * certain the covering windows are opaque, so a translucent overlay never pauses the video.
 */
object OcclusionRule {
    data class Thresholds(val minAlpha: Float, val minFractionRendered: Float, val stabilityMs: Int, val strict: Boolean)

    const val SDK_FULL_35 = 3_500_000
    const val SDK_FULL_37_2 = 3_700_002

    /** Null before Android 15, where the listener does not exist (the video then never pauses for cover). */
    fun forSdk(sdkFull: Int): Thresholds? = when {
        sdkFull < SDK_FULL_35 -> null
        else -> Thresholds(minAlpha = 0.1f, minFractionRendered = 0.01f, stabilityMs = 500, strict = sdkFull >= SDK_FULL_37_2)
    }
}

/**
 * True while the activity's window is presented, false while it is covered (see [OcclusionRule]).
 * Empty before Android 15. Ignore it in picture-in-picture: the scaled-down window can read as
 * "barely rendered" although it is the whole point.
 */
fun windowPresented(activity: Activity): Flow<Boolean> {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.VANILLA_ICE_CREAM) return emptyFlow()
    val sdkFull = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) Build.VERSION.SDK_INT_FULL else Build.VERSION.SDK_INT * 100_000
    val t = OcclusionRule.forSdk(sdkFull) ?: return emptyFlow()
    return callbackFlow {
        val wm = activity.getSystemService(WindowManager::class.java)
        val token = activity.window?.attributes?.token
        if (wm == null || token == null) {
            awaitClose()
            return@callbackFlow
        }
        val thresholds = if (t.strict && Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA &&
            Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.CINNAMON_BUN_2
        ) {
            TrustedPresentationThresholds(t.minAlpha, t.minFractionRendered, t.stabilityMs, TrustedPresentationThresholds.SIGNAL_MODE_STRICT_OCCLUSION)
        } else {
            TrustedPresentationThresholds(t.minAlpha, t.minFractionRendered, t.stabilityMs)
        }
        val listener = Consumer<Boolean> { presented ->
            AppLog.d("DttLive", "window ${if (presented) "presented" else "covered"}")
            trySend(presented)
        }
        try {
            wm.registerTrustedPresentationListener(token, thresholds, Runnable::run, listener)
        } catch (e: RuntimeException) {
            AppLog.w("DttLive", "trusted presentation listener refused", e)
            awaitClose()
            return@callbackFlow
        }
        awaitClose { runCatching { wm.unregisterTrustedPresentationListener(listener) } }
    }.distinctUntilChanged()
}
