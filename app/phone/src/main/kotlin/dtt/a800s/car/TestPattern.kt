package dtt.a800s.car

import android.graphics.Color
import android.graphics.Paint
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.view.Surface
import dtt.a800s.diag.AppLog

/**
 * A frame-rate test source for the car surface (debug builds only; see [CarRearViewScreen]).
 *
 * It draws like a video decoder delivers: on its own clock at [fps], not on the display's vsync,
 * so a compositor that runs slower drops frames instead of slowing the source. Each frame is
 * unique and shows what was lost:
 * - a strip of [fps] cells with only the current frame's cell lit. At full rate every cell flickers in
 *   turn; at half rate every other cell stays dark;
 * - a bar that crosses the picture once a second (smooth at 60, steps at 30);
 * - the frame number and the rate it actually produced over the last second.
 *
 * Measure what reached the car with `dumpsys SurfaceFlinger --timestats` (this app's layer).
 */
class TestPattern(private val fps: Int) {
    private val thread = HandlerThread("dtt-test-pattern").apply { start() }
    private val handler = Handler(thread.looper)
    private val periodNs = 1_000_000_000L / fps
    private var surface: Surface? = null
    private var width = 0
    private var height = 0
    private var startNs = 0L
    private var frame = 0L
    private var windowStart = 0L
    private var windowFrames = 0
    private var produced = 0f
    private val text = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.WHITE }
    private val fill = Paint()

    fun start(target: Surface, w: Int, h: Int) = handler.post {
        surface = target
        width = w
        height = h
        startNs = SystemClock.elapsedRealtimeNanos()
        frame = 0
        windowStart = startNs
        windowFrames = 0
        AppLog.i(TAG, "test pattern $fps fps on ${w}x$h")
        tick()
    }

    /** Stops drawing; the caller gets the Surface back once this returns on the pattern thread. */
    fun stop() {
        handler.removeCallbacksAndMessages(null)
        val done = java.util.concurrent.CountDownLatch(1)
        handler.post {
            surface = null
            done.countDown()
        }
        done.await(1, java.util.concurrent.TimeUnit.SECONDS)
        thread.quitSafely()
    }

    private fun tick() {
        val s = surface ?: return
        draw(s)
        frame++
        windowFrames++
        val now = SystemClock.elapsedRealtimeNanos()
        if (now - windowStart >= 1_000_000_000L) {
            produced = windowFrames * 1e9f / (now - windowStart)
            AppLog.i(TAG, "produced %.1f fps (frame %d)".format(produced, frame))
            windowStart = now
            windowFrames = 0
        }
        // Next frame on the source's own clock; a late frame is skipped, as a decoder would.
        val next = startNs + (frame) * periodNs
        val delayMs = ((next - now) / 1_000_000L).coerceAtLeast(0)
        if (next < now - periodNs) frame += (now - next) / periodNs
        handler.postDelayed(::tick, delayMs)
    }

    private fun draw(s: Surface) {
        val c = try {
            s.lockHardwareCanvas()
        } catch (e: Exception) {
            AppLog.w(TAG, "lock failed: ${e.message}")
            surface = null
            return
        }
        try {
            val w = width.toFloat()
            val h = height.toFloat()
            val n = (frame % fps).toInt()
            c.drawColor(Color.rgb(0x10, 0x12, 0x18))
            // Sweep bar: one crossing a second.
            fill.color = Color.rgb(0x4F, 0xC3, 0xF7)
            val barW = w / 24
            val x = (w - barW) * n / (fps - 1)
            c.drawRect(x, h * 0.12f, x + barW, h * 0.62f, fill)
            // Frame strip: only this frame's cell is lit.
            val cellW = w / fps
            for (i in 0 until fps) {
                fill.color = if (i == n) Color.rgb(0xFF, 0xD5, 0x4F) else Color.rgb(0x30, 0x33, 0x3C)
                c.drawRect(i * cellW + 1, h * 0.70f, (i + 1) * cellW - 1, h * 0.80f, fill)
            }
            text.textSize = h * 0.08f
            c.drawText("DTT test pattern · $fps fps source", w * 0.03f, h * 0.09f, text)
            text.textSize = h * 0.10f
            c.drawText("frame $frame   produced %.1f fps".format(produced), w * 0.03f, h * 0.93f, text)
        } finally {
            s.unlockCanvasAndPost(c)
        }
    }

    private companion object {
        const val TAG = "DttTestPattern"
    }
}
