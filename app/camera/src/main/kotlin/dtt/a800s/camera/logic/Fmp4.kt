package dtt.a800s.camera.logic

import java.io.ByteArrayOutputStream

/**
 * The minimum of ISO BMFF needed to play the camera's live view (API §7) with a platform decoder:
 * the init segment (`ftyp` + `moov`, one H.264 or H.265 video track) gives the parameter sets and
 * the picture size; each fragment (`moof` + `mdat`) gives its samples, turned from length-prefixed
 * NAL units into Annex B (start codes), which is what Android's MediaCodec takes.
 *
 * Pure Kotlin so it is tested on the JVM (and against camweb's real stream in the host test).
 * Not a general MP4 parser: no edit lists, no multiple tracks, no encryption.
 *
 * On home Wi-Fi the stream is plain HTTP, so every size and count is checked against the bytes
 * that are there before it is used: damaged or made-up input ends in [Fmp4Exception], quickly.
 */
object Fmp4 {

    /** The video track of an init segment. [parameterSets] are raw NAL units (VPS, SPS, PPS order). */
    class Track(
        /** `h264` or `h265`. */
        val format: String,
        val width: Int,
        val height: Int,
        val timescale: Long,
        /** Bytes of each NAL length prefix in the samples (1, 2 or 4). */
        val nalLengthSize: Int,
        val parameterSets: List<ByteArray>,
    ) {
        /** MediaCodec MIME type. */
        val mime: String get() = if (format == "h265") "video/hevc" else "video/avc"

        /**
         * MediaCodec codec-specific data, Annex B: H.264 `csd-0` = SPS, `csd-1` = PPS; H.265
         * `csd-0` = VPS + SPS + PPS.
         */
        val csd: List<ByteArray>
            get() = if (format == "h265") {
                listOf(annexB(parameterSets))
            } else {
                listOf(annexB(parameterSets.filter { nalType(it) == 7 }), annexB(parameterSets.filter { nalType(it) == 8 }))
            }

        /** True when [other] needs no decoder change (same codec, size and parameter sets). */
        fun sameAs(other: Track): Boolean = format == other.format && width == other.width && height == other.height &&
            parameterSets.size == other.parameterSets.size && parameterSets.zip(other.parameterSets).all { (a, b) -> a.contentEquals(b) }

        private fun nalType(n: ByteArray): Int = if (n.isEmpty()) -1 else if (format == "h265") (n[0].toInt() shr 1) and 0x3f else n[0].toInt() and 0x1f
    }

    /** One access unit, Annex B, with its presentation time. */
    class Sample(val data: ByteArray, val timeUs: Long, val key: Boolean)

    class Fmp4Exception(message: String) : Exception(message)

    private val START_CODE = byteArrayOf(0, 0, 0, 1)

    // ---------------------------------------------------------------- init segment

    fun parseInit(init: ByteArray): Track {
        val moov = children(init, 0, init.size).firstOrNull { it.type == "moov" } ?: fail("no moov")
        val trak = children(init, moov.body, moov.end).firstOrNull { it.type == "trak" } ?: fail("no trak")
        val mdia = child(init, trak, "mdia")
        val mdhd = child(init, mdia, "mdhd")
        val timescale = if (u8(init, mdhd.body) == 1) u32(init, mdhd.body + 4 + 16) else u32(init, mdhd.body + 4 + 8)
        val stbl = child(init, child(init, mdia, "minf"), "stbl")
        val stsd = child(init, stbl, "stsd")
        // stsd: version/flags (4), entry_count (4), then the sample entries.
        val entry = children(init, stsd.body + 8, stsd.end).firstOrNull() ?: fail("empty stsd")
        // VisualSampleEntry: 6 reserved, 2 data_reference_index, 16 pre-defined/reserved, then width, height.
        val width = u16(init, entry.body + 24)
        val height = u16(init, entry.body + 26)
        val config = children(init, entry.body + 78, entry.end)
        return when (entry.type) {
            "avc1", "avc3" -> {
                val c = config.firstOrNull { it.type == "avcC" } ?: fail("no avcC")
                val (len, sets) = avcC(init, c.body, c.end)
                Track("h264", width, height, timescale, len, sets)
            }
            "hvc1", "hev1" -> {
                val c = config.firstOrNull { it.type == "hvcC" } ?: fail("no hvcC")
                val (len, sets) = hvcC(init, c.body, c.end)
                Track("h265", width, height, timescale, len, sets)
            }
            else -> fail("unsupported sample entry ${entry.type}")
        }
    }

