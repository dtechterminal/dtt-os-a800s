package dtt.a800s.live

import android.app.ActivityManager
import android.content.Context
import android.net.wifi.WifiManager
import android.os.Build
import android.os.PowerManager
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.LiveFrame
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow

/**
 * The platform Wi-Fi lock(s) behind [LiveWifiLock]: [AndroidWifiLocks] on a phone, a fake in
 * tests. Not reference-counted ([LiveWifiLock] counts): one [acquire], one [release].
 */
interface WifiLocks {
    /** Takes the lock(s); returns what was taken, for the log ("low latency"). Throws if refused. */
    fun acquire(): String

    /** Lets go of whatever [acquire] took. Safe to call when nothing is held. */
    fun release()

    /** For the log: what the lock depends on right now (screen, this process's importance). */
    fun conditions(): String = ""
}

/**
 * The full app's Wi-Fi lock for live video (app/README.md "Wi-Fi lock for live video"): held
 * while at least one live stream is playing in this process (the Live screen and its
 * picture-in-picture, the Home picture when it is live, the "A800S live" car view through
 * [dtt.a800s.car.LiveBridgeProvider], the media card's live artwork), released when the last
 * one stops. Every stream takes a [Hold] and closes it in a `finally` ([holdingWifi]); a hold
 * closes once however often it is closed; [releaseAll] drops everything (the link went down).
 *
 * Acquire and release are logged to [AppLog] (tag `DttWifiLock`) with who holds it, how long it
 * was held and, from [WifiLocks.conditions], whether Android will honour it (low-latency mode
 * needs the screen on and this app in the foreground).
 */
class LiveWifiLock(
    private val locks: WifiLocks,
    private val nowMs: () -> Long = System::currentTimeMillis,
    private val info: (String) -> Unit = { AppLog.i(TAG, it) },
    private val warn: (String, Throwable?) -> Unit = { m, t -> AppLog.w(TAG, m, t) },
) {
    /** One stream's share of the lock. Not a data class: holds are told apart by identity. */
    inner class Hold internal constructor(val who: String) : AutoCloseable {
        override fun close() = release(this)
        override fun toString() = who
    }

    private val holds = LinkedHashSet<Hold>()
    private var platformHeld = false
    private var sinceMs = 0L

    /** Who holds it now, oldest first. */
    val holders: List<String> @Synchronized get() = holds.map { it.who }

    /** True while the platform lock is taken. */
    val isHeld: Boolean @Synchronized get() = platformHeld

    /** Adds [who] as a holder; the platform lock is taken with the first one. Close the result when done. */
    @Synchronized
    fun acquire(who: String): Hold {
        val h = Hold(who)
        holds += h
        if (holds.size == 1) sinceMs = nowMs()
        if (!platformHeld) {
            try {
                val what = locks.acquire()
                platformHeld = true
                info("acquired ($what) for $who${locks.conditions().let { if (it.isEmpty()) "" else "; $it" }}")
            } catch (e: Exception) {
                // No Wi-Fi service, or a refusal: the video plays without the lock.
                warn("not acquired for $who", e)
            }
        } else {
            info("$who also holds it (${holds.size} holders: ${holders.joinToString()})")
        }
        return h
    }

    /** Drops every holder and the platform lock (the camera link went down). */
    @Synchronized
    fun releaseAll(why: String) {
        if (holds.isEmpty()) return
        val who = holders.joinToString()
        holds.clear()
        dropPlatform("$why (holders: $who)")
    }

    @Synchronized
    private fun release(h: Hold) {
        if (!holds.remove(h)) return // closed before, or by releaseAll
        if (holds.isEmpty()) dropPlatform("${h.who} stopped")
        else info("${h.who} stopped; still held for ${holders.joinToString()}")
    }

    private fun dropPlatform(why: String) {
        val heldMs = nowMs() - sinceMs
        if (!platformHeld) return
        platformHeld = false
        try {
            locks.release()
        } catch (e: Exception) {
            warn("release failed", e)
        }
        info("released after ${heldMs / 1000} s: $why")
    }

    companion object {
        const val TAG = "DttWifiLock"
    }
}

/**
 * This flow, holding [lock] as [who] from its first item until it ends, fails or is cancelled
 * (the collector stopped: screen stopped, stream ended, car view hidden).
 */
fun <T> Flow<T>.holdingWifi(lock: LiveWifiLock, who: String): Flow<T> = flow {
    var hold: LiveWifiLock.Hold? = null
    try {
        collect { item ->
            if (hold == null) hold = lock.acquire(who)
            emit(item)
        }
    } finally {
        hold?.close()
    }
}

/** This repository, with every live stream ([CameraRepository.live]) holding [lock] as [who]. */
fun CameraRepository.holdingWifiForLive(lock: LiveWifiLock, who: String): CameraRepository {
    val inner = this
    return object : CameraRepository by inner {
        override fun live(camera: CameraSide): Flow<LiveFrame> = inner.live(camera).holdingWifi(lock, "$who ${camera.name.lowercase()}")
    }
}

/**
 * [WifiLocks] on Android: a [WifiManager.WIFI_MODE_FULL_LOW_LATENCY] lock and, on Android 10–13
 * only, a [WifiManager.WIFI_MODE_FULL_HIGH_PERF] one, both not reference-counted. Needs
 * `android.permission.WAKE_LOCK` (a normal permission).
 *
 * - Low latency (API 29+) turns off the Wi-Fi power save and asks the driver for low latency, but
 *   only while the screen is on and this app is in the foreground (a visible activity, also in
 *   picture-in-picture). A foreground service is not enough.
 * - High perf on Android 10–13 keeps power save off with the screen off and in the background,
 *   i.e. also during Android Auto. Android 14 turned every high-perf request into a low-latency
 *   one, so there it would only be a second copy of the first lock.
 */
class AndroidWifiLocks(context: Context) : WifiLocks {
    private val app = context.applicationContext
    private val wifi = app.getSystemService(WifiManager::class.java)
    private val power = app.getSystemService(PowerManager::class.java)

    private val lowLatency: WifiManager.WifiLock? =
        wifi?.createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "dtt.a800s:live-low-latency")?.apply { setReferenceCounted(false) }

    @Suppress("DEPRECATION") // deprecated in 34, where it is not used
    private val highPerf: WifiManager.WifiLock? =
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            wifi?.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "dtt.a800s:live-high-perf")?.apply { setReferenceCounted(false) }
        } else null

    override fun acquire(): String {
        val ll = lowLatency ?: throw IllegalStateException("no Wi-Fi service")
        ll.acquire()
        try {
            highPerf?.acquire()
        } catch (e: RuntimeException) {
            ll.release()
            throw e
        }
        return if (highPerf != null) "low latency + high perf" else "low latency"
    }

    override fun release() {
        listOfNotNull(highPerf, lowLatency).forEach { l -> if (l.isHeld) l.release() }
    }

    override fun conditions(): String {
        val screen = if (power?.isInteractive == true) "screen on" else "screen off"
        val me = ActivityManager.RunningAppProcessInfo().also(ActivityManager::getMyMemoryState)
        return "$screen, ${importance(me.importance)}"
    }

    private fun importance(i: Int): String = when (i) {
        ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND -> "app in the foreground (low latency applies)"
        ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND_SERVICE -> "app is a foreground service only (low latency waits for the foreground)"
        else -> "app importance $i (low latency waits for the foreground)"
    }
}
