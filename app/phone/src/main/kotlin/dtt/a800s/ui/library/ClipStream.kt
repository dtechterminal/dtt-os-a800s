package dtt.a800s.ui.library

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.logic.ByteRanges
import dtt.a800s.camera.logic.ClipLayout
import dtt.a800s.diag.AppLog
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.io.InterruptedIOException
import java.io.RandomAccessFile
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * A clip that plays while it downloads. [file] holds the camera's bytes at the camera's own
 * offsets, with holes where they have not come yet; a [Reader] gives the player the seekable file
 * [ClipLayout] describes, and waits for bytes that are missing.
 *
 * [run] is the one downloader. It goes on from where the player reads, and when the player wants a
 * part that is not about to come it stops the running range and starts there; then it fills the
 * holes. The readers' side is called on the player's loading thread, the rest from coroutines.
 */
class ClipStream(
    val layout: ClipLayout,
    /** Guarded by [lock], as [here]. */
    private var file: File,
    private val here: ByteRanges = ByteRanges(),
    private val startMs: Long = 0,
    /** A part this close ahead of the running range is waited for: a new request would not be faster. */
    private val nearBytes: Long = 2L shl 20,
    /**
     * How long a read waits before the downloader goes there. The player always starts to read at
     * the first fragment and jumps to its start position some ms later.
     */
    private val graceMs: Long = 200,
) {
    data class State(
        /** Bytes that are on the phone, 0 to 1. */
        val share: Float,
        /** The parts of the clip's time that are on the phone, 0 to 1. */
        val parts: List<ClosedFloatingPointRange<Float>>,
        /** Why nothing comes at the moment; [run] tries again. */
        val waiting: CameraApiException? = null,
        /** Nothing more will come. */
        val failure: CameraApiException? = null,
    )

    private val lock = ReentrantLock()
    private val more = lock.newCondition()

    // Guarded by [lock].
    private var wanted = layout.seekOffset(startMs)
    private var waiting: CameraApiException? = null
    private var failure: CameraApiException? = null
    private var closed = false

    private val steer = Channel<Unit>(Channel.CONFLATED)
    private val again = Channel<Unit>(Channel.CONFLATED)
    private val _state = MutableStateFlow(state())
    val state: StateFlow<State> = _state.asStateFlow()
    /** Counts what [ready] can wait for. */
    private val changes = MutableStateFlow(0L)

    val complete: Boolean get() = lock.withLock { here.gap(0, layout.end) == null }

    /** The runs of [file] that are here. */
    val ranges: List<Pair<Long, Long>> get() = lock.withLock { here.list }

    // ---------------------------------------------------------------- the player's side

    /** Reads the player's file from [at] on. */
    fun open(at: Long): Reader = lock.withLock { Reader(at, RandomAccessFile(file, "r")) }

    inner class Reader internal constructor(private var at: Long, private val from: RandomAccessFile) : Closeable {
        /** The player opened the file in the middle: it seeks, and waits for nothing else. */
        private var seeking = at >= layout.headerSize

        /** At least one byte, or -1 at the end. Blocks until it is there; an interrupt ends that. */
        fun read(buffer: ByteArray, offset: Int, length: Int): Int {
            if (length == 0) return 0
            if (at >= layout.size) return -1
            val camera = layout.cameraOffset(at)
            val n = if (camera == null) {
                val i = (at - layout.initSize).toInt()
                minOf(length, layout.sidx.size - i).also { layout.sidx.copyInto(buffer, offset, i, i + it) }
            } else {
                val end = minOf(await(camera, seeking), if (camera < layout.initSize) layout.initSize else layout.end)
                seeking = false
                from.seek(camera)
                from.read(buffer, offset, minOf(length.toLong(), end - camera).toInt())
            }
            if (n <= 0) throw IOException("the copy on the phone is cut short")
            at += n
            return n
        }

        override fun close() = from.close()
    }

    /** Waits until byte [at] of the camera's file is here; returns the end of the run it is in. */
    private fun await(at: Long, now: Boolean): Long = lock.withLock {
        wanted = at
        var grace = if (now) 0L else TimeUnit.MILLISECONDS.toNanos(graceMs)
        try {
            while (here.endFrom(at) == at) {
                failure?.let { throw IOException(it.message, it) }
                if (closed) throw IOException("the clip was closed")
                if (grace > 0) {
                    grace = more.awaitNanos(grace)
                } else {
                    steer.trySend(Unit)
                    more.await()
                }
            }
        } catch (e: InterruptedException) {
            throw InterruptedIOException()
        }
        here.endFrom(at)
    }

    // ---------------------------------------------------------------- the camera's side

    /**
     * Waits until the player can start at [ms] and play on for [aheadMs]. Throws why it never can.
     */
    suspend fun ready(ms: Long, aheadMs: Long) {
        changes.first { lock.withLock { isReady(ms, aheadMs) } }
    }

    private fun isReady(ms: Long, aheadMs: Long): Boolean {
        val there = here.gap(0, layout.initSize) == null && here.gap(layout.seekOffset(ms), layout.endOffset(ms + aheadMs)) == null
        if (!there) failure?.let { throw it }
        return there
    }

    /**
     * [ready] while something else (the preview) plays on: waits until the player can start where
     * that is by then, and returns the place. [positionMs] is where it plays.
     *
     * The download normally catches up with it. It goes along when the user moves it, and when it
     * has fallen behind (a busy camera, a slow link) it goes on some seconds ahead, where the
     * preview is about to come; a preview that stands still ([STILL_MS]) is met where it is.
     */
    suspend fun ready(positionMs: Flow<Long>, aheadMs: Long, nowMs: () -> Long = { System.nanoTime() / 1_000_000 }): Long {
        var before: Long? = null
        var movedAt = nowMs()
        // Where the download was sent last, in ms.
        var sent = startMs
        return combine(positionMs, changes) { ms, _ -> ms }.first { ms ->
            lock.withLock {
                val moved = before?.let { ms < it || ms > it + MOVED_MS } == true
                if (ms != before) movedAt = nowMs()
                before = ms
                if (isReady(ms, aheadMs)) return@withLock true
                val behind = layout.seekOffset(ms - BEHIND_MS) > here.endFrom(layout.seekOffset(sent))
                val still = sent > ms && nowMs() - movedAt > STILL_MS
                if (moved || still || behind && ms > sent) {
                    sent = if (moved || still) ms else ms + CATCH_UP_MS
                    wanted = layout.seekOffset(sent)
                    steer.trySend(Unit)
                }
                false
            }
        }
    }

    /** The camera may be back: [run] tries at once instead of at its next turn. */
    fun retry() {
        again.trySend(Unit)
    }

    /**
     * Downloads what is missing, as long as it takes; cancelling stops it and ends the readers'
     * waiting. Returns with everything here, or with [State.failure] set.
     *
     * [moved] says where the camera has the file now when it is no longer at [path] (the clip was
     * locked or unlocked); null: nowhere.
     */
    suspend fun run(repo: CameraRepository, path: String, etag: String?, moved: suspend (path: String) -> String? = { null }) {
        var at = path
        try {
            var failures = 0
            while (true) {
                val (gap, before) = lock.withLock { (next() ?: return) to here.total }
                try {
                    if (!fetch(repo, at, etag, gap) && lock.withLock { here.total } == before) {
                        throw CameraApiException("cut_short", "The camera sent nothing")
                    }
                    failures = 0
                } catch (error: CameraApiException) {
                    var e = error
                    if (e.code == ErrorCodes.NOT_FOUND) try {
                        val now = moved(at)
                        if (now != null && now != at) {
                            at = now
                            continue
                        }
                    } catch (lookup: CameraApiException) {
                        e = lookup
                    }
                    failures = if (lock.withLock { here.total } > before) 1 else failures + 1
                    AppLog.w("DttLibrary", "stream $at: ${e.message}")
                    val last = isFinal(e, failures)
                    lock.withLock {
                        if (last) failure = e else waiting = e
                        more.signalAll()
                    }
                    publish()
                    if (last) return
                    withTimeoutOrNull(e.retryAfterS?.let { it * 1000L } ?: (RETRY_MS * failures).coerceAtMost(MAX_RETRY_MS)) { again.receive() }
                }
            }
        } finally {
            lock.withLock {
                closed = true
                more.signalAll()
            }
        }
    }

    /** The next range: the init segment, then on from where the player reads, then the holes before that. */
    private fun next(): Pair<Long, Long>? {
        here.gap(0, layout.initSize)?.let { init ->
            // In one request with the clip's start, when the player starts there.
            return if (wanted - layout.initSize < nearBytes) here.gap(init.first, layout.end) else init
        }
        return here.gap(wanted, layout.end) ?: here.gap(0, layout.end)
    }

    /** Fetches [gap] until it is here or the player wants another part; true then. */
    private suspend fun fetch(repo: CameraRepository, path: String, etag: String?, gap: Pair<Long, Long>): Boolean = coroutineScope {
        val (start, end) = gap
        var left = false
        val range = launch {
            repo.downloadRange(path, file, start, end - 1, etag).collect { p ->
                lock.withLock {
                    here.add(start, minOf(p.bytes, end))
                    waiting = null
                    more.signalAll()
                }
                publish()
            }
        }
        val watch = launch {
            for (signal in steer) if (isElsewhere(start, end)) {
                left = true
                range.cancel()
            }
        }
        range.join()
        watch.cancel()
        left
    }

    /** The player waits for a part that the range [start]..[end] does not bring in a moment. */
    private fun isElsewhere(start: Long, end: Long): Boolean = lock.withLock {
        if (end <= layout.initSize || here.endFrom(wanted) > wanted) return false
        val reached = here.endFrom(start)
        wanted !in reached until end || wanted - reached > nearBytes
    }

    /** All bytes are here: the copy gets its final name. Readers keep the file they have open. */
    fun rename(to: File) = lock.withLock {
        if (to.exists() && !to.delete() || !file.renameTo(to)) throw IOException("cannot write ${to.name}")
        file = to
    }

    private fun publish() {
        _state.value = lock.withLock { state() }
        changes.value++
    }

    /** In steps of half a percent: each new state draws the Viewer again. */
    private fun state(): State {
        fun step(x: Float) = if (x >= 1f) 1f else (x * 200).toInt() / 200f
        return State(
            share = step(here.total.toFloat() / layout.end),
            parts = here.list.filter { it.second > layout.initSize }.map { (from, to) -> step(layout.share(from))..step(layout.share(to)) },
            waiting = waiting, failure = failure,
        )
    }

    companion object {
        private const val RETRY_MS = 1_000L
        private const val MAX_RETRY_MS = 5_000L

        /** A step of the position that is no playing on: it is reported every 200 ms or so. */
        private const val MOVED_MS = 1_500L

        /** The download is this far behind the preview: with a camera and a link in order it is half a second at most. */
        private const val BEHIND_MS = 2_000L

        /** A preview that plays says where it is more often than this. */
        private const val STILL_MS = 700L

        /** Then it goes on this far ahead of the preview. */
        private const val CATCH_UP_MS = 5_000L

        /** A clip that is on the phone as a whole. */
        fun whole(layout: ClipLayout, file: File) = ClipStream(layout, file, ByteRanges(listOf(0L to layout.end)))

        /**
         * Trying again cannot help. A lost link and a busy camera (503) are waited out; what the
         * camera refuses is final; anything else gets three tries (a full phone, a broken answer).
         */
        private fun isFinal(e: CameraApiException, failures: Int): Boolean = when {
            e.code == ErrorCodes.NOT_CONNECTED || e.httpStatus >= 500 && e.httpStatus != 501 -> false
            e.httpStatus in setOf(408, 409, 425, 429) -> false
            e.httpStatus >= 400 -> true
            else -> failures >= 3
        }
    }
}
