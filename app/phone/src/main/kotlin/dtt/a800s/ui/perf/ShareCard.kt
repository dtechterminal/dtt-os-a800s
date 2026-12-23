package dtt.a800s.ui.perf

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.graphics.Typeface
import androidx.core.graphics.createBitmap
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfResultDetail
import dtt.a800s.camera.perf.SpeedUnit
import dtt.a800s.i18n.tr
import java.io.File
import kotlin.math.max

/**
 * The result card for sharing: a 1080 × 1350 picture with the test, the time, the key figures,
 * the speed trace and the car. Our own look: dark indigo, white type, the quality as a word.
 * No camera picture and no location (the trace's position is never drawn).
 */
object ShareCard {
    const val W = 1080
    const val H = 1350

    fun render(d: PerfResultDetail, unit: SpeedUnit, vehicle: Vehicle?): Bitmap {
        val r = d.result
        val bmp = createBitmap(W, H)
        val c = Canvas(bmp)
        c.drawColor(0xFF12162E.toInt())
        val p = Paint(Paint.ANTI_ALIAS_FLAG)
        // A soft round shape behind the time.
        p.color = 0xFF2A3DA0.toInt()
        c.drawRoundRect(RectF(60f, 60f, W - 60f, 700f), 72f, 72f, p)

        fun text(s: String, x: Float, y: Float, size: Float, color: Int, bold: Boolean = false, align: Paint.Align = Paint.Align.LEFT) {
            p.color = color
            p.textSize = size
            p.typeface = Typeface.create(Typeface.DEFAULT, if (bold) Typeface.BOLD else Typeface.NORMAL)
            p.textAlign = align
            c.drawText(s, x, y, p)
        }
        val white = 0xFFFFFFFF.toInt()
        val soft = 0xFFC7CCF2.toInt()
        text(tr("PERFORMANCE"), 120f, 170f, 40f, soft, bold = true)
        text(PerfFormat.title(r), 120f, 260f, 72f, white, bold = true)
        text(PerfFormat.headline(r), 120f, 500f, 220f, white, bold = true)
        text(PerfFormat.whenStarted(r), 120f, 600f, 40f, soft)
        text(PerfFormat.quality(r.quality), W - 120f, 600f, 40f, soft, align = Paint.Align.RIGHT)

        val figures = buildList {
            r.trapSpeedMps?.let { add(tr("Trap") to PerfFormat.speed(it, unit)) }
            r.distanceM?.let { add((if (r.kind == Perf.DECEL) tr("Stopping") else tr("Distance")) to PerfFormat.distance(it, unit)) }
            r.peakG?.let { add(tr("Peak") to PerfFormat.g(it)) }
            slopeWords(r.slopePct)?.let { add(tr("Road") to it) }
            r.laps?.let { add(tr("Laps") to "$it") }
        }.take(3)
        figures.forEachIndexed { i, (label, value) ->
            val x = 120f + i * 300f
            text(value, x, 820f, 56f, white, bold = true)
            text(label, x, 875f, 34f, soft)
        }

        // Speed against time.
        val pts = d.trace.filter { it.tS >= 0 }
        if (pts.size > 1) {
            val box = RectF(120f, 960f, W - 120f, 1180f)
            val t1 = max(pts.last().tS, 0.1)
            val v1 = max(pts.maxOf { it.speedMps }, 0.1)
            val path = Path()
            pts.forEachIndexed { i, q ->
                val x = box.left + (q.tS / t1 * box.width()).toFloat()
                val y = box.bottom - (q.speedMps / v1 * box.height()).toFloat()
                if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
            }
            p.style = Paint.Style.STROKE
            p.strokeWidth = 8f
            p.strokeCap = Paint.Cap.ROUND
            p.color = 0xFF9FB0FF.toInt()
            c.drawPath(path, p)
            p.style = Paint.Style.FILL
            text(PerfFormat.speed(v1, unit), box.left, box.top - 16f, 32f, soft)
        }
        vehicle?.let { text(it.name, 120f, 1270f, 44f, white, bold = true) }
        return bmp
    }

    fun write(bmp: Bitmap, dir: File, id: String): File {
        dir.mkdirs()
        return File(dir, "performance-$id.png").apply { outputStream().use { bmp.compress(Bitmap.CompressFormat.PNG, 100, it) } }
    }
}
