package dtt.a800s.camera

import dtt.a800s.camera.logic.ByteRanges
import dtt.a800s.camera.logic.ClipLayout
import dtt.a800s.camera.logic.ClipPlayback
import dtt.a800s.camera.logic.Fmp4Index
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.file.Files
import java.time.Instant
import java.time.LocalDateTime
import kotlin.math.roundToLong
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * [Fmp4Index] on files laid out as recorderd writes them (recorderd/src/mp4/write.rs): `ftyp` +
 * `moov` (video `hvc1` at 90 kHz and AAC audio, `mvex`/`trex`, `mvhd` duration 0), then per
 * 0.5 s one `moof` (tfhd default-base-is-moof, tfdt v1, trun 0x701 with per-sample duration,
 * size and flags; one traf per track) + `mdat`. A key frame every second fragment (1 s GOP).
 * The host test (core-bridge `CoreRecorderdTest`) runs the same code on clips recorderd itself
 * wrote and checks the result with ffprobe and an ffmpeg seek.
 */
class Fmp4IndexTest {

    private fun u16(v: Int) = byteArrayOf((v shr 8).toByte(), v.toByte())
    private fun u32(v: Long) = byteArrayOf((v shr 24).toByte(), (v shr 16).toByte(), (v shr 8).toByte(), v.toByte())
    private fun u64(v: Long) = u32(v ushr 32) + u32(v and 0xffffffffL)
    private fun cat(vararg parts: ByteArray): ByteArray = ByteArrayOutputStream().apply { parts.forEach { write(it) } }.toByteArray()
    private fun box(type: String, vararg payload: ByteArray): ByteArray {
        val body = cat(*payload)
        return cat(u32(8L + body.size), type.toByteArray(Charsets.ISO_8859_1), body)
    }
    private fun full(type: String, version: Int, flags: Int, vararg payload: ByteArray) =
        box(type, byteArrayOf(version.toByte(), (flags shr 16).toByte(), (flags shr 8).toByte(), flags.toByte()), *payload)

    private fun trak(id: Long, timescale: Long, handler: String) = box(
        "trak",
        full("tkhd", 0, 3, u32(0), u32(0), u32(id), u32(0), u32(0)),
        box(
            "mdia",
            full("mdhd", 0, 0, u32(0), u32(0), u32(timescale), u32(0), u16(0), u16(0)),
            full("hdlr", 0, 0, u32(0), handler.toByteArray(Charsets.ISO_8859_1), u32(0), u32(0), u32(0), byteArrayOf(0)),
        ),
    )

    private val init = cat(
        box("ftyp", "iso5".toByteArray(), u32(512), "iso5".toByteArray(), "iso6".toByteArray(), "mp41".toByteArray()),
        box(
            "moov",
            full("mvhd", 0, 0, u32(0), u32(0), u32(1000), u32(0)),
            trak(1, 90_000, "vide"),
            trak(2, 48_000, "soun"),
            box("mvex", full("trex", 0, 0, u32(1), u32(1), u32(0), u32(0), u32(0)), full("trex", 0, 0, u32(2), u32(1), u32(1024), u32(0), u32(0))),
        ),
    )

    /** One 0.5 s fragment: 15 video samples of 3000 ticks, then 23 AAC frames. */
    private fun fragment(seq: Int, key: Boolean): ByteArray = fragment(seq, if (key) 0 else null)

    /** Picture [key] is a key frame. */
    private fun fragment(seq: Int, key: Int?): ByteArray {
        val video = 15
        val audio = 23
        fun trun(n: Int, dur: Long, size: Long, flags: (Int) -> Long, dataOffset: Int) =
            full("trun", 0, 0x701, u32(n.toLong()), u32(dataOffset.toLong()), *(0 until n).flatMap { i -> listOf(u32(dur), u32(size), u32(flags(i))) }.toTypedArray())
        val keyFlags = 0x0200_0000L
        val nonKey = 0x0101_0000L
        fun moof(off: Int) = box(
            "moof",
            full("mfhd", 0, 0, u32(seq.toLong())),
            box("traf", full("tfhd", 0, 0x02_0000, u32(1)), full("tfdt", 1, 0, u64(seq * 45_000L)), trun(video, 3000, 10, { if (it == key) keyFlags else nonKey }, off)),
            box("traf", full("tfhd", 0, 0x02_0000, u32(2)), full("tfdt", 1, 0, u64(seq * 24_000L)), trun(audio, 1024, 4, { keyFlags }, off + video * 10)),
        )
        val size = moof(0).size
        return cat(moof(size + 8), box("mdat", ByteArray(video * 10 + audio * 4) { seq.toByte() }))
    }

