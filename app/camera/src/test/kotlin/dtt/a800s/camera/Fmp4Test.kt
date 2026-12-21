package dtt.a800s.camera

import dtt.a800s.camera.logic.Fmp4
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/**
 * The live-view demuxer against segments laid out as camweb's muxer writes them (camweb/src/live/fmp4.rs):
 * `ftyp` + `moov` with one avc1/hvc1 track at timescale 90 000, then `moof` (mfhd, traf: tfhd with
 * default-base-is-moof, tfdt v1, trun with data offset, duration, size, flags) + `mdat`.
 * The host test checks the same code against camweb's real stream and decodes the result with ffmpeg.
 */
class Fmp4Test {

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

    private val sps = byteArrayOf(0x67, 0x64, 0x00, 0x1f, 0x11, 0x22)
    private val pps = byteArrayOf(0x68, 0x33, 0x44)
    private val vps = byteArrayOf(0x40, 0x01, 0x0c)
    private val hsps = byteArrayOf(0x42, 0x01, 0x01, 0x55)
    private val hpps = byteArrayOf(0x44, 0x01, 0x66)

    private fun avcC() = box(
        "avcC",
        byteArrayOf(1, sps[1], sps[2], sps[3], 0xff.toByte(), 0xe1.toByte()), u16(sps.size), sps,
        byteArrayOf(1), u16(pps.size), pps,
    )

    private fun hvcC(): ByteArray {
        val head = ByteArray(21).also { it[0] = 1 } + byteArrayOf(((1 shl 3) or (1 shl 2) or 3).toByte(), 3)
        val arrays = listOf(32 to vps, 33 to hsps, 34 to hpps).map { (t, n) -> cat(byteArrayOf((0x80 or t).toByte()), u16(1), u16(n.size), n) }
        return box("hvcC", head, *arrays.toTypedArray())
    }

    private fun init(entry: String, config: ByteArray, width: Int = 640, height: Int = 360): ByteArray {
        val sampleEntry = box(
            entry,
            ByteArray(6), u16(1), u16(0), u16(0), ByteArray(12), u16(width), u16(height),
            u32(0x00480000), u32(0x00480000), u32(0), u16(1), ByteArray(32), u16(0x18), u16(0xffff), config,
        )
        val mdhd = full("mdhd", 0, 0, u32(0), u32(0), u32(90_000), u32(0), u16(0x55c4), u16(0))
        val stbl = box("stbl", full("stsd", 0, 0, u32(1), sampleEntry), full("stts", 0, 0, u32(0)))
        val trak = box("trak", full("tkhd", 0, 3, ByteArray(80)), box("mdia", mdhd, full("hdlr", 0, 0, u32(0), "vide".toByteArray(), ByteArray(13)), box("minf", stbl)))
        return cat(box("ftyp", "iso5".toByteArray(), u32(512)), box("moov", full("mvhd", 0, 0, ByteArray(96)), trak, box("mvex")))
    }

    private fun fragment(seq: Long, decodeTime: Long, key: Boolean, vararg nals: ByteArray): ByteArray {
        val payload = cat(*nals.map { cat(u32(it.size.toLong()), it) }.toTypedArray())
        val flags = if (key) 0x02000000L else 0x01010000L
        fun moof(offset: Long) = box(
            "moof",
            full("mfhd", 0, 0, u32(seq)),
            box(
                "traf",
                full("tfhd", 0, 0x020000, u32(1)),
                full("tfdt", 1, 0, u64(decodeTime)),
                full("trun", 0, 0x000701, u32(1), u32(offset), u32(3600), u32(payload.size.toLong()), u32(flags)),
            ),
        )
        val m = moof(moof(0).size + 8L)
        return cat(m, box("mdat", payload))
    }

    private val sc = byteArrayOf(0, 0, 0, 1)

    @Test
    fun h264InitGivesSizeAndParameterSets() {
        val t = Fmp4.parseInit(init("avc1", avcC()))
        assertEquals("h264", t.format)
        assertEquals("video/avc", t.mime)
        assertEquals(640 to 360, t.width to t.height)
        assertEquals(90_000, t.timescale)
        assertEquals(4, t.nalLengthSize)
        assertContentEquals(sc + sps, t.csd[0])
        assertContentEquals(sc + pps, t.csd[1])
    }

    @Test
    fun h265InitPutsVpsSpsPpsInOneCsd() {
        val t = Fmp4.parseInit(init("hvc1", hvcC(), 1920, 1080))
        assertEquals("video/hevc", t.mime)
        assertEquals(1920 to 1080, t.width to t.height)
        assertEquals(1, t.csd.size)
        assertContentEquals(sc + vps + sc + hsps + sc + hpps, t.csd[0])
    }

    @Test
    fun fragmentsBecomeAnnexBAccessUnits() {
        val t = Fmp4.parseInit(init("avc1", avcC()))
        val idr = byteArrayOf(0x65, 1, 2, 3, 4)
        val sei = byteArrayOf(0x06, 9)
        val key = Fmp4.samples(fragment(1, 90_000, true, sei, idr), t).single()
        assertTrue(key.key)
        assertEquals(1_000_000, key.timeUs)
        assertContentEquals(sc + sei + sc + idr, key.data)
        val p = Fmp4.samples(fragment(2, 93_600, false, byteArrayOf(0x41, 7)), t).single()
        assertFalse(p.key)
        assertEquals(1_040_000, p.timeUs)
    }

