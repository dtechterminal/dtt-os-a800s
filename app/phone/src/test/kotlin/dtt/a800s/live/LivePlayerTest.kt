package dtt.a800s.live

import android.graphics.SurfaceTexture
import android.view.Surface
import dtt.a800s.camera.LiveFrame
import dtt.a800s.car.RearViewPolicy
import dtt.a800s.car.RearViewStatus
import dtt.a800s.car.RemoteLiveView
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * [LivePlayer] with a fake decoder: what follows a decoder error (app-perf-1). It used to leave
 * the last picture up as "live" until the camera ended the stream, up to ten minutes later.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class LivePlayerTest {

    // ---- a stream as the camera sends it, small enough to read ----

    private fun u32(v: Long) = byteArrayOf((v shr 24).toByte(), (v shr 16).toByte(), (v shr 8).toByte(), v.toByte())
    private fun box(type: String, vararg payload: ByteArray): ByteArray {
        val body = ByteArrayOutputStream().apply { payload.forEach { write(it) } }.toByteArray()
        return u32(8L + body.size) + type.toByteArray(Charsets.ISO_8859_1) + body
    }

    private val init: ByteArray = run {
        val sps = byteArrayOf(0x67, 0x64, 0x00, 0x1f)
        val pps = byteArrayOf(0x68, 0x33)
        val avcC = box("avcC", byteArrayOf(1, 0x64, 0, 0x1f, 0xff.toByte(), 0xe1.toByte(), 0, 4), sps, byteArrayOf(1, 0, 2), pps)
        val entry = box("avc1", ByteArray(24), byteArrayOf(2, 0x80.toByte(), 1, 0x68), ByteArray(50), avcC)
        val stbl = box("stbl", box("stsd", u32(0), u32(1), entry))
        box("moov", box("trak", box("mdia", box("mdhd", u32(0), u32(0), u32(0), u32(90_000), u32(0), u32(0)), box("minf", stbl))))
    }

    private fun media(n: Int, key: Boolean): LiveFrame.Media {
        val nal = byteArrayOf(0, 0, 0, 2, if (key) 0x65 else 0x41, n.toByte())
        fun moof(offset: Long) = box(
            "moof",
            box(
                "traf",
                box("tfhd", u32(0x020000), u32(1)),
                box("tfdt", u32(0), u32(n * 3600L)),
                box("trun", u32(0x000701), u32(1), u32(offset), u32(3600), u32(nal.size.toLong()), u32(if (key) 0x02000000 else 0x01010000)),
            ),
        )
        return LiveFrame.Media(moof(moof(0).size + 8L) + box("mdat", nal), key)
    }

    // ---- the fakes ----

    /** The player's thread, on the test's virtual time. */
    private class Loop(private val scope: TestScope) : PlayerLoop {
        override fun post(block: () -> Unit): Boolean { scope.backgroundScope.launch { block() }; return true }
        override fun postDelayed(ms: Long, block: () -> Unit) { scope.backgroundScope.launch { delay(ms); block() } }
        override fun isCurrent() = true
        override fun quit() = Unit
    }

    private class Decoder(private val events: VideoDecoder.Events) : VideoDecoder {
        val queued = mutableListOf<Pair<Long, Boolean>>()
        var broken = false
        var released = 0
        private fun check() = check(!broken) { "the codec is in its error state" }
        override fun setOutputSurface(s: Surface) = check()
        override fun inputBuffer(index: Int): ByteBuffer { check(); return ByteBuffer.allocate(1_000) }
        override fun queue(index: Int, size: Int, timeUs: Long, key: Boolean) { check(); queued += timeUs to key }
        override fun output(index: Int, render: Boolean) = check()
        override fun release() { released++ }

        fun freeInputs(n: Int = 4) = repeat(n) { events.onInput(this, it) }
        fun render() = events.onRendered(this, queued.last().first, System.nanoTime())
        fun output() = events.onOutput(this, 0, queued.last().first, 100)
        fun error(transient: Boolean = false) = events.onError(this, IllegalStateException("error"), transient)
    }

    private class Rig(private val scope: TestScope) {
        val decoders = mutableListOf<Decoder>()
        val errors = mutableListOf<String>()
        var refuse = false
        val player = LivePlayer(
            object : LivePlayer.Listener { override fun onError(message: String) { errors += message } },
            Loop(scope),
        ) { _, _, events ->
            check(!refuse) { "no codec free" }
            Decoder(events).also { decoders += it }
        }
        val now get() = decoders.last()

        fun send(vararg frames: LiveFrame) {
            frames.forEach(player::onFrame)
            scope.runCurrent()
        }
    }

    /** A player showing the camera's picture: Meta, Init and one rendered key frame. */
    private fun TestScope.playing(): Rig = Rig(this).also { r ->
        r.player.setSurface(Surface(SurfaceTexture(0)), 640, 360)
        r.start()
        r.now.render()
    }

    private fun Rig.start() {
        send(LiveFrame.Meta("avc1.64001f", 640, 360, "h264"), LiveFrame.Init(init))
        now.freeInputs()
        send(media(0, key = true))
    }

    @Test
    fun aFailedDecoderIsMadeAgainAndGoesOnAtTheNextKeyFrame() = runTest {
        val r = playing()
        val first = r.now
        first.error()
        assertEquals(1, first.released, "a codec in its error state is let go of")
        r.send(media(1, key = false))
        advanceTimeBy(250)
        assertEquals(2, r.decoders.size, "a new decoder on the same stream")
        r.now.freeInputs()
        r.send(media(2, key = false))
        assertTrue(r.now.queued.isEmpty(), "nothing decodes before a key frame")
        r.send(media(3, key = true), media(4, key = false))
        assertEquals(listOf(true, false), r.now.queued.map { it.second })
        assertEquals(emptyList(), r.errors)
        assertNull(r.player.problem.value)
    }

    @Test
    fun aDecoderThatThrowsOnInputOrOutputIsMadeAgainToo() = runTest {
        // A recoverable error only shows as an IllegalStateException on the next call.
        val r = playing()
        r.now.broken = true
        r.send(media(1, key = false))
        advanceTimeBy(250)
        assertEquals(2, r.decoders.size)
        r.now.freeInputs()
        r.send(media(2, key = true))
        r.now.render()
        r.now.broken = true
        r.now.output()
        advanceTimeBy(250)
        assertEquals(3, r.decoders.size)
    }

    @Test
    fun aTransientErrorKeepsTheDecoder() = runTest {
        val r = playing()
        r.now.error(transient = true)
        advanceTimeBy(5_000)
        assertEquals(1, r.decoders.size)
        r.send(media(1, key = false), media(2, key = true))
        assertEquals(2, r.now.queued.size, "the key frame before and the key frame after")
    }

    @Test
    fun afterThreeTriesItSaysSoAndAsksForTheStreamAgainOnce() = runTest {
        val r = playing()
        repeat(4) {
            assertEquals(emptyList(), r.errors)
            r.now.error()
            advanceTimeBy(1_000)
        }
        assertEquals(4, r.decoders.size, "the first and three more")
        assertEquals(listOf("Live video stopped: the decoder failed"), r.errors)
        assertEquals(r.errors.single(), r.player.problem.value)
        assertEquals(1, r.player.reopen.value)

        // The stream comes again from its start and the decoder still fails: words, no more reopens.
        r.start()
        assertNull(r.player.problem.value, "the new stream gets its chance")
        repeat(4) {
            r.now.error()
            advanceTimeBy(1_000)
        }
        assertEquals(8, r.decoders.size)
        assertEquals("Live video stopped: the decoder failed", r.player.problem.value)
        assertEquals(1, r.player.reopen.value, "asked once, not for ever")
    }

    @Test
    fun aRenderedFrameStartsTheCountAgain() = runTest {
        val r = playing()
        repeat(12) { n ->
            r.now.error()
            advanceTimeBy(1_000)
            r.now.freeInputs()
            r.send(media(n + 1, key = true))
            r.now.render()
        }
        assertEquals(13, r.decoders.size)
        assertEquals(emptyList(), r.errors)
        assertEquals(0, r.player.reopen.value)
    }

    @Test
    fun aCodecThatIsBusyIsWaitedForButAMissingOneIsSaidAtOnce() = runTest {
        // Reclaimed for another app: the first new decoder can't be made yet.
        val r = playing()
        r.refuse = true
        r.now.error()
        advanceTimeBy(250)
        r.refuse = false
        advanceTimeBy(1_000)
        assertEquals(2, r.decoders.size)
        assertEquals(emptyList(), r.errors)

        val none = Rig(this).also { it.refuse = true }
        none.player.setSurface(Surface(SurfaceTexture(0)), 640, 360)
        none.send(LiveFrame.Meta("avc1.64001f", 640, 360, "h264"), LiveFrame.Init(init))
        assertEquals(listOf("This device can't play this live video"), none.errors)
        assertEquals(0, none.player.reopen.value, "another stream would not help")
    }

    // ---- the car app around it ----

    @Test
    fun theCarNeverCallsAPictureLiveThatTheDecoderCantShow() {
        val live = RearViewStatus(live = true)
        assertEquals(live, live.shownBy(null))
        val shown = live.shownBy("Live video stopped: the decoder failed")
        assertFalse(shown.live)
        assertEquals("Live video stopped: the decoder failed", shown.note)
        val off = RearViewStatus(live = false, note = RearViewPolicy.RECONNECTING)
        assertEquals(off, off.shownBy("Live video stopped: the decoder failed"), "the feed's own reason stays")
    }

    @Test
    fun theCarsPipeIsReadAgainWhenTheDecoderAsks() = runTest {
        val reopen = MutableStateFlow(3)
        var ended = false
        val why = async { RemoteLiveView.untilReopen(reopen) { try { awaitCancellation() } finally { ended = true } } }
        advanceTimeBy(60_000)
        assertFalse(why.isCompleted)
        reopen.value++
        runCurrent()
        assertTrue(ended)
        assertEquals(RearViewPolicy.RECONNECTING, why.await())
        assertEquals("the pipe ended", RemoteLiveView.untilReopen(reopen) { "the pipe ended" })
        // The view itself going away is still a cancellation, not a reopen.
        val gone = async { RemoteLiveView.untilReopen(reopen) { awaitCancellation() } }
        runCurrent()
        gone.cancel()
        runCurrent()
        assertTrue(gone.isCancelled)
    }
}
