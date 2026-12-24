package dtt.a800s.live

import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Rect
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.view.Surface
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.logic.Fmp4
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.transformWhile
import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Something that shows a live stream ([LivePlayer], or a test double). Frames arrive in stream
 * order from one thread; implementations must not block it.
 */
interface LiveFrameSink {
    /** Meta, Init, Media or End, in stream order (API §7, as `CameraRepository.live` yields them). */
    fun onFrame(frame: LiveFrame)

    /** The stream ended or was abandoned: let go of the decoder, keep the last picture. */
    fun stop()

    /** How much of the stream to decode (phone heat, a covered screen); the stream itself keeps running. */
    fun setDecodeMode(mode: DecodeMode) {}

    /** Memory is tight: drop queued input (any thread). */
    fun trimMemory() {}

    /** Why frames that arrive are not on screen (the decoder failed for good); null while they are. */
    val problem: StateFlow<String?> get() = NO_PROBLEM

    /** Goes up when the decoder would like the stream opened again from its start (a new Meta and Init). */
    val reopen: StateFlow<Int> get() = NO_REOPEN

    private companion object {
        val NO_PROBLEM = MutableStateFlow<String?>(null)
        val NO_REOPEN = MutableStateFlow(0)
    }
}

/** How much of a live stream a player decodes. */
enum class DecodeMode {
    /** Every frame. */
    ALL,

    /** Key frames only (phone hot): a still that changes about once per GOP, for a fraction of the decoder work. */
    KEY_FRAMES,

    /** Nothing (the picture is covered): the last frame stays; decoding resumes at the next key frame. */
    NONE,
}

/**
 * Feeds [frames] (`CameraRepository.live(camera)`) to this sink until the stream ends or the caller
 * is cancelled, then stops it. Returns the camera's reason when it ended the stream (`heat`,
 * `session_limit`, `revoked`, …), null when the stream just closed.
 */
suspend fun LiveFrameSink.play(frames: Flow<LiveFrame>): LiveFrame.End? {
    var end: LiveFrame.End? = null
    try {
        frames.transformWhile { f -> emit(f); if (f is LiveFrame.End) { end = f; false } else true }.collect { onFrame(it) }
    } finally {
        stop()
    }
    return end
}

/**
 * Plays a camera's live view on any [Surface]: a phone SurfaceView, an Android Auto
 * `SurfaceContainer`, a TextureView's SurfaceTexture. No Compose, Activity or UI dependency.
 *
 * - **Camera (fMP4, H.264/H.265):** [Fmp4] turns the Init segment into the MediaCodec format and
 *   parameter sets and each fragment into an Annex B access unit; MediaCodec (asynchronous mode)
 *   decodes straight to the Surface. Each frame is rendered the moment it is decoded: no jitter
 *   buffer, no clock. If input backs up beyond [MAX_PENDING] frames, the backlog is dropped and
 *   decoding restarts at the next key frame; a decoded frame older than [LATE_MS] is dropped
 *   instead of shown. A new Meta + Init (parameter sets changed, times restart at 0) recreates the
 *   decoder. A decoder that fails (reclaimed for another app, an error in the platform) is made
 *   again from the same track and goes on at the next key frame ([DecoderRecovery]).
 * - **Simulated camera (`format = "jpeg"`):** each JPEG is drawn onto the Surface, scaled to fit
 *   (a test pattern for the desktop head unit and the emulator); late frames are skipped, only
 *   the newest is drawn.
 *
 * Surface lifecycle: [setSurface] on create/change (a new Surface object moves the decoder with
 * `setOutputSurface`), `setSurface(null, 0, 0)` on destroy (blocks until the decoder has let go of
 * it). The stream can start before the Surface exists; decoding starts at the next key frame
 * once it does. Video is scaled to the whole Surface: size the Surface to the stream's aspect
 * ratio ([Listener.onVideoSize]) to avoid stretching.
 *
 * Latency is measured from a fragment reaching [onFrame] to the platform reporting the frame
 * rendered (`MediaCodec.OnFrameRenderedListener`); for JPEG, to the canvas being posted. See
 * [latency]; it is also logged every 150 frames (tag `DttLive`).
 *
 * All decoding work happens on one HandlerThread owned by the player. [onFrame], [stop] and
 * [setSurface] may be called from any thread. Call [release] when done.
 */
