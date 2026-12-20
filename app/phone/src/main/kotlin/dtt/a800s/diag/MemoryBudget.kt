package dtt.a800s.diag

import android.app.MemoryBudgetManager
import android.content.Context
import android.os.Build
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import androidx.annotation.RequiresApi
import java.util.concurrent.atomic.AtomicLong

/** The process memory budget while the live view plays (pure; unit-tested). */
object LiveMemoryBudget {
    /** Room above what the process already uses when the live view starts. */
    const val HEADROOM_BYTES = 48L * 1024 * 1024

    /** Input frames the player may hold: its backlog limit plus the frame being fed and one arriving. */
    const val FRAMES = 6 + 2

    /**
     * What the live view promises to stay under: today's usage, the headroom, one decoded ARGB
     * picture (the simulated camera's JPEG path) and [FRAMES] compressed access units, each at
     * most a quarter of a raw 4:2:0 frame. Decoded video frames are graphics buffers, which the
     * budget does not count (MemoryBudgetManager docs).
     */
    fun bytes(currentUsage: Long, width: Int, height: Int): Long {
        val px = width.coerceAtLeast(1).toLong() * height.coerceAtLeast(1)
        return currentUsage.coerceAtLeast(0) + HEADROOM_BYTES + px * 4 + FRAMES * (px * 3 / 2 / 4)
    }

    /** Over-budget callbacks come up to once a second; trimming more often than this does nothing useful. */
    const val TRIM_EVERY_MS = 10_000L
}

/**
 * Android 17 QPR2 `MemoryBudgetManager` around a live session: [start] registers the over-budget
 * listener (on its own thread, before the budget is set, as the docs ask), then sets a process
 * budget from [LiveMemoryBudget]; [stop] clears it. Over budget, [trim] runs at most every
 * [LiveMemoryBudget.TRIM_EVERY_MS] (it should drop caches and decoder queues). No-op before 37.2.
 */
class LiveMemoryGuard(private val context: Context, private val trim: () -> Unit) {
    private var active: Any? = null // Session on 37.2+, Any so older phones never load it

    fun start(width: Int, height: Int) {
        stop()
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN) return
        if (Build.VERSION.SDK_INT_FULL < Build.VERSION_CODES_FULL.CINNAMON_BUN_2) return
        active = Session.open(context, width, height, trim)
    }

    fun stop() {
        val s = active
        active = null
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.CINNAMON_BUN && s is Session) s.close()
    }

    @RequiresApi(Build.VERSION_CODES.CINNAMON_BUN)
    private class Session(private val mbm: MemoryBudgetManager, private val thread: HandlerThread, private val listener: MemoryBudgetManager.OnOverBudgetListener) {
        fun close() {
            // A Session only exists on 37.2+ (see open); the check is here for lint.
            if (Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.CINNAMON_BUN_2) {
                runCatching { mbm.unregisterProcessOverBudgetListener(listener) }
                runCatching { mbm.clearProcessBudget() }
            }
            thread.quitSafely()
        }

        companion object {
            fun open(context: Context, width: Int, height: Int, trim: () -> Unit): Session? {
                if (Build.VERSION.SDK_INT_FULL < Build.VERSION_CODES_FULL.CINNAMON_BUN_2) return null
                val mbm = context.getSystemService(MemoryBudgetManager::class.java) ?: return null
                val thread = HandlerThread("dtt-memory-budget").apply { start() }
                val lastTrim = AtomicLong(Long.MIN_VALUE / 2)
                val listener = MemoryBudgetManager.OnOverBudgetListener { budget ->
                    val now = SystemClock.elapsedRealtime()
                    val last = lastTrim.get()
                    if (now - last >= LiveMemoryBudget.TRIM_EVERY_MS && lastTrim.compareAndSet(last, now)) {
                        Log.i(TAG, "over the live view's memory budget ($budget bytes): trimming")
                        trim()
                    }
                }
                return try {
                    mbm.registerProcessOverBudgetListener(thread.looper, listener)
                    val budget = LiveMemoryBudget.bytes(mbm.processCurrentUsageBytes, width, height)
                    try {
                        mbm.setProcessBudgetBytes(budget)
                        Log.i(TAG, "live view memory budget ${budget / 1024 / 1024} MB (stream ${width}x$height)")
                    } catch (e: IllegalArgumentException) {
                        // 37.2 throws when the budget is above a system or manifest limit; the stricter limit applies anyway.
                        Log.i(TAG, "live view memory budget not set: ${e.message}")
                    }
                    Session(mbm, thread, listener)
                } catch (e: RuntimeException) {
                    Log.w(TAG, "memory budgets unavailable", e)
                    runCatching { mbm.unregisterProcessOverBudgetListener(listener) }
                    thread.quitSafely()
                    null
                }
            }
        }
    }

    private companion object {
        const val TAG = "DttDiag"
    }
}