    private fun clip(fragments: Int, keyEvery: Int = 2): ByteArray = cat(init, *(0 until fragments).map { fragment(it, it % keyEvery == 0) }.toTypedArray())

    private fun tmp(name: String, bytes: ByteArray): File = Files.createTempDirectory("fmp4ix").toFile().resolve(name).also { it.writeBytes(bytes) }

    private fun boxesOf(b: ByteArray): List<Pair<String, IntRange>> {
        val out = mutableListOf<Pair<String, IntRange>>()
        var at = 0
        while (at + 8 <= b.size) {
            val size = ((b[at].toInt() and 0xff) shl 24) or ((b[at + 1].toInt() and 0xff) shl 16) or ((b[at + 2].toInt() and 0xff) shl 8) or (b[at + 3].toInt() and 0xff)
            out += String(b, at + 4, 4, Charsets.ISO_8859_1) to (at until at + size)
            at += size
        }
        return out
    }

    private fun be32(b: ByteArray, at: Int): Long = ((b[at].toLong() and 0xff) shl 24) or ((b[at + 1].toLong() and 0xff) shl 16) or ((b[at + 2].toLong() and 0xff) shl 8) or (b[at + 3].toLong() and 0xff)

    @Test
    fun aRecorderdClipGetsASidxAfterItsInitSegment() {
        val src = tmp("NO20261218-090000-000001F.mp4", clip(120))
        val dst = File(src.parentFile, "play.mp4")
        val ix = Fmp4Index.seekable(src, dst)
        assertEquals(1, ix.trackId)
        assertEquals(90_000, ix.timescale)
        assertEquals(120, ix.fragments.size)
        assertEquals(60.0, ix.durationS, 1e-9)
        assertEquals(init.size.toLong(), ix.initSize)
        // A reference per key frame: 60 one-second runs, each starting at a key frame.
        assertEquals(60, ix.references.size)
        assertTrue(ix.references.all { it.fragments.first().keyTicks == 0L && it.fragments.size == 2 })
        assertEquals((0 until 60).map { it.toDouble() }, ix.seekPointsS)

        val out = dst.readBytes()
        val boxes = boxesOf(out)
        assertEquals(listOf("ftyp", "moov", "sidx"), boxes.take(3).map { it.first })
        assertEquals(120, boxes.count { it.first == "moof" })
        assertEquals(src.length() + boxes[2].second.count(), dst.length())
        // Init and fragments unchanged, only moved behind the sidx.
        assertContentEquals(src.readBytes().copyOfRange(0, init.size), out.copyOfRange(0, init.size))
        val sidxEnd = boxes[2].second.last + 1
        assertContentEquals(src.readBytes().copyOfRange(init.size, src.length().toInt()), out.copyOfRange(sidxEnd, out.size))

        // sidx v1: reference_ID 1, timescale 90 000, earliest time 0, first_offset 0, 60 references.
        val s = boxes[2].second.first
        assertEquals(1L shl 24, be32(out, s + 8))
        assertEquals(1, be32(out, s + 12))
        assertEquals(90_000, be32(out, s + 16))
        assertEquals(0, be32(out, s + 20) shl 32 or be32(out, s + 24))
        assertEquals(0, be32(out, s + 28) shl 32 or be32(out, s + 32))
        assertEquals(60, be32(out, s + 36) and 0xffff)
        var offset = sidxEnd.toLong()
        for (r in 0 until 60) {
            val at = s + 40 + r * 12
            val size = be32(out, at)
            assertEquals(90_000, be32(out, at + 4), "one second per reference")
            assertEquals(0x9000_0000L, be32(out, at + 8), "starts with a key frame (SAP type 1)")
            assertEquals("moof", String(out, offset.toInt() + 4, 4, Charsets.ISO_8859_1), "reference $r starts at a moof")
            offset += size
        }
        assertEquals(out.size.toLong(), offset, "the references cover every fragment")
    }

    @Test
    fun aCutTailIsDroppedAtTheLastWholeFragment() {
        val whole = clip(10)
        // A download that stopped (or a clip still being recorded): half of the last mdat, then
        // a moof without its mdat, then a lone header.
        val f9 = fragment(9, false)
        for (cut in listOf(whole.size - f9.size / 2, whole.size - 4, whole.size - f9.size + 20)) {
            val src = tmp("cut.mp4", whole.copyOf(cut))
            val dst = File(src.parentFile, "play.mp4")
            val ix = Fmp4Index.seekable(src, dst)
            assertEquals(9, ix.fragments.size, "cut at $cut")
            assertEquals(4.5, ix.durationS, 1e-9)
            assertEquals("mdat", boxesOf(dst.readBytes()).last().first)
            assertEquals(whole.size - f9.size + Fmp4Index.sidx(ix).size, dst.length().toInt())
        }
        // Only the init segment: nothing to play yet, nothing to index.
        val bare = Fmp4Index.seekable(tmp("init.mp4", init), File(Files.createTempDirectory("x").toFile(), "o.mp4"))
        assertTrue(bare.fragments.isEmpty())
        assertTrue(bare.fragmented, "an init segment alone: fragmented, nothing recorded yet")
    }