class LivePlayer internal constructor(
    private val listener: Listener,
    private val loop: PlayerLoop,
    private val newDecoder: (Fmp4.Track, Surface, VideoDecoder.Events) -> VideoDecoder,
) : LiveFrameSink {

    constructor(listener: Listener = object : Listener {}) : this(listener, HandlerLoop())

    private constructor(listener: Listener, loop: HandlerLoop) :
        this(listener, loop, { track, surface, events -> CodecDecoder(track, surface, events, loop.handler) })

    /** Called on the player's thread. */
    interface Listener {
        /** From each Meta: the stream's picture size, for the caller's layout. */
        fun onVideoSize(width: Int, height: Int) {}

        /** This device cannot show the stream (no decoder for the codec, decoder failure, bad data). */
        fun onError(message: String) {}
    }

    /** Fragment arrival → frame rendered, over the last [WINDOW] rendered frames, plus frames dropped as late. */
    data class Latency(val frames: Int, val p50Ms: Double, val p95Ms: Double, val maxMs: Double, val dropped: Int)

    private val _problem = MutableStateFlow<String?>(null)
    override val problem: StateFlow<String?> = _problem.asStateFlow()
    private val _reopen = MutableStateFlow(0)
    override val reopen: StateFlow<Int> = _reopen.asStateFlow()

    // ---- touched only on [loop]'s thread ----
    private var surface: Surface? = null
    private var format: String? = null
    private var track: Fmp4.Track? = null
    private var decoder: VideoDecoder? = null
    private var waitingForKey = true
    private val pending = ArrayDeque<Pending>()
    private val freeInputs = ArrayDeque<Int>()
    private var failed = false
    private var jpeg: Pair<ByteArray, Long>? = null
    private var jpegDrawPosted = false
    private var decodeMode = DecodeMode.ALL
    private val catchUp = LiveCatchUp()
    private val recovery = DecoderRecovery()
    /** The type of the last rendered frame: a decoder for it that can't be made now is busy, not missing. */
    private var renderedMime: String? = null
    /** presentation time (µs) → when its fragment arrived (System.nanoTime), until rendered. */
    private val arrivals = LinkedHashMap<Long, Long>()

    private class Pending(val sample: Fmp4.Sample, val arrivedNs: Long)

    // ---- latency, read from any thread ----
    private val samples = LongArray(WINDOW)
    private var sampleCount = 0
    private var dropped = 0
    private var sinceLog = 0

    override fun onFrame(frame: LiveFrame) {
        val at = System.nanoTime()
        loop.post { handle(frame, at) }
    }

    override fun stop() {
        loop.post { endStream() }
    }

    override fun setDecodeMode(mode: DecodeMode) {
        loop.post {
            if (mode == decodeMode) return@post
            AppLog.i(TAG, "decode mode $decodeMode → $mode")
            // Leaving key-frames-only or none: the next P frame's references were never decoded.
            if (decodeMode != DecodeMode.ALL || mode == DecodeMode.NONE) waitingForKey = true
            if (mode == DecodeMode.NONE) pending.clear()
            decodeMode = mode
        }
    }

    /**
     * Memory is tight (`MemoryBudgetManager` over budget, Android 17 QPR2): drops the input
     * backlog and the arrival times; decoding goes on from the next key frame.
     */
    override fun trimMemory() {
        loop.post {
            if (pending.isNotEmpty()) countDropped(pending.size)
            pending.clear()
            arrivals.clear()
            jpeg = null
            if (decoder != null) waitingForKey = true
        }
    }

    /**
     * The Surface to render to and its size in pixels (from `surfaceChanged` / the car's
     * `SurfaceContainer`). Null when the Surface is destroyed: blocks (up to 500 ms) until the
     * decoder no longer uses it. Drawing and scaling use the Surface's own buffer size; [width]
     * and [height] are logged, so a size mismatch is visible.
     */
    fun setSurface(s: Surface?, width: Int, height: Int) {
        if (s == null) {
            runAndWait { onSurface(null) }
        } else {
            loop.post {
                AppLog.d(TAG, "surface ${width}x$height")
                onSurface(s)
            }
        }
    }

    /** Stops, lets go of the Surface and ends the player's thread. */
    fun release() {
        runAndWait {
            endStream()
            surface = null
        }
        loop.quit()
    }

    fun latency(): Latency? = synchronized(samples) {
        val n = minOf(sampleCount, WINDOW)
        if (n == 0) return null
        val sorted = samples.copyOf(n).sorted()
        fun ms(ns: Long) = ns / 1e6
        Latency(sampleCount, ms(sorted[n / 2]), ms(sorted[(n * 95 / 100).coerceAtMost(n - 1)]), ms(sorted.last()), dropped)
    }

    private fun runAndWait(block: () -> Unit) {
        if (loop.isCurrent()) { block(); return }
        val done = CountDownLatch(1)
        if (!loop.post { try { block() } finally { done.countDown() } }) return
        done.await(500, TimeUnit.MILLISECONDS)
    }

    // ================= player thread =================

    private fun handle(f: LiveFrame, arrivedNs: Long) {
        when (f) {
            is LiveFrame.Meta -> {
                format = f.format
                failed = false
                _problem.value = null
                recovery.newStream()
                listener.onVideoSize(f.width, f.height)
                if (f.format == JPEG) {
                    releaseDecoder()
                    track = null
                }
            }
            is LiveFrame.Init -> if (format != JPEG) {
                val t = try {
                    Fmp4.parseInit(f.bytes)
                } catch (e: Exception) {
                    if (e !is Fmp4.Fmp4Exception && e !is IndexOutOfBoundsException) throw e
                    fail(tr("The camera sent a live stream this app can't read ({0})", e.message))
                    return
                }
                // New parameter sets, or decode times restarting at 0: a fresh decoder either way.
                releaseDecoder()
                catchUp.reset()
                track = t
                configure()
            }
            is LiveFrame.Media -> if (format == JPEG) {
                if (decodeMode == DecodeMode.NONE) return
                jpeg = f.bytes to arrivedNs
                if (!jpegDrawPosted) {
                    jpegDrawPosted = true
                    loop.post { drawJpeg() } // after any queued frames: only the newest is drawn
                }
            } else {
                onFragment(f.bytes, f.keyFrame, arrivedNs)
            }
            is LiveFrame.End -> endStream()
        }
    }

    private fun onSurface(s: Surface?) {
        if (s === surface) return
        surface = s
        if (s == null) {
            releaseDecoder()
            return
        }
        val d = decoder
        if (d != null) {
            try {
                d.setOutputSurface(s)
                waitingForKey = true
                return
            } catch (e: Exception) {
                AppLog.w(TAG, "setOutputSurface failed, recreating the decoder", e)
                releaseDecoder()
            }
        }
        if (format == JPEG) drawJpeg() else configure()
    }

    private fun configure() {
        val t = track ?: return
        val s = surface ?: return
        if (decoder != null || failed) return
        try {
            decoder = newDecoder(t, s, events)
            waitingForKey = true
        } catch (e: Exception) {
            AppLog.w(TAG, "decoder for ${t.mime} ${t.width}x${t.height} failed", e)
            if (t.mime == renderedMime) {
                recover()
            } else {
                // No decoder for the type (often H.265 on older devices).
                fail(if (t.format == "h265") tr("This device can't play H.265 live video") else tr("This device can't play this live video"))
            }
        }
    }

    /**
     * The decoder failed: a new one from the stored track after a short delay, on at the next key
     * frame. When the tries have run out the words go on screen, and the stream's source is asked
     * once to open it again.
     */
    private fun recover() {
        releaseDecoder()
        waitingForKey = true
        val wait = recovery.failed()
        if (wait != null) {
            loop.postDelayed(wait) { configure() }
            return
        }
        fail(tr("Live video stopped: the decoder failed"))
        if (recovery.askToReopen()) _reopen.value++
    }

    private fun onFragment(bytes: ByteArray, key: Boolean, arrivedNs: Long) {
        val t = track ?: return
        if (decoder == null) {
            waitingForKey = true
            return
        }
        when (decodeMode) {
            DecodeMode.NONE -> { waitingForKey = true; return }
            DecodeMode.KEY_FRAMES -> if (!key) return
            DecodeMode.ALL -> Unit
        }
        if (waitingForKey && !key) return
        val got = try {
            Fmp4.samples(bytes, t)
        } catch (e: Exception) {
            // Uncaught here it would end the app: bad bytes cost a wait for the next key frame.
            if (e !is Fmp4.Fmp4Exception && e !is IndexOutOfBoundsException) throw e
            AppLog.w(TAG, "bad fragment: ${e.message}")
            waitingForKey = true
            return
        }
        // After a stall the camera's backlog arrives in a burst: skip it and pick up at the next
        // key frame instead of replaying seconds of old video at speed.
        got.firstOrNull()?.let { first ->
            if (catchUp.drop(first.timeUs / 1_000, arrivedNs / 1_000_000, key)) {
                countDropped(got.size)
                waitingForKey = true
                return
            }
        }
        waitingForKey = false
        if (pending.size >= MAX_PENDING) {
            // The decoder is behind: drop the backlog and restart at a key frame.
            countDropped(pending.size)
            pending.clear()
            if (!key) {
                waitingForKey = true
                return
            }
        }
        got.forEach { pending.addLast(Pending(it, arrivedNs)) }
        feed()
    }

    private fun feed() {
        val d = decoder ?: return
        while (pending.isNotEmpty() && freeInputs.isNotEmpty()) {
            val index = freeInputs.removeFirst()
            val p = pending.removeFirst()
            val s = p.sample
            try {
                val buf = d.inputBuffer(index) ?: continue
                buf.clear()
                if (s.data.size > buf.capacity()) {
                    AppLog.w(TAG, "access unit of ${s.data.size} bytes does not fit ${buf.capacity()}")
                    d.queue(index, 0, s.timeUs, key = false)
                    waitingForKey = true
                    continue
                }
                buf.put(s.data)
                arrivals[s.timeUs] = p.arrivedNs
                if (arrivals.size > 120) arrivals.remove(arrivals.keys.first())
                d.queue(index, s.data.size, s.timeUs, s.key)
            } catch (e: IllegalStateException) {
                AppLog.w(TAG, "decoder input failed", e)
                recover()
                return
            }
        }
    }

    private val events = object : VideoDecoder.Events {
        override fun onInput(d: VideoDecoder, index: Int) {
            if (d !== decoder) return
            freeInputs.addLast(index)
            feed()
        }

        override fun onOutput(d: VideoDecoder, index: Int, timeUs: Long, size: Int) {
            if (d !== decoder) return
            val arrived = arrivals[timeUs]
            val late = arrived != null && System.nanoTime() - arrived > LATE_MS * 1_000_000
            if (late) {
                arrivals.remove(timeUs)
                countDropped(1)
            }
            try {
                d.output(index, render = size > 0 && !late)
            } catch (e: IllegalStateException) {
                AppLog.w(TAG, "decoder output failed", e)
                recover()
            }
        }

        override fun onError(d: VideoDecoder, e: Exception, transient: Boolean) {
            if (d !== decoder) return
            AppLog.w(TAG, "decoder error", e)
            // Transient: the same decoder goes on. Anything else leaves it in its error state,
            // where every later call fails and the last picture would stay up as if it were live.
            if (transient) waitingForKey = true else recover()
        }

        override fun onRendered(d: VideoDecoder, timeUs: Long, nanoTime: Long) {
            if (d !== decoder) return
            recovery.rendered()
            renderedMime = track?.mime
            arrivals.remove(timeUs)?.let { record(LiveClock.renderedAt(nanoTime, System.nanoTime()) - it) }
        }
    }

    private fun drawJpeg() {
        jpegDrawPosted = false
        val (bytes, arrived) = jpeg ?: return
        val s = surface ?: return
        val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size) ?: return
        try {
            val canvas = s.lockCanvas(null)
            try {
                canvas.drawColor(Color.BLACK)
                val scale = minOf(canvas.width.toFloat() / bmp.width, canvas.height.toFloat() / bmp.height)
                val w = (bmp.width * scale).toInt()
                val h = (bmp.height * scale).toInt()
                val left = (canvas.width - w) / 2
                val top = (canvas.height - h) / 2
                canvas.drawBitmap(bmp, null, Rect(left, top, left + w, top + h), null)
            } finally {
                s.unlockCanvasAndPost(canvas)
            }
            record(System.nanoTime() - arrived)
        } catch (e: Exception) {
            // The Surface is gone or held by a decoder: skip this frame.
            AppLog.w(TAG, "could not draw a frame: ${e.javaClass.simpleName}")
        } finally {
            bmp.recycle()
        }
    }

    private fun endStream() {
        releaseDecoder()
        track = null
        format = null
        jpeg = null
    }

    private fun releaseDecoder() {
        val d = decoder ?: return
        decoder = null
        pending.clear()
        freeInputs.clear()
        arrivals.clear()
        d.release()
    }

    private fun fail(message: String) {
        if (failed) return
        failed = true
        _problem.value = message
        listener.onError(message)
    }

    private fun countDropped(n: Int) = synchronized(samples) { dropped += n }

    private fun record(ns: Long) {
        val log = synchronized(samples) {
            samples[sampleCount % WINDOW] = ns
            sampleCount++
            (++sinceLog >= 150).also { if (it) sinceLog = 0 }
        }
        if (log) {
            latency()?.let { AppLog.i(TAG, "live latency (arrival → rendered): p50 %.1f ms, p95 %.1f ms, max %.1f ms over %d frames, %d dropped".format(java.util.Locale.ROOT, it.p50Ms, it.p95Ms, it.maxMs, it.frames, it.dropped)) }
        }
    }

    companion object {
        private const val TAG = "DttLive"
        private const val JPEG = "jpeg"
        private const val WINDOW = 300

        /** Frames waiting for a decoder input buffer before the backlog is dropped (~250 ms at 25 fps). */
        const val MAX_PENDING = 6

        /** A decoded frame older than this (since its fragment arrived) is dropped, not shown. */
        const val LATE_MS = 400L
    }
}