    private fun avcC(b: ByteArray, at: Int, end: Int): Pair<Int, List<ByteArray>> {
        val len = (u8(b, at + 4) and 3) + 1
        val sets = mutableListOf<ByteArray>()
        var p = at + 5
        repeat(u8(b, p) and 0x1f) {
            val n = u16(b, p + 1)
            sets += slice(b, p + 3, n, end)
            p += 2 + n
        }
        p += 1
        repeat(u8(b, p)) {
            val n = u16(b, p + 1)
            sets += slice(b, p + 3, n, end)
            p += 2 + n
        }
        return len to sets
    }

    private fun hvcC(b: ByteArray, at: Int, end: Int): Pair<Int, List<ByteArray>> {
        val len = (u8(b, at + 21) and 3) + 1
        val sets = mutableListOf<ByteArray>()
        var p = at + 23
        repeat(u8(b, at + 22)) {
            val count = u16(b, p + 1)
            p += 3
            repeat(count) {
                val n = u16(b, p)
                sets += slice(b, p + 2, n, end)
                p += 2 + n
            }
        }
        return len to sets
    }

    // ---------------------------------------------------------------- fragments

    /** More access units than any fragment holds (camweb sends one; at 60 fps this is over a minute). */
    private const val MAX_SAMPLES = 4_096

    /** The samples of one `moof` + `mdat` (camweb sends one access unit per fragment). */
    fun samples(fragment: ByteArray, track: Track): List<Sample> {
        val top = children(fragment, 0, fragment.size)
        val moof = top.firstOrNull { it.type == "moof" } ?: fail("no moof")
        val out = mutableListOf<Sample>()
        var taken = 0L // sample bytes so far: at most the fragment, however often a trun points at the same ones
        for (traf in children(fragment, moof.body, moof.end).filter { it.type == "traf" }) {
            val boxes = children(fragment, traf.body, traf.end)
            val tfhd = boxes.firstOrNull { it.type == "tfhd" } ?: fail("no tfhd")
            val hf = flags(fragment, tfhd)
            var p = tfhd.body + 8 // version/flags, track_ID
            var base = moof.start.toLong()
            if (hf and 0x01 != 0) { base = u64(fragment, p); p += 8 }
            if (hf and 0x02 != 0) p += 4
            var defDuration = 0L
            var defSize = 0L
            var defFlags = 0L
            if (hf and 0x08 != 0) { defDuration = u32(fragment, p); p += 4 }
            if (hf and 0x10 != 0) { defSize = u32(fragment, p); p += 4 }
            if (hf and 0x20 != 0) { defFlags = u32(fragment, p) }
            var decodeTime = boxes.firstOrNull { it.type == "tfdt" }?.let { t ->
                if (u8(fragment, t.body) == 1) u64(fragment, t.body + 4) else u32(fragment, t.body + 4)
            } ?: 0L
            val mdatPayload = top.firstOrNull { it.type == "mdat" && it.start > moof.start }?.body?.toLong()
            for (trun in boxes.filter { it.type == "trun" }) {
                val tf = flags(fragment, trun)
                val version = u8(fragment, trun.body)
                val count = u32(fragment, trun.body + 4)
                if (count > MAX_SAMPLES - out.size) fail("$count samples in one fragment")
                var q = trun.body + 8
                var data = if (tf and 0x01 != 0) {
                    (base + s32(fragment, q)).also { q += 4 }
                } else {
                    mdatPayload ?: fail("no data offset and no mdat")
                }
                var firstFlags: Long? = null
                if (tf and 0x04 != 0) { firstFlags = u32(fragment, q); q += 4 }
                for (i in 0 until count.toInt()) {
                    var duration = defDuration
                    var size = defSize
                    var sFlags = if (i == 0 && firstFlags != null) firstFlags else defFlags
                    var cto = 0L
                    if (tf and 0x100 != 0) { duration = u32(fragment, q); q += 4 }
                    if (tf and 0x200 != 0) { size = u32(fragment, q); q += 4 }
                    if (tf and 0x400 != 0) { val f = u32(fragment, q); q += 4; if (!(i == 0 && firstFlags != null)) sFlags = f }
                    if (tf and 0x800 != 0) { cto = if (version == 0) u32(fragment, q) else s32(fragment, q).toLong(); q += 4 }
                    if (data < 0 || size > fragment.size - data) fail("sample outside the fragment")
                    taken += size
                    if (taken > fragment.size) fail("more sample bytes than the fragment has")
                    val au = toAnnexB(fragment, data.toInt(), size.toInt(), track.nalLengthSize)
                    val timeUs = (decodeTime + cto) * 1_000_000L / track.timescale.coerceAtLeast(1)
                    // sample_is_non_sync_sample is bit 16 of the sample flags.
                    out += Sample(au, timeUs, key = sFlags and 0x10000L == 0L)
                    data += size
                    decodeTime += duration
                }
            }
        }
        return out
    }

