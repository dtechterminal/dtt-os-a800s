package dtt.a800s.camera.logic

import java.util.zip.CRC32

/**
 * The owner's start picture as the camera draws it (docs/CONTRACTS.md "Start picture"): a header
 * with a checksum, then [WIDTH] × [HEIGHT] pixels of 4 bits per colour, two pixels in three bytes.
 * The camera only copies it to its screen, so everything that costs time is done here.
 */
object StartPictureFile {
    const val WIDTH = 896
    const val HEIGHT = 512

    /** The panel's own pixels: a photo is cropped to this shape, then drawn [WIDTH] × [HEIGHT]. */
    const val ASPECT = 854f / 480f

    private const val HEADER = 20
    const val BYTES = HEADER + WIDTH * HEIGHT / 2 * 3
    private val MAGIC = "DTTPIC01".toByteArray()

    /** The file for [WIDTH] × [HEIGHT] opaque `0xRRGGBB` pixels, dithered: 16 steps a colour show as bands otherwise. */
    fun encode(rgb: IntArray): ByteArray {
        require(rgb.size == WIDTH * HEIGHT) { "${rgb.size} pixels" }
        val out = ByteArray(BYTES)
        MAGIC.copyInto(out)
        out.u16(8, WIDTH)
        out.u16(10, HEIGHT)
        // What a pixel's rounding leaves over goes to its neighbours (Floyd–Steinberg), in 1/16.
        // One spare entry at each end, so the edges need no test.
        var here = IntArray((WIDTH + 2) * 3)
        var below = IntArray((WIDTH + 2) * 3)
        val nibbles = IntArray(WIDTH * 3)
        var at = HEADER
        for (y in 0 until HEIGHT) {
            for (x in 0 until WIDTH) {
                val p = rgb[y * WIDTH + x]
                for (c in 0..2) {
                    val i = (x + 1) * 3 + c
                    val want = ((p shr (16 - 8 * c)) and 0xff) * 16 + here[i]
                    // 17 × 16: one of the 15 steps between 0 and 255.
                    val n = Math.floorDiv(want + 136, 272).coerceIn(0, 15)
                    nibbles[x * 3 + c] = n
                    val e = (want - n * 272) / 16
                    here[i + 3] += e * 7
                    below[i - 3] += e * 3
                    below[i] += e * 5
                    below[i + 3] += e
                }
            }
            for (k in 0 until WIDTH * 3 step 2) out[at++] = (nibbles[k] shl 4 or nibbles[k + 1]).toByte()
            here = below.also { below = here }
            below.fill(0)
        }
        val crc = CRC32().apply { update(out, HEADER, BYTES - HEADER) }.value.toInt()
        for (i in 0..3) out[12 + i] = (crc ushr (8 * i)).toByte()
        return out
    }

    /** The pixels of a good file as opaque ARGB, or null. */
    fun decode(file: ByteArray): IntArray? {
        if (id(file) == null) return null
        val out = IntArray(WIDTH * HEIGHT)
        fun nibble(k: Int): Int = (file[HEADER + k / 2].toInt() shr (if (k % 2 == 0) 4 else 0)) and 0xf
        for (i in out.indices) {
            var p = 0xff
            for (c in 0..2) p = p shl 8 or nibble(i * 3 + c) * 17
            out[i] = p
        }
        return out
    }

    /** What the camera calls this picture: the checksum in the header, 8 hex digits. Null for a damaged file. */
    fun id(file: ByteArray): String? {
        if (file.size != BYTES || !MAGIC.indices.all { file[it] == MAGIC[it] } || file.u16(8) != WIDTH || file.u16(10) != HEIGHT) return null
        val crc = CRC32().apply { update(file, HEADER, BYTES - HEADER) }.value
        val told = (0..3).sumOf { (file[12 + it].toLong() and 0xff) shl (8 * it) }
        return if (crc == told && (16..19).all { file[it] == 0.toByte() }) "%08x".fmt(crc) else null
    }

    private fun ByteArray.u16(at: Int, v: Int) { this[at] = v.toByte(); this[at + 1] = (v shr 8).toByte() }
    private fun ByteArray.u16(at: Int): Int = (this[at].toInt() and 0xff) or ((this[at + 1].toInt() and 0xff) shl 8)
}

/**
 * Which part of a photo of [width] × [height] is used: always a piece of the panel's shape, inside
 * the photo. [zoom] 1 is the largest one; [cx], [cy] its middle in the photo's pixels.
 */
data class PhotoCrop(val width: Int, val height: Int, val zoom: Float = 1f, val cx: Float = width / 2f, val cy: Float = height / 2f) {
    private val fullW = minOf(width.toFloat(), height * StartPictureFile.ASPECT)
    val w: Float get() = fullW / zoom
    val h: Float get() = w / StartPictureFile.ASPECT
    val left: Float get() = cx - w / 2
    val top: Float get() = cy - h / 2

    /** Moved by a finger: [dx], [dy] and the frame's width [frameW] in the screen's pixels; [by] the pinch. */
    fun moved(dx: Float, dy: Float, by: Float, frameW: Float): PhotoCrop {
        val z = (zoom * by).coerceIn(1f, MAX_ZOOM)
        val next = copy(zoom = z)
        val perPx = next.w / frameW
        return copy(
            zoom = z,
            cx = (cx - dx * perPx).coerceIn(next.w / 2, maxOf(next.w / 2, width - next.w / 2)),
            cy = (cy - dy * perPx).coerceIn(next.h / 2, maxOf(next.h / 2, height - next.h / 2)),
        )
    }

    companion object {
        const val MAX_ZOOM = 6f
    }
}