/** The one thread [LivePlayer] works on. Tests run it on virtual time. */
internal interface PlayerLoop {
    /** False when the thread has ended. */
    fun post(block: () -> Unit): Boolean
    fun postDelayed(ms: Long, block: () -> Unit)
    fun isCurrent(): Boolean

    /** Ends the thread once what is queued has run. */
    fun quit()
}

private class HandlerLoop : PlayerLoop {
    private val thread = HandlerThread("dtt-live-player").apply { start() }
    val handler = Handler(thread.looper)
    override fun post(block: () -> Unit) = handler.post(block)
    override fun postDelayed(ms: Long, block: () -> Unit) { handler.postDelayed(block, ms) }
    override fun isCurrent() = Thread.currentThread() === thread
    override fun quit() { thread.quitSafely() }
}

/** What [LivePlayer] uses of a decoder that draws to a Surface: MediaCodec ([CodecDecoder]), or a fake. */
internal interface VideoDecoder {
    /** Called on the player's thread. */
    interface Events {
        fun onInput(d: VideoDecoder, index: Int)
        fun onOutput(d: VideoDecoder, index: Int, timeUs: Long, size: Int)
        fun onError(d: VideoDecoder, e: Exception, transient: Boolean)
        fun onRendered(d: VideoDecoder, timeUs: Long, nanoTime: Long)
    }