    @Test
    fun aClipThatStartsWithoutAKeyFrameStillCoversEveryByte() {
        // Key frames every third fragment from fragment 1: the first reference starts without one.
        val bytes = cat(init, *(0 until 7).map { fragment(it, it % 3 == 1) }.toTypedArray())
        val ix = Fmp4Index.seekable(tmp("k.mp4", bytes), File(Files.createTempDirectory("x").toFile(), "o.mp4"))
        assertEquals(listOf(1, 3, 3), ix.references.map { it.fragments.size })
        assertNull(ix.references.first().fragments.first().keyTicks)
        val sidx = Fmp4Index.sidx(ix)
        assertEquals(0L, be32(sidx, 40 + 8), "no SAP claimed for the first run")
        assertEquals(0x9000_0000L, be32(sidx, 52 + 8))
    }

    @Test
    fun aFileThatHasASidxOrIsNotFragmentedIsCopiedAsItIs() {
        val withSidx = cat(init, full("sidx", 1, 0, ByteArray(28)), fragment(0, true), fragment(1, false))
        val src = tmp("s.mp4", withSidx)
        val dst = File(src.parentFile, "o.mp4")
        assertTrue(Fmp4Index.seekable(src, dst).hadSidx)
        assertContentEquals(withSidx, dst.readBytes())

        val plain = cat(box("ftyp", "isom".toByteArray(), u32(0)), box("mdat", ByteArray(100)), box("moov", full("mvhd", 0, 0, u32(0), u32(0), u32(1000), u32(5000)), trak(1, 1000, "vide")))
        val p = tmp("p.mp4", plain)
        val pd = File(p.parentFile, "o.mp4")
        val px = Fmp4Index.seekable(p, pd)
        assertTrue(px.fragments.isEmpty())
        assertFalse(px.fragmented, "a plain MP4 plays as it is")
        assertContentEquals(plain, pd.readBytes())
    }

    private fun moofOf(vararg traf: ByteArray) = cat(box("moof", box("traf", *traf)), box("mdat", ByteArray(8)))
    private fun indexOf(vararg parts: ByteArray) = Fmp4Index.index(tmp("d.mp4", cat(init, *parts)))

    // gap-live-chain-3: a clip damaged on the card must be "can't be played", not a crash.
    @Test(timeOut = 10_000)
    fun aDamagedMoofIsRefusedQuickly() {
        val tfhd = full("tfhd", 0, 0x02_0000, u32(1))
        // The moof ends in an 8-byte tfdt: there is no version byte to read.
        assertFailsWith<Fmp4Index.Fmp4IndexException> { indexOf(moofOf(tfhd, box("tfdt"))) }
        // A box size that overflows sent the walk back to the start, for ever.
        val loop = cat(box("moof", box("free"), u32(1), "free".toByteArray(), u64(Long.MAX_VALUE - 7)), box("mdat", ByteArray(8)))
        assertEquals(0.0, indexOf(loop).durationS)
        // A damaged count with nothing per sample: 2^31 rounds of a loop.
        val trex = full("tfhd", 0, 0x02_0008, u32(1), u32(3000))
        assertFailsWith<Fmp4Index.Fmp4IndexException> { indexOf(moofOf(trex, full("trun", 0, 0, u32(0x7fffffff)))) }
    }

    @Test
    fun samplesWithoutTheirOwnFieldsCountByTheDefaults() {
        val f = moofOf(full("tfhd", 0, 0x02_0028, u32(1), u32(3000), u32(0x0101_0000)), full("tfdt", 1, 0, u64(0)), full("trun", 0, 0x4, u32(15), u32(0x0200_0000)))
        val one = indexOf(f).fragments.single()
        assertEquals(45_000, one.durationTicks)
        assertEquals(0, one.keyTicks, "by the first sample's own flags")
    }

