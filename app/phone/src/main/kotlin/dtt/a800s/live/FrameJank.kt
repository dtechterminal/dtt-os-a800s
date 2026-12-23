package dtt.a800s.live

import android.os.Build
import android.view.SurfaceControl
import android.view.SurfaceView
import androidx.annotation.RequiresApi
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.Locale

/** The compositor's view of one live session's frames (`SurfaceControl.JankData`, Android 17 QPR2). */
data class JankSummary(
    val frames: Int,
    /** Frames that missed their intended display time, by any cause. */
    val janky: Int,
    val byApp: Int,
    val byComposer: Int,
    val byOther: Int,
    /** Frames never shown: replaced by a newer frame before reaching the display. */
    val dropped: Int,
    /** Actual minus intended present time, over frames that had both (null if none had). */
    val lateP50Ms: Double?,
    val lateP95Ms: Double?,
    val lateMaxMs: Double?,
    /** The longest gap between two presented frames (a stall), null with fewer than two. */
    val longestGapMs: Double?,
) {
    fun line(): String = buildString {
        append("$frames frames, $janky janky (app $byApp, compositor $byComposer, other $byOther), $dropped dropped")
        if (lateP50Ms != null) append(", late p50 %.1f ms p95 %.1f ms max %.1f ms".format(Locale.ROOT, lateP50Ms, lateP95Ms, lateMaxMs))
        if (longestGapMs != null) append(", longest gap %.0f ms".format(Locale.ROOT, longestGapMs))
    }
}

/**
 * Counts jank data batches (pure; unit-tested). Values follow `SurfaceControl.JankData`:
 * jank type bits [JANK_COMPOSER], [JANK_APPLICATION], [JANK_OTHER]; present times
 * [PRESENTATION_TIME_UNSET] (not presented, or no desired time) and [PRESENTATION_TIME_UNKNOWN].
 */
class JankTally {
    private var frames = 0
    private var janky = 0
    private var app = 0
    private var composer = 0
    private var other = 0
    private var dropped = 0
    private val late = ArrayList<Long>()
    private var lastPresent = 0L
    private var longestGap = -1L

    /** One frame. [presentNs] and [desiredNs] are null where the platform has no present times (before 37.2). */
    fun add(jankType: Int, presentNs: Long?, desiredNs: Long?) {
        frames++
        if (jankType != 0) janky++
        if (jankType and JANK_APPLICATION != 0) app++
        if (jankType and JANK_COMPOSER != 0) composer++
        if (jankType and JANK_OTHER != 0) other++
        if (presentNs == null || presentNs == PRESENTATION_TIME_UNKNOWN) return
        if (presentNs == PRESENTATION_TIME_UNSET) {
            dropped++
            return
        }
        if (desiredNs != null && desiredNs != PRESENTATION_TIME_UNSET && desiredNs > 0 && late.size < MAX_SAMPLES) {
            late += (presentNs - desiredNs).coerceAtLeast(0)
        }
        if (lastPresent > 0 && presentNs > lastPresent) longestGap = maxOf(longestGap, presentNs - lastPresent)
        if (presentNs > lastPresent) lastPresent = presentNs
    }

    fun summary(): JankSummary {
        val sorted = late.sorted()
        fun ms(ns: Long) = ns / 1e6
        fun at(q: Int) = sorted.takeIf { it.isNotEmpty() }?.let { ms(it[(it.size * q / 100).coerceAtMost(it.size - 1)]) }
        return JankSummary(
            frames, janky, app, composer, other, dropped,
            lateP50Ms = at(50), lateP95Ms = at(95), lateMaxMs = sorted.lastOrNull()?.let(::ms),
            longestGapMs = longestGap.takeIf { it >= 0 }?.let(::ms),
        )
    }

    companion object {
        const val JANK_COMPOSER = 1
        const val JANK_APPLICATION = 2
        const val JANK_OTHER = 4
        const val PRESENTATION_TIME_UNSET = 0L
        const val PRESENTATION_TIME_UNKNOWN = -1L
        private const val MAX_SAMPLES = 20_000
    }
}

/**
 * `SurfaceView.registerOnJankDataListener` (Android 17 QPR2) on a live view's SurfaceView: register
 * when its Surface is created, [stop] when it is destroyed. Callbacks come on the thread that
 * delivers them; the tally is guarded.
 */
@RequiresApi(Build.VERSION_CODES.CINNAMON_BUN)
class SurfaceJank private constructor(private val registration: SurfaceControl.OnJankDataListenerRegistration, private val tally: JankTally) {

    /** Flushes what the compositor still holds, unregisters, and returns the session's figures. */
    fun stop(): JankSummary {
        runCatching { registration.flush() }
        runCatching { registration.removeAfter(0) }
        return synchronized(tally) { tally.summary() }
    }

    companion object {
        /** Null below Android 17 QPR2, where the SurfaceView API does not exist. */
        fun start(view: SurfaceView): SurfaceJank? {
            if (Build.VERSION.SDK_INT_FULL < Build.VERSION_CODES_FULL.CINNAMON_BUN_2) return null
            val tally = JankTally()
            val reg = view.registerOnJankDataListener(Runnable::run) { batch ->
                synchronized(tally) {
                    for (d in batch) tally.add(d.jankType, d.presentTimeNanos, d.desiredPresentTimeNanos)
                }
            }
            return SurfaceJank(reg, tally)
        }
    }
}

/**
 * The last live session's figures, for System › Diagnostics and the log (tag `DttLive`). In memory
 * only. The car's live view runs in the `dtt.a800s.live` package, so its sessions show only in its log.
 */
object LiveDiagnostics {
    data class Session(
        val where: String,
        val latency: LivePlayer.Latency?,
        /** Null when the compositor's figures are not available; [jankNote] says why. */
        val jank: JankSummary?,
        val jankNote: String?,
        val endedAtMs: Long,
    )

    private val _last = MutableStateFlow<Session?>(null)
    val last: StateFlow<Session?> = _last.asStateFlow()

    /** Text for a surface that cannot report jank: the phone's Live and Home draw through a TextureView. */
    const val TEXTURE_VIEW = "Not available: this view draws through a TextureView"
    const val NEEDS_37_2 = "Not available: needs Android 17 QPR2"

    fun record(s: Session) {
        _last.value = s
        val lat = s.latency?.let {
            "latency p50 %.1f ms p95 %.1f ms over %d frames, %d dropped by the player".format(Locale.ROOT, it.p50Ms, it.p95Ms, it.frames, it.dropped)
        } ?: "no frames"
        AppLog.i("DttLive", "live session (${s.where}): $lat; compositor: ${s.jank?.line() ?: s.jankNote}")
    }
}