    // These throw IllegalStateException once the decoder is in its error state.
    fun setOutputSurface(s: Surface)
    fun inputBuffer(index: Int): ByteBuffer?
    fun queue(index: Int, size: Int, timeUs: Long, key: Boolean)
    fun output(index: Int, render: Boolean)

    fun release()
}

/** MediaCodec in asynchronous mode, started. The constructor throws when there is no such decoder or the Surface is gone. */
private class CodecDecoder(track: Fmp4.Track, surface: Surface, events: VideoDecoder.Events, handler: Handler) : VideoDecoder {
    private val codec = MediaCodec.createDecoderByType(track.mime)

    init {
        try {
            val mf = MediaFormat.createVideoFormat(track.mime, track.width, track.height)
            track.csd.forEachIndexed { i, b -> mf.setByteBuffer("csd-$i", ByteBuffer.wrap(b)) }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) mf.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            codec.setCallback(object : MediaCodec.Callback() {
                override fun onInputBufferAvailable(c: MediaCodec, index: Int) = events.onInput(this@CodecDecoder, index)
                override fun onOutputBufferAvailable(c: MediaCodec, index: Int, info: MediaCodec.BufferInfo) =
                    events.onOutput(this@CodecDecoder, index, info.presentationTimeUs, info.size)
                override fun onError(c: MediaCodec, e: MediaCodec.CodecException) = events.onError(this@CodecDecoder, e, e.isTransient)
                override fun onOutputFormatChanged(c: MediaCodec, format: MediaFormat) = Unit
            }, handler)
            codec.setOnFrameRenderedListener({ _, timeUs, nanoTime -> events.onRendered(this, timeUs, nanoTime) }, handler)
            codec.configure(mf, surface, null, 0)
            codec.setVideoScalingMode(MediaCodec.VIDEO_SCALING_MODE_SCALE_TO_FIT)
            codec.start()
        } catch (e: Exception) {
            codec.release()
            throw e
        }
    }

    override fun setOutputSurface(s: Surface) = codec.setOutputSurface(s)
    override fun inputBuffer(index: Int): ByteBuffer? = codec.getInputBuffer(index)
    override fun queue(index: Int, size: Int, timeUs: Long, key: Boolean) =
        codec.queueInputBuffer(index, 0, size, timeUs, if (key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
    override fun output(index: Int, render: Boolean) = codec.releaseOutputBuffer(index, render)

    override fun release() {
        runCatching { codec.stop() }
        runCatching { codec.release() }
    }
}

/**
 * How often a failed decoder is made again (unit-tested without one). [MAX_TRIES] in a row, each a
 * little later; a rendered frame starts the count again. After that the stream may be opened again
 * from its start once, until a frame has been rendered: a device that cannot decode this stream
 * must not reconnect for ever.
 */
class DecoderRecovery {
    private var tries = 0
    private var asked = false

    /** The decoder failed: how long to wait before the next one, or null when the tries have run out. */
    fun failed(): Long? = if (tries == MAX_TRIES) null else DELAY_MS * ++tries

    /** True once per run of failures: ask for the stream to be opened again. */
    fun askToReopen(): Boolean = !asked.also { asked = true }

    fun rendered() {
        tries = 0
        asked = false
    }

    /** A new stream (Meta): its decoder gets its own tries. */
    fun newStream() {
        tries = 0
    }

    companion object {
        const val MAX_TRIES = 3
        const val DELAY_MS = 200L
    }
}

/**
 * Keeps the live picture current after a gap (unit-tested without a decoder). Each fragment's
 * lag is its arrival time minus its stream time; the smallest lag seen is the link's own delay.
 * A fragment more than [behindMs] later than that is backlog (the camera's recorder stalled and
 * then sent what it had, or the link stalled and caught up): it and everything up to the next
 * key frame are dropped. A key frame is never dropped: it becomes the new reference, so a stream
 * whose times jump (camweb's RTSP path folds long gaps into one frame time) resyncs there
 * instead of dropping forever.
 */
class LiveCatchUp(private val behindMs: Long = BEHIND_MS) {
    private var minLagMs: Long? = null

    /** True: drop this fragment and wait for a key frame. */
    fun drop(streamMs: Long, arrivedMs: Long, key: Boolean): Boolean {
        val lag = arrivedMs - streamMs
        val min = minLagMs
        if (min == null || lag < min) {
            minLagMs = lag
            return false
        }
        if (lag - min <= behindMs) return false
        if (key) {
            minLagMs = lag
            return false
        }
        return true
    }

    /** A new stream or new parameter sets: times start again. */
    fun reset() {
        minLagMs = null
    }

    companion object {
        /** Further behind than this is backlog, not jitter. */
        const val BEHIND_MS = 1_000L
    }
}

/** Pure clock rules for the live latency figures (unit-tested without a decoder). */
object LiveClock {
    /**
     * When a frame was rendered, on [System.nanoTime]'s clock. `OnFrameRenderedListener` is
     * documented to give that clock, but on the S23 (Android 17) its time sat about 96,995 s
     * behind it, so every latency read as minus 27 hours (A37). A reported time more than 5 s
     * from now is not on that clock: the callback's own time is used instead (it may come a
     * frame or two late, as callbacks are batched).
     */
    fun renderedAt(reportedNs: Long, nowNs: Long): Long =
        if (kotlin.math.abs(nowNs - reportedNs) <= 5_000_000_000L) reportedNs else nowNs
}