    @Test(timeOut = 120_000)
    fun anyDamagedByteOfAMoofEndsQuicklyInAnIndexOrAnError() {
        val f = fragment(0, true)
        val moof = f.size - (15 * 10 + 23 * 4) - 8
        val dir = Files.createTempDirectory("fmp4ix").toFile()
        val file = File(dir, "d.mp4")
        for (at in 0 until minOf(moof, 160)) for (v in listOf(0, 1, 0x7f, 0xff)) {
            file.writeBytes(cat(init, f.copyOf().also { it[at] = v.toByte() }))
            try { Fmp4Index.index(file) } catch (_: Fmp4Index.Fmp4IndexException) { }
        }
        for (at in init.indices) {
            file.writeBytes(cat(init.copyOf().also { it[at] = 0xff.toByte() }, f))
            try { Fmp4Index.index(file) } catch (_: Fmp4Index.Fmp4IndexException) { }
        }
        dir.deleteRecursively()
    }

    @Test
    fun notAnMp4IsRefused() {
        assertFailsWith<Fmp4Index.Fmp4IndexException> { Fmp4Index.index(tmp("x.mp4", ByteArray(4096) { 7 })) }
        assertFailsWith<Fmp4Index.Fmp4IndexException> { Fmp4Index.index(tmp("y.mp4", cat(box("ftyp", "iso5".toByteArray()), fragment(0, true)))) }
    }

    private fun file(side: CameraSide, name: String, path: String, low: String? = null, kind: FileKind = FileKind.VIDEO) =
        ClipFile(side, name, path, 1, Instant.EPOCH, kind, growing = false, thumb = true, lowResPath = low)

    @Test
    fun theViewerPlaysTheFrontLowResCopyAndTheRearFile() {
        val c = Clip(
            "NO20261218-090000-000001", ClipCategory.NORMAL, "NO", LocalDateTime.of(2026, 12, 18, 9, 0), 1, 60.0, false, null, false,
            listOf(
                file(CameraSide.FRONT, "NO20261218-090000-000001F.mp4", "Normal/Front/NO20261218-090000-000001F.mp4", "Normal/.s_Front/NO20261218-090000-000001F.mp4"),
                file(CameraSide.REAR, "NO20261218-090000-000001B.mp4", "Normal/Back/NO20261218-090000-000001B.mp4"),
            ),
        )
        assertEquals(listOf(CameraSide.FRONT, CameraSide.REAR), ClipPlayback.sides(c))
        val front = ClipPlayback.source(c, CameraSide.FRONT)!!
        assertEquals("Normal/.s_Front/NO20261218-090000-000001F.mp4", front.path)
        assertTrue(front.lowRes)
        assertEquals("NO20261218-090000-000001F-low.mp4", front.cacheName)
        val full = ClipPlayback.source(c, CameraSide.FRONT, fullQuality = true)!!
        assertEquals("Normal/Front/NO20261218-090000-000001F.mp4", full.path)
        assertEquals("NO20261218-090000-000001F.mp4", full.cacheName)
        val rear = ClipPlayback.source(c, CameraSide.REAR)!!
        assertEquals("Normal/Back/NO20261218-090000-000001B.mp4", rear.path)
        assertFalse(rear.lowRes)
        // A photo has nothing to play; a front-only clip has no rear.
        val photo = c.copy(files = listOf(file(CameraSide.FRONT, "PH.jpg", "Photo/Front/PH.jpg", kind = FileKind.PHOTO)))
        assertNull(ClipPlayback.source(photo, CameraSide.FRONT))
        assertEquals(emptyList(), ClipPlayback.sides(photo))
        assertNull(ClipPlayback.source(c.copy(files = c.files.take(1)), CameraSide.REAR))
    }

    @Test
    fun aPerformanceResultOpensItsClipAtTheRun() {
        assertEquals(0.0, ClipPlayback.startS(null, 60.0))
        assertEquals(31.5, ClipPlayback.startS(31.5, 60.0))
        assertEquals(31.5, ClipPlayback.startS(31.5, null))
        assertEquals(0.0, ClipPlayback.startS(75.0, 60.0))
        assertEquals(0.0, ClipPlayback.startS(59.6, 60.0), "in the last second there is nothing left to see")
        assertEquals(0.0, ClipPlayback.startS(-1.0, 60.0))
        assertEquals(0.0, ClipPlayback.startS(Double.NaN, 60.0))
    }

    // ---- ClipLayout: the same file, made while it downloads ----

    private fun layoutOf(src: File): ClipLayout {
        val ix = Fmp4Index.index(src)
        return assertNotNull(ClipLayout.of(ClipIndex(src.length(), "\"1\"", ix.initSize, ix.trackId, ix.timescale, ix.fragments)))
    }

