package dtt.a800s.camera.logic

import java.io.File
import java.io.RandomAccessFile

/**
 * Makes a downloaded recorderd clip seekable in a player.
 *
 * recorderd writes power-safe fragmented MP4 (recorderd/README.md "Clips and power safety"):
 * `ftyp` + `moov` once, then one `moof` + `mdat` per 0.5 s, and nothing earlier in the file is
 * ever rewritten, so there is no `sidx`, no `mfra` and `mvhd` says 0. Players read such a file
 * from the start but cannot seek in it, and do not know its length (Media3's fragmented MP4
 * extractor makes it unseekable when no `sidx` comes before the first `moof`).
 *
 * [seekable] copies the file with a `sidx` (ISO/IEC 14496-12 §8.16.3) inserted right after the
 * init segment: one reference per run of fragments whose first has a key frame of the video track,
 * at the time of that key frame, so every seek point decodes cleanly (a player drops the pictures
 * before it). recorderd cuts by time, so the key frame can lie anywhere in its fragment. Fragments use `default-base-is-moof` data offsets
 * (recorderd's `tfhd` flags 0x020000), so moving them changes no offset inside them. A cut tail
 * (a clip still being recorded, a download that stopped) is dropped at the last whole fragment.
 *
 * Pure Kotlin on a [RandomAccessFile]: only box headers, `moov` and `moof` boxes are read, never
 * the media, so a 300 MB 4K clip costs about one read per fragment.
 */
object Fmp4Index {

    /** One `moof` + `mdat` (and anything else up to the next `moof`). [keyTicks]: from its start to its first key frame, null without one. */
    data class Fragment(val offset: Long, val size: Long, val startTicks: Long, val durationTicks: Long, val keyTicks: Long?)

    /** Where a player can start: [ticks] from the clip's start, reading from the first of [fragments]. */
    class Reference(val ticks: Long, val fragments: MutableList<Fragment>)

    data class Index(
        /** The video track (`sidx` `reference_ID`) and its timescale. */
        val trackId: Long,
        val timescale: Long,
        /** Bytes before the first fragment (`ftyp`, `moov`, …), copied as they are. */
        val initSize: Long,
        val fragments: List<Fragment>,
        /** The file already had a `sidx`: copied unchanged. */
        val hadSidx: Boolean = false,
        /** `moov` has `mvex`: the media is in fragments (none yet: only the init segment was written). */
        val fragmented: Boolean = true,
    ) {
        val durationS: Double get() = fragments.sumOf { it.durationTicks }.toDouble() / timescale

        /** Runs of fragments, each with a key frame in its first one (the first run starts at the first fragment). */
        val references: List<Reference>
            get() {
                val out = mutableListOf<Reference>()
                var ticks = 0L
                for (f in fragments) {
                    if (out.isEmpty()) out += Reference(0, mutableListOf(f))
                    else if (f.keyTicks != null) out += Reference(ticks + f.keyTicks, mutableListOf(f))
                    else out.last().fragments += f
                    ticks += f.durationTicks
                }
                return out
            }

        /** Where a player can start: seconds from the clip's start, one per reference. */
        val seekPointsS: List<Double>
            get() = references.map { it.ticks.toDouble() / timescale }
    }

    class Fmp4IndexException(message: String) : Exception(message)

    /** Reads the structure of [file] without its media. */
    fun index(file: File): Index = RandomAccessFile(file, "r").use { index(it) }

    /**
     * Writes [src] to [dst] with a `sidx` and without a cut tail; returns the index. A file that
     * already has a `sidx` (or is not fragmented) is copied unchanged up to its last whole box.
     */
    fun seekable(src: File, dst: File): Index {
        RandomAccessFile(src, "r").use { input ->
            val ix = index(input)
            val tmp = File(dst.path + ".tmp")
            RandomAccessFile(tmp, "rw").use { out ->
                out.setLength(0)
                copy(input, out, 0, ix.initSize)
                val body = ix.fragments.sumOf { it.size }
                if (!ix.hadSidx && ix.fragments.isNotEmpty()) out.write(sidx(ix))
                if (body > 0) copy(input, out, ix.fragments.first().offset, body)
            }
            if (dst.exists() && !dst.delete()) throw Fmp4IndexException("cannot replace ${dst.name}")
            if (!tmp.renameTo(dst)) throw Fmp4IndexException("cannot write ${dst.name}")
            return ix
        }
    }

