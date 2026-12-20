package dtt.a800s.live

import android.content.Context
import android.os.Build
import android.os.PowerManager
import android.os.SystemClock
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.launch

/**
 * One reading of the phone's own heat (never the camera's).
 *
 * @param status `PowerManager.THERMAL_STATUS_*` (0 none … 6 shutdown).
 * @param headroom `PowerManager.getThermalHeadroom` for [PhoneHeatMonitor.FORECAST_S] ahead (1.0 is
 *   where the phone starts throttling hard); null below Android 11, when the phone has no estimate
 *   (NaN) or between allowed calls.
 * @param atMs `SystemClock.elapsedRealtime()` of the reading.
 */
data class PhoneHeatReading(val status: Int, val headroom: Float?, val atMs: Long)

/** What the live view does about the phone's heat. Recording on the camera is never touched. */
enum class PhoneLiveMode {
    /** Every frame is decoded and shown. */
    NORMAL,

    /** Only key frames are decoded: the camera has no lighter stream or lower frame rate to ask for (API §7). */
    REDUCED,

    /** The stream is stopped (the viewer slot is freed) until the phone cools or the owner taps to resume. */
    PAUSED,
}

/**
 * The phone-heat policy for the live view, with hysteresis (pure; unit-tested).
 *
 * - **Reduce** when the forecast headroom is ≥ [HOT_HEADROOM] or the status is SEVERE (3) or worse.
 * - **Pause** when the status is CRITICAL (4) or worse. A tap ([resume]) goes back to reduced; it
 *   pauses again only if the status climbs past the one the owner overrode.
 * - **Restore** only after the phone has stayed cool for [coolDwellMs]: from paused to reduced once
 *   the status is below CRITICAL, from reduced to normal once the status is MODERATE (2) or lower
 *   and the headroom (when known) is below [COOL_HEADROOM].
 */
class ThermalPolicy(private val coolDwellMs: Long = COOL_DWELL_MS) {
    var mode: PhoneLiveMode = PhoneLiveMode.NORMAL
        private set

    private var coolSince: Long? = null
    private var overrideStatus: Int? = null
    private var lastStatus = STATUS_NONE

    fun onReading(r: PhoneHeatReading): PhoneLiveMode {
        lastStatus = r.status
        val critical = r.status >= STATUS_CRITICAL
        val hot = r.status >= STATUS_SEVERE || (r.headroom != null && r.headroom >= HOT_HEADROOM)
        val cool = r.status <= STATUS_MODERATE && (r.headroom == null || r.headroom < COOL_HEADROOM)
        if (!critical) overrideStatus = null
        val overridden = overrideStatus?.let { r.status <= it } == true
        when {
            critical && !overridden -> { mode = PhoneLiveMode.PAUSED; coolSince = null }
            critical -> { mode = PhoneLiveMode.REDUCED; coolSince = null }
            mode == PhoneLiveMode.PAUSED -> if (dwelt(r.atMs)) mode = PhoneLiveMode.REDUCED
            hot -> { mode = PhoneLiveMode.REDUCED; coolSince = null }
            mode == PhoneLiveMode.REDUCED -> if (!cool) coolSince = null else if (dwelt(r.atMs)) mode = PhoneLiveMode.NORMAL
            else -> coolSince = null
        }
        return mode
    }

    /** The owner tapped "resume" while paused: live view comes back reduced. */
    fun resume(): PhoneLiveMode {
        if (mode == PhoneLiveMode.PAUSED) {
            overrideStatus = lastStatus
            mode = PhoneLiveMode.REDUCED
            coolSince = null
        }
        return mode
    }

    private fun dwelt(now: Long): Boolean {
        val since = coolSince ?: now.also { coolSince = it }
        if (now - since < coolDwellMs) return false
        coolSince = null
        return true
    }

    companion object {
        const val HOT_HEADROOM = 0.85f
        const val COOL_HEADROOM = 0.70f
        const val COOL_DWELL_MS = 30_000L

        // PowerManager.THERMAL_STATUS_* (API 29), as values so the policy runs on the JVM.
        const val STATUS_NONE = 0
        const val STATUS_MODERATE = 2
        const val STATUS_SEVERE = 3
        const val STATUS_CRITICAL = 4
    }
}

/**
 * The phone's thermal status (`addThermalStatusListener`, Android 10) and forecast headroom
 * (`getThermalHeadroom`, Android 11; at most one call a second, so it is polled every
 * [POLL_MS] and on status changes no sooner than [MIN_HEADROOM_INTERVAL_MS] after the last call).
 * Collect only while the live view is on screen.
 */
class PhoneHeatMonitor(private val context: Context) {

    fun readings(): Flow<PhoneHeatReading> = callbackFlow {
        val pm = context.getSystemService(PowerManager::class.java)
        if (pm == null) {
            awaitClose()
            return@callbackFlow
        }
        val status = MutableStateFlow(pm.currentThermalStatus)
        var headroom: Float? = null
        var headroomAt = Long.MIN_VALUE
        fun read(s: Int): PhoneHeatReading {
            val now = SystemClock.elapsedRealtime()
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && now - headroomAt >= MIN_HEADROOM_INTERVAL_MS) {
                headroomAt = now
                headroom = pm.getThermalHeadroom(FORECAST_S).takeUnless { it.isNaN() }
            }
            return PhoneHeatReading(s, headroom, now)
        }
        val listener = PowerManager.OnThermalStatusChangedListener { s ->
            AppLog.i(TAG, "phone thermal status $s")
            status.value = s
        }
        pm.addThermalStatusListener(Runnable::run, listener)
        launch { status.collect { trySend(read(it)) } }
        launch {
            while (true) {
                delay(POLL_MS)
                trySend(read(status.value))
            }
        }
        awaitClose { pm.removeThermalStatusListener(listener) }
    }.flowOn(Dispatchers.Default)

    companion object {
        private const val TAG = "DttHeat"
        const val FORECAST_S = 10
        const val POLL_MS = 10_000L
        const val MIN_HEADROOM_INTERVAL_MS = 1_500L
    }
}