    @Test
    fun theLayoutIsTheSeekableFileByteForByte() {
        val whole = clip(10)
        for (cut in listOf(whole.size, whole.size - 30)) {
            val src = tmp("a.mp4", whole.copyOf(cut))
            val seekable = File(src.parentFile, "b.mp4").also { Fmp4Index.seekable(src, it) }.readBytes()
            val l = layoutOf(src)
            assertEquals(seekable.size.toLong(), l.size)
            val made = ByteArray(seekable.size) { i -> l.cameraOffset(i.toLong())?.let { whole[it.toInt()] } ?: l.sidx[i - l.initSize.toInt()] }
            assertContentEquals(seekable, made)
        }
    }

    @Test
    fun theLayoutKnowsWhereAPlayerReads() {
        val src = tmp("a.mp4", clip(10))
        val f = Fmp4Index.index(src).fragments
        val l = layoutOf(src)
        // A key frame every second, a fragment every half.
        assertEquals(f[0].offset, l.seekOffset(0))
        assertEquals(f[2].offset, l.seekOffset(1_700))
        assertEquals(f[4].offset, l.seekOffset(2_000))
        assertEquals(f[8].offset, l.seekOffset(60_000))
        assertEquals(f[1].offset, l.endOffset(0))
        assertEquals(f[3].offset, l.endOffset(1_400))
        assertEquals(src.length(), l.endOffset(60_000))
        assertEquals(0f, l.share(0))
        assertEquals(0.5f, l.share(f[5].offset), 0.001f)
        assertEquals(1f, l.share(l.end))
    }

    /**
     * recorderd cuts by time. After a fragment with one picture more, none begins with a key frame
     * any more, and a clip that could only start at such fragments started from its beginning.
     */
    @Test
    fun aPlayerStartsAtAKeyFrameInsideAFragment() {
        val src = tmp("a.mp4", cat(init, fragment(0, true), fragment(1, false), *(2 until 8).map { fragment(it, if (it % 2 == 1) 14 else null) }.toTypedArray()))
        val ix = Fmp4Index.index(src)
        assertEquals(listOf(0L, null, null, 42_000L, null, 42_000L, null, 42_000L), ix.fragments.map { it.keyTicks })
        // Fragment 3 begins at 1.5 s and its key frame is 14 pictures on.
        assertEquals(listOf(0.0, 1.5 + 14 / 30.0, 2.5 + 14 / 30.0, 3.5 + 14 / 30.0).map { (it * 90_000).roundToLong() }, ix.references.map { it.ticks })
        assertEquals(listOf(3, 2, 2, 1), ix.references.map { it.fragments.size })
        val sidx = Fmp4Index.sidx(ix)
        assertEquals(listOf(177_000L, 90_000L, 90_000L, 3_000L), (0 until 4).map { be32(sidx, 44 + it * 12) })
        val l = layoutOf(src)
        assertEquals(ix.fragments[0].offset, l.seekOffset(1_900), "the key frame comes after this")
        assertEquals(ix.fragments[3].offset, l.seekOffset(2_000))
        assertEquals(ix.fragments[5].offset, l.seekOffset(3_900))
        assertEquals(ix.fragments[7].offset, l.seekOffset(60_000))
    }

    @Test
    fun anIndexThatIsNotAPlainRunOfFragmentsIsNotUsed() {
        val src = tmp("a.mp4", clip(4))
        val ix = Fmp4Index.index(src)
        fun of(f: List<Fmp4Index.Fragment>, init: Long = ix.initSize, size: Long = src.length()) = ClipLayout.of(ClipIndex(size, null, init, 1, 90_000, f))
        assertNotNull(of(ix.fragments))
        assertNull(of(emptyList()))
        assertNull(of(ix.fragments - ix.fragments[1]), "a hole")
        assertNull(of(ix.fragments, init = 10), "bytes between the init segment and the first fragment")
        assertNull(of(ix.fragments, size = 100), "past the file's end")
    }

    @Test
    fun byteRangesJoinAndFindTheirGaps() {
        val r = ByteRanges(listOf(10L to 20L, 40L to 50L))
        assertEquals(0L to 10L, r.gap(0, 100))
        assertEquals(20L to 40L, r.gap(12, 100))
        assertEquals(20L to 30L, r.gap(12, 30))
        assertEquals(50L to 100L, r.gap(40, 100))
        assertNull(r.gap(12, 20))
        assertEquals(20, r.endFrom(10))
        assertEquals(20, r.endFrom(20))
        r.add(20, 25)
        r.add(5, 5)
        assertEquals(listOf(10L to 25L, 40L to 50L), r.list)
        r.add(0, 45)
        assertEquals(listOf(0L to 50L), r.list)
        r.add(3, 9)
        assertEquals(50, r.total)
    }
}