    /** The `sidx` box for [ix] (version 1: 64-bit times and offsets). */
    fun sidx(ix: Index): ByteArray {
        val refs = ix.references
        val b = Bytes()
        b.u32(0) // size, patched below
        b.type("sidx")
        b.u32(1L shl 24) // version 1, flags 0
        b.u32(ix.trackId)
        b.u32(ix.timescale)
        b.u64(ix.fragments.first().startTicks) // earliest presentation time
        b.u64(0) // first_offset: the first moof follows this box
        b.u16(0)
        b.u16(refs.size)
        val end = ix.fragments.sumOf { it.durationTicks }
        refs.forEachIndexed { i, r ->
            val size = r.fragments.sumOf { it.size }
            if (size >= 1L shl 31) throw Fmp4IndexException("reference too large")
            b.u32(size) // reference_type 0 (media)
            b.u32((refs.getOrNull(i + 1)?.ticks ?: end) - r.ticks)
            // starts_with_SAP 1, SAP_type 1 (a key frame that decodes on its own), delta 0.
            b.u32(if (r.fragments.first().keyTicks == 0L) 0x9000_0000L else 0L)
        }
        val out = b.bytes()
        val n = out.size
        out[0] = (n ushr 24).toByte(); out[1] = (n ushr 16).toByte(); out[2] = (n ushr 8).toByte(); out[3] = n.toByte()
        return out
    }

    // ---------------------------------------------------------------- reading

    private class Track(val id: Long, val timescale: Long, val video: Boolean, var defaultDuration: Long = 0, var defaultFlags: Long = 0, var fragmented: Boolean = false)

    private fun index(f: RandomAccessFile): Index {
        val len = f.length()
        var at = 0L
        var tracks: Map<Long, Track>? = null
        var initSize = -1L
        var hadSidx = false
        val frags = mutableListOf<Fragment>()
        // The fragment being read: its moof's offset and times, and where its mdat ends.
        var open: Triple<Long, FragTimes, Long?>? = null
        fun close(next: Long) {
            val (o, times, mdatEnd) = open ?: return
            if (mdatEnd != null) frags += Fragment(o, next - o, times.start, times.duration, times.keyTicks)
            open = null
        }
        while (at + 8 <= len) {
            val h = header(f, at, len) ?: break
            if (h.size > len - at) break // cut tail
            val end = at + h.size
            when (h.type) {
                "moov" -> tracks = parseMoov(read(f, at + h.headerSize, h.size - h.headerSize, "moov"))
                "sidx" -> hadSidx = true
                "moof" -> {
                    val t = tracks ?: throw Fmp4IndexException("moof before moov")
                    if (initSize < 0) initSize = at
                    if (open != null && open!!.third == null) break // a moof without its mdat
                    close(at)
                    open = Triple(at, parseMoof(read(f, at + h.headerSize, h.size - h.headerSize, "moof"), t), null)
                }
                "mdat" -> open?.let { open = Triple(it.first, it.second, end) }
            }
            at = end
        }
        // The last fragment ends with its mdat; a moof whose mdat was cut is dropped.
        open?.third?.let { close(it) }
        val t = tracks ?: throw Fmp4IndexException("no moov")
        val video = t.values.firstOrNull { it.video } ?: t.values.firstOrNull() ?: throw Fmp4IndexException("no track")
        if (initSize < 0) initSize = at // not fragmented: copy the whole boxes
        return Index(video.id, video.timescale, initSize, frags, hadSidx, fragmented = video.fragmented)
    }

    private class Header(val type: String, val size: Long, val headerSize: Int)

