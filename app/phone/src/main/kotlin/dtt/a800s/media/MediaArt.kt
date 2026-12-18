package dtt.a800s.media

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.RectF
import androidx.core.graphics.createBitmap
import androidx.core.graphics.scale
import androidx.core.graphics.withClip
import java.io.ByteArrayOutputStream

/**
 * Artwork for Android Auto's media UI, made from camera pictures.
 *
 * The media card and the player show square artwork. A 16:9 camera frame is never stretched: it
 * is fitted whole, cropped to 4:3 across the full width (default) or cropped square, as the phone
 * setting "Media card picture" says ([RearMedia.Picture]); any space left is a blurred, darkened
 * copy of the frame itself (the album-art backdrop look), so the artwork keeps its own palette.
 */
object MediaArt {
    /**
     * Now-playing artwork side. Measured in the DHU at 1280×720: the dashboard card draws the
     * artwork at 276 px and the full-screen player at 314 px, so 384 px is never upscaled; a
     * JPEG of it is 15–30 kB, far inside binder limits even several times a second.
     */
    const val PLAYING_SIDE = 384

    /** Browse tiles and list thumbnails. */
    const val TILE_SIDE = 256

    private const val JPEG_QUALITY = 80

    /** Bits in the debug counter strip. */
    const val BITS = 10

    fun decode(jpeg: ByteArray, maxSide: Int): Bitmap? {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size, bounds)
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
        var sample = 1
        while (maxOf(bounds.outWidth, bounds.outHeight) / (sample * 2) >= maxSide) sample *= 2
        return BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size, BitmapFactory.Options().apply { inSampleSize = sample })
    }

    /**
     * [frame] in a [side]² square as [picture] says ([RearMedia.artLayout]): fitted or cropped
     * to 4:3 over a blurred, darkened copy of itself, or cropped square. JPEG bytes.
     */
    fun playing(
        frame: Bitmap,
        picture: RearMedia.Picture = RearMedia.Picture.DEFAULT,
        side: Int = PLAYING_SIDE,
        counter: Int? = null,
        label: String? = null,
    ): ByteArray {
        val out = createBitmap(side, side)
        val c = Canvas(out)
        val l = RearMedia.artLayout(picture, frame.width, frame.height, side)
        if (l.backdrop) {
            // Backdrop: the frame cropped to cover the square, blurred by shrinking it to a few
            // pixels and drawing it back up with filtering (cheap and smooth), then darkened.
            val cover = centreSquare(frame)
            val tiny = Bitmap.createBitmap(frame, cover.left, cover.top, cover.width(), cover.height()).scale(12, 12, filter = true)
            c.drawBitmap(tiny, null, Rect(0, 0, side, side), Paint(Paint.FILTER_BITMAP_FLAG))
            tiny.recycle()
            c.drawColor(Color.argb(110, 0, 0, 0))
        }
        val src = Rect(l.src.left, l.src.top, l.src.left + l.src.width, l.src.top + l.src.height)
        val dst = RectF(l.dst.left.toFloat(), l.dst.top.toFloat(), (l.dst.left + l.dst.width).toFloat(), (l.dst.top + l.dst.height).toFloat())
        val p = Paint(Paint.FILTER_BITMAP_FLAG or Paint.ANTI_ALIAS_FLAG)
        if (picture == RearMedia.Picture.FIT) {
            // Inset on all sides: soft rounded corners like the host's own artwork.
            val r = side / 32f
            c.withClip(android.graphics.Path().apply { addRoundRect(dst, r, r, android.graphics.Path.Direction.CW) }) {
                drawBitmap(frame, src, dst, p)
            }
        } else {
            c.drawBitmap(frame, src, dst, p)
        }
        val margin = side / 24f
        if (counter != null) {
            // Debug measurement only (off by default): the push number as text and as a 10-bit
            // black/white strip along the bottom edge, read back from DHU screenshots.
            val tp = Paint(Paint.ANTI_ALIAS_FLAG).apply { textSize = side / 10f; color = Color.YELLOW; setShadowLayer(4f, 0f, 0f, Color.BLACK) }
            c.drawText(label ?: "#$counter", margin, side - side / 8f, tp)
            val cell = side / BITS.toFloat()
            val bar = Paint()
            for (i in 0 until BITS) {
                bar.color = if ((counter shr (BITS - 1 - i)) and 1 == 1) Color.WHITE else Color.BLACK
                c.drawRect(i * cell, side - side / 14f, (i + 1) * cell, side.toFloat(), bar)
            }
        }
        return jpeg(out)
    }

    /** [art] (our artwork JPEG) darkened, for a paused camera. */
    fun dimmed(art: ByteArray): ByteArray? {
        val b = BitmapFactory.decodeByteArray(art, 0, art.size, BitmapFactory.Options().apply { inMutable = true }) ?: return null
        Canvas(b).drawColor(Color.argb(140, 0, 0, 0))
        return jpeg(b)
    }

    /** A browse tile: the middle of the frame, cropped to a square (cars, not sky, fill it). */
    fun tile(frame: Bitmap, side: Int = TILE_SIDE): ByteArray {
        val src = centreSquare(frame)
        val out = createBitmap(side, side)
        Canvas(out).drawBitmap(frame, src, Rect(0, 0, side, side), Paint(Paint.FILTER_BITMAP_FLAG))
        return jpeg(out)
    }

    private fun centreSquare(b: Bitmap): Rect {
        val s = minOf(b.width, b.height)
        val left = (b.width - s) / 2
        val top = (b.height - s) / 2
        return Rect(left, top, left + s, top + s)
    }

    private fun jpeg(b: Bitmap): ByteArray {
        val bytes = ByteArrayOutputStream()
        b.compress(Bitmap.CompressFormat.JPEG, JPEG_QUALITY, bytes)
        b.recycle()
        return bytes.toByteArray()
    }
}