    /** Length-prefixed NAL units → Annex B. */
    fun toAnnexB(b: ByteArray, at: Int, size: Int, lengthSize: Int): ByteArray {
        val out = ByteArrayOutputStream(size + 16)
        var p = at
        val end = at + size
        while (p + lengthSize <= end) {
            var n = 0L
            for (i in 0 until lengthSize) n = (n shl 8) or (b[p + i].toLong() and 0xff)
            p += lengthSize
            if (n <= 0 || p + n > end) fail("bad NAL length $n")
            out.write(START_CODE)
            out.write(b, p, n.toInt())
            p += n.toInt()
        }
        return out.toByteArray()
    }

    private fun annexB(nals: List<ByteArray>): ByteArray {
        val out = ByteArrayOutputStream()
        for (n in nals) { out.write(START_CODE); out.write(n) }
        return out.toByteArray()
    }

    // ---------------------------------------------------------------- boxes

    private class Box(val type: String, val start: Int, val body: Int, val end: Int)

    private fun children(b: ByteArray, from: Int, to: Int): List<Box> {
        val out = mutableListOf<Box>()
        var p = from
        while (p + 8 <= to) {
            var size = u32(b, p)
            val type = String(b, p + 4, 4, Charsets.ISO_8859_1)
            var body = p + 8
            if (size == 1L) { size = u64(b, p + 8); body += 8 }
            if (size == 0L) size = (to - p).toLong()
            // By subtraction: p + size overflows for a 64-bit size near 2^63 and would walk backwards.
            if (size < body - p || size > to - p) fail("box $type overruns its parent")
            out += Box(type, p, body, (p + size).toInt())
            p += size.toInt()
        }
        return out
    }

    private fun child(b: ByteArray, parent: Box, type: String): Box =
        children(b, parent.body, parent.end).firstOrNull { it.type == type } ?: fail("no $type")

    private fun flags(b: ByteArray, box: Box): Int = (u8(b, box.body + 1) shl 16) or (u8(b, box.body + 2) shl 8) or u8(b, box.body + 3)

    private fun slice(b: ByteArray, at: Int, n: Int, end: Int): ByteArray {
        if (at + n > end) fail("parameter set overruns its box")
        return b.copyOfRange(at, at + n)
    }

    private fun need(b: ByteArray, at: Int, n: Int) { if (at < 0 || at + n > b.size) fail("truncated") }
    private fun u8(b: ByteArray, at: Int): Int { need(b, at, 1); return b[at].toInt() and 0xff }
    private fun u16(b: ByteArray, at: Int): Int = (u8(b, at) shl 8) or u8(b, at + 1)
    private fun u32(b: ByteArray, at: Int): Long = (u16(b, at).toLong() shl 16) or u16(b, at + 2).toLong()
    private fun s32(b: ByteArray, at: Int): Int = u32(b, at).toInt()
    private fun u64(b: ByteArray, at: Int): Long = (u32(b, at) shl 32) or u32(b, at + 4)

    private fun fail(m: String): Nothing = throw Fmp4Exception(m)
}