    @Test
    fun sameParameterSetsNeedNoNewDecoder() {
        val a = Fmp4.parseInit(init("avc1", avcC()))
        assertTrue(a.sameAs(Fmp4.parseInit(init("avc1", avcC()))))
        assertFalse(a.sameAs(Fmp4.parseInit(init("avc1", avcC(), 1280, 720))))
    }

    /** 2^63 - 8: added to an offset of 8 it is negative. */
    private val huge = Long.MAX_VALUE - 7

    // Each of these ended the app (gap-live-chain-3): OutOfMemoryError after a second of walking
    // backwards or adding samples, or an index error nobody caught. The time limit is the check
    // that nothing loops first.
    @Test(timeOut = 5_000)
    fun aBoxSizeThatOverflowsIsRefused() {
        val t = Fmp4.parseInit(init("avc1", avcC()))
        val f = cat(box("free"), u32(1), "free".toByteArray(), u64(huge))
        assertEquals(24, f.size)
        assertFailsWith<Fmp4.Fmp4Exception> { Fmp4.samples(f, t) }
        assertFailsWith<Fmp4.Fmp4Exception> { Fmp4.parseInit(f) }
    }

    @Test(timeOut = 5_000)
    fun aSampleCountTheFragmentCantHoldIsRefused() {
        val t = Fmp4.parseInit(init("avc1", avcC()))
        // No per-sample fields and no default size: nothing else bounds the count.
        val traf = box("traf", full("tfhd", 0, 0x020000, u32(1)), full("trun", 0, 1, u32(0x7fffffff), u32(60)))
        val f = cat(box("moof", traf), box("mdat"))
        assertEquals(60, f.size)
        assertFailsWith<Fmp4.Fmp4Exception> { Fmp4.samples(f, t) }
        val negative = cat(box("moof", box("traf", full("tfhd", 0, 0x020000, u32(1)), full("trun", 0, 0, u32(0xffffffffL)))), box("mdat"))
        assertFailsWith<Fmp4.Fmp4Exception> { Fmp4.samples(negative, t) }
    }

    @Test(timeOut = 5_000)
    fun samplesThatAllPointAtTheSameBytesAreRefused() {
        val t = Fmp4.parseInit(init("avc1", avcC()))
        val nal = cat(u32(96), ByteArray(96) { 0x41 })
        fun moof(offset: Long) = box(
            "moof",
            box("traf", full("tfhd", 0, 0x020000, u32(1)), *Array(200) { full("trun", 0, 0x000201, u32(1), u32(offset), u32(nal.size.toLong())) }),
        )
        assertFailsWith<Fmp4.Fmp4Exception> { Fmp4.samples(cat(moof(moof(0).size + 8L), box("mdat", nal)), t) }
    }

    @Test(timeOut = 5_000)
    fun aBaseOffsetOutsideTheFragmentIsRefused() {
        val t = Fmp4.parseInit(init("avc1", avcC()))
        for (base in listOf(Long.MAX_VALUE, Long.MAX_VALUE - 4, Long.MIN_VALUE, -1L, 1L shl 40)) for (offset in listOf(0L, 1L, 0xffffffffL)) {
            val traf = box(
                "traf",
                full("tfhd", 0, 0x000001, u32(1), u64(base)),
                full("trun", 0, 0x000201, u32(1), u32(offset), u32(6)),
            )
            assertFailsWith<Fmp4.Fmp4Exception>("base $base offset $offset") { Fmp4.samples(cat(box("moof", traf), box("mdat", ByteArray(6))), t) }
        }
    }

    @Test(timeOut = 60_000)
    fun anyDamagedByteEndsQuicklyInASampleOrAnError() {
        val i = init("avc1", avcC())
        val t = Fmp4.parseInit(i)
        val f = fragment(1, 90_000, true, byteArrayOf(0x65, 1, 2, 3))
        for (at in f.indices) for (v in listOf(0, 1, 0x7f, 0x80, 0xff)) {
            val bad = f.copyOf().also { it[at] = v.toByte() }
            try { Fmp4.samples(bad, t) } catch (_: Fmp4.Fmp4Exception) { }
        }
        for (at in i.indices) for (v in listOf(0, 1, 0x7f, 0x80, 0xff)) {
            val bad = i.copyOf().also { it[at] = v.toByte() }
            try { Fmp4.parseInit(bad) } catch (_: Fmp4.Fmp4Exception) { }
        }
    }

    @Test
    fun damagedInputIsAnErrorNotACrash() {
        val i = init("avc1", avcC())
        assertFailsWith<Fmp4.Fmp4Exception> { Fmp4.parseInit(i.copyOf(i.size - 10)) }
        assertFailsWith<Fmp4.Fmp4Exception> { Fmp4.parseInit(box("ftyp", ByteArray(8))) }
        val t = Fmp4.parseInit(i)
        val f = fragment(1, 0, true, byteArrayOf(0x65, 1))
        assertFailsWith<Fmp4.Fmp4Exception> { Fmp4.samples(f.copyOf(f.size - 3), t) }
    }
}