    private fun header(f: RandomAccessFile, at: Long, len: Long): Header? {
        val b = ByteArray(16)
        f.seek(at)
        val n = f.read(b, 0, minOf(16L, len - at).toInt())
        if (n < 8) return null
        val size32 = u32(b, 0)
        val type = String(b, 4, 4, Charsets.ISO_8859_1)
        return when (size32) {
            0L -> Header(type, len - at, 8)
            1L -> if (n < 16) null else Header(type, u64(b, 8), 16)
            else -> Header(type, size32, 8)
        }?.takeIf { it.size >= it.headerSize }
    }

    private fun read(f: RandomAccessFile, at: Long, n: Long, what: String): ByteArray {
        if (n > MAX_BOX) throw Fmp4IndexException("$what too large")
        val b = ByteArray(n.toInt())
        f.seek(at)
        f.readFully(b)
        return b
    }

    private fun copy(src: RandomAccessFile, dst: RandomAccessFile, from: Long, n: Long) {
        val buf = ByteArray(256 * 1024)
        var left = n
        src.seek(from)
        while (left > 0) {
            val r = src.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
            if (r < 0) throw Fmp4IndexException("short read")
            dst.write(buf, 0, r)
            left -= r
        }
    }

    private class Box(val type: String, val body: Int, val end: Int)

    private fun children(b: ByteArray, from: Int, to: Int): List<Box> {
        val out = mutableListOf<Box>()
        var at = from
        while (at + 8 <= to) {
            var size = u32(b, at)
            var hdr = 8
            if (size == 1L && at + 16 <= to) { size = u64(b, at + 8); hdr = 16 }
            if (size == 0L) size = (to - at).toLong()
            if (size < hdr || size > to - at) break
            out += Box(String(b, at + 4, 4, Charsets.ISO_8859_1), at + hdr, (at + size).toInt())
            at += size.toInt()
        }
        return out
    }

    private fun child(b: ByteArray, parent: Box, type: String): Box? = children(b, parent.body, parent.end).firstOrNull { it.type == type }

    private fun parseMoov(b: ByteArray): Map<Long, Track> {
        val top = Box("moov", 0, b.size)
        val tracks = linkedMapOf<Long, Track>()
        for (trak in children(b, 0, b.size).filter { it.type == "trak" }) {
            val tkhd = child(b, trak, "tkhd") ?: continue
            val id = if (u8(b, tkhd.body) == 1) u32(b, tkhd.body + 20) else u32(b, tkhd.body + 12)
            val mdia = child(b, trak, "mdia") ?: continue
            val mdhd = child(b, mdia, "mdhd") ?: continue
            val ts = if (u8(b, mdhd.body) == 1) u32(b, mdhd.body + 20) else u32(b, mdhd.body + 12)
            val hdlr = child(b, mdia, "hdlr")
            val video = hdlr != null && need(b, hdlr.body + 8, 4) && String(b, hdlr.body + 8, 4, Charsets.ISO_8859_1) == "vide"
            if (ts > 0) tracks[id] = Track(id, ts, video)
        }
        val mvex = child(b, top, "mvex")
        if (mvex != null) {
            tracks.values.forEach { it.fragmented = true }
            for (trex in children(b, mvex.body, mvex.end).filter { it.type == "trex" }) {
                val t = tracks[u32(b, trex.body + 4)] ?: continue
                t.defaultDuration = u32(b, trex.body + 12)
                t.defaultFlags = u32(b, trex.body + 20)
            }
        }
        return tracks
    }

    private class FragTimes(val start: Long, val duration: Long, val keyTicks: Long?)

    /** The video track's start, length and first key frame. */
    private fun parseMoof(b: ByteArray, tracks: Map<Long, Track>): FragTimes {
        val video = tracks.values.firstOrNull { it.video } ?: tracks.values.firstOrNull() ?: throw Fmp4IndexException("no track")
        for (traf in children(b, 0, b.size).filter { it.type == "traf" }) {
            val tfhd = child(b, traf, "tfhd") ?: continue
            val flags = u32(b, tfhd.body) and 0xffffff
            val id = u32(b, tfhd.body + 4)
            if (id != video.id) continue
            var at = tfhd.body + 8
            if (flags and 0x01 != 0L) at += 8
            if (flags and 0x02 != 0L) at += 4
            var defDur = video.defaultDuration
            var defFlags = video.defaultFlags
            if (flags and 0x08 != 0L) { defDur = u32(b, at); at += 4 }
            if (flags and 0x10 != 0L) at += 4
            if (flags and 0x20 != 0L) { defFlags = u32(b, at) }
            val tfdt = child(b, traf, "tfdt")
            val start = when {
                tfdt == null -> 0L
                u8(b, tfdt.body) == 1 -> u64(b, tfdt.body + 4)
                else -> u32(b, tfdt.body + 4)
            }
            var duration = 0L
            var key: Long? = null
            for (trun in children(b, traf.body, traf.end).filter { it.type == "trun" }) {
                val tf = u32(b, trun.body) and 0xffffff
                val count = u32(b, trun.body + 4)
                var p = trun.body + 8
                if (tf and 0x01 != 0L) p += 4
                var first: Long? = null
                if (tf and 0x04 != 0L) { first = u32(b, p); p += 4 }
                val per = listOf(0x100L, 0x200L, 0x400L, 0x800L).count { tf and it != 0L } * 4
                if (count * per > trun.end - p) throw Fmp4IndexException("bad trun")
                if (per == 0) {
                    // Every sample has the defaults: nothing to read per sample, and nothing here
                    // that bounds the count, so it is not walked.
                    if (key == null && count > 0 && (first ?: defFlags) and NON_SYNC == 0L) key = duration
                    if (key == null && count > 1 && defFlags and NON_SYNC == 0L) key = duration + defDur
                    duration += count * defDur
                }
                if (per > 0) for (i in 0 until count.toInt()) {
                    var q = p + i * per
                    val d = if (tf and 0x100 != 0L) u32(b, q).also { q += 4 } else defDur
                    if (tf and 0x200 != 0L) q += 4
                    val sf = if (tf and 0x400 != 0L) u32(b, q) else if (i == 0 && first != null) first else defFlags
                    if (key == null && sf and NON_SYNC == 0L) key = duration
                    duration += d
                }
            }
            // The sidx has 32 bits for it; a damaged count or duration would only make up a length.
            if (duration !in 0..0xffff_ffffL) throw Fmp4IndexException("bad fragment duration")
            return FragTimes(start, duration, key)
        }
        return FragTimes(0, 0, null)
    }

    /** `sample_is_non_sync_sample` in the sample flags. */
    private const val NON_SYNC = 0x0001_0000L
    private const val MAX_BOX = 4L shl 20

    /** A `moov` or `moof` damaged on the card can end anywhere: a read past it is a bad file, not a crash. */
    private fun need(b: ByteArray, at: Int, n: Int): Boolean {
        if (at < 0 || n > b.size - at) throw Fmp4IndexException("truncated box")
        return true
    }

    private fun u8(b: ByteArray, at: Int): Int { need(b, at, 1); return b[at].toInt() and 0xff }
    private fun u16(b: ByteArray, at: Int): Int = (u8(b, at) shl 8) or u8(b, at + 1)
    private fun u32(b: ByteArray, at: Int): Long = (u16(b, at).toLong() shl 16) or u16(b, at + 2).toLong()
    private fun u64(b: ByteArray, at: Int): Long = (u32(b, at) shl 32) or u32(b, at + 4)

    private class Bytes {
        private val out = java.io.ByteArrayOutputStream()
        fun u16(v: Int) { out.write(v ushr 8); out.write(v) }
        fun u32(v: Long) { u16((v ushr 16).toInt() and 0xffff); u16(v.toInt() and 0xffff) }
        fun u64(v: Long) { u32(v ushr 32); u32(v and 0xffffffffL) }
        fun type(t: String) = out.write(t.toByteArray(Charsets.ISO_8859_1))
        fun bytes(): ByteArray = out.toByteArray()
    }
}
