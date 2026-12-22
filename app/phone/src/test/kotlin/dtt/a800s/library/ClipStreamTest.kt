package dtt.a800s.library

import dtt.a800s.TestFrames
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.TransferProgress
import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.camera.logic.ClipLayout
import dtt.a800s.camera.logic.Fmp4Index
import dtt.a800s.ui.library.ClipStream
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.testng.annotations.Test
import java.io.File
import java.io.IOException
import java.io.InterruptedIOException
import java.io.RandomAccessFile
import java.nio.file.Files
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** [ClipStream] with a blocking reader, as ExoPlayer's loading thread is, against a camera the test holds back. */
class ClipStreamTest {
    private val sample = File("src/simulated/assets/fake/clip.mp4")
    private val bytes = sample.readBytes()
    private val layout = assertNotNull(ClipLayout.of(Fmp4Index.index(sample)))

    /** Sends 1000 bytes at a time while [upTo] lets it. */
    private inner class Camera : CameraRepository by FakeCameraRepository(TestFrames, CoroutineScope(Dispatchers.Default)) {
        val asked = CopyOnWriteArrayList<Pair<Long, Long>>()
        @Volatile var upTo: (asked: Int) -> Long = { Long.MAX_VALUE }
        @Volatile var error: CameraApiException? = null

        override fun downloadRange(path: String, file: File, start: Long, end: Long?, etag: String?): Flow<TransferProgress> = flow {
            asked += start to end!!
            val nr = asked.size
            RandomAccessFile(file, "rw").use { out ->
                var at = start
                while (at <= end) {
                    val n = minOf(1_000L, end + 1 - at).toInt()
                    while (at + n > upTo(nr)) {
                        error?.let { throw it }
                        delay(5)
                    }
                    out.seek(at)
                    out.write(bytes, at.toInt(), n)
                    at += n
                    emit(TransferProgress(at, bytes.size.toLong()))
                }
            }
        }
    }

    private val dir = Files.createTempDirectory("clipstream").toFile()
    private fun part(name: String) = File(dir, name).apply { delete(); createNewFile() }

    private suspend fun until(what: String, ok: () -> Boolean) = try {
        withTimeout(5_000) { while (!ok()) delay(5) }
    } catch (e: kotlinx.coroutines.TimeoutCancellationException) {
        error("never: $what")
    }

    private fun ClipStream.read(from: Long, n: Int): ByteArray = open(from).use { r ->
        val out = ByteArray(n)
        var at = 0
        while (at < n) at += r.read(out, at, n - at).also { if (it < 0) return out.copyOf(at) }
        out
    }

    private fun expected(): ByteArray = File(dir, "seekable.mp4").also { Fmp4Index.seekable(sample, it) }.readBytes()

    @Test
    fun readsAsTheSeekableFileWhileItComes(): Unit = runBlocking(Dispatchers.IO) {
        val camera = Camera()
        val s = ClipStream(layout, part("a"))
        val run = launch { s.run(camera, "x", null) }
        assertContentEquals(expected(), s.read(0, Int.MAX_VALUE.coerceAtMost(layout.size.toInt() + 10)))
        run.join()
        assertTrue(s.complete)
        assertEquals(listOf(0L to layout.end - 1), camera.asked.toList(), "one request")
        assertEquals(ClipStream.State(1f, listOf(0f..1f)), s.state.value)
        val end = File(dir, "a.mp4")
        s.rename(end)
        assertContentEquals(bytes.copyOf(layout.end.toInt()), end.readBytes())
        assertContentEquals(expected().copyOf(500), s.read(0, 500))
    }

    @Test
    fun aSeekGoesThereFirstAndTheHoleIsFilledAfter(): Unit = runBlocking(Dispatchers.IO) {
        val camera = Camera()
        camera.upTo = { nr -> if (nr == 1) 20_000 else Long.MAX_VALUE }
        val s = ClipStream(layout, part("b"), nearBytes = 1_000)
        val run = launch { s.run(camera, "x", null) }
        until("the start") { s.ranges == listOf(0L to 20_000L) }
        val there = layout.seekOffset(4_000)
        val at = there + layout.sidx.size
        assertContentEquals(expected().copyOfRange(at.toInt(), at.toInt() + 3_000), s.read(at, 3_000))
        run.join()
        assertEquals(listOf(0L to layout.end - 1, there to layout.end - 1, 20_000L to there - 1), camera.asked.toList())
        assertContentEquals(expected(), s.read(0, layout.size.toInt()))
    }

    @Test
    fun aPartThatIsAboutToComeIsWaitedFor(): Unit = runBlocking(Dispatchers.IO) {
        val camera = Camera()
        val held = AtomicReference(20_000L)
        camera.upTo = { held.get() }
        val s = ClipStream(layout, part("c"), nearBytes = 1L shl 20)
        val run = launch { s.run(camera, "x", null) }
        until("the start") { s.ranges == listOf(0L to 20_000L) }
        val read = launch { s.read(layout.seekOffset(4_000) + layout.sidx.size, 100) }
        delay(50)
        held.set(Long.MAX_VALUE)
        read.join()
        run.join()
        assertEquals(1, camera.asked.size)
    }

    @Test
    fun aStartInTheClipTakesTheInitSegmentThenThatPart(): Unit = runBlocking(Dispatchers.IO) {
        val camera = Camera()
        val there = layout.seekOffset(4_000)
        val s = ClipStream(layout, part("d"), startMs = 4_000, nearBytes = 1_000)
        val run = launch { s.run(camera, "x", null) }
        withTimeout(5_000) { s.ready(4_000, 1_500) }
        run.join()
        assertEquals(listOf(0L to layout.initSize - 1, there to layout.end - 1, layout.initSize to there - 1), camera.asked.toList())
    }

    @Test
    fun aReadAtTheStartWaitsAMomentBeforeItMovesTheDownload(): Unit = runBlocking(Dispatchers.IO) {
        // ExoPlayer begins at the first fragment, then seeks to where it was told to start.
        val camera = Camera()
        val there = layout.seekOffset(4_000)
        camera.upTo = { nr -> if (nr == 2) there + 2_000 else Long.MAX_VALUE }
        val s = ClipStream(layout, part("e"), startMs = 4_000, nearBytes = 1_000, graceMs = 400)
        val run = launch { s.run(camera, "x", null) }
        until("the start position") { s.ranges.size == 2 }
        var ended: Throwable? = null
        val first = thread { ended = runCatching { s.read(layout.headerSize - 10, 100) }.exceptionOrNull() }
        delay(100)
        first.interrupt()
        first.join()
        assertIs<InterruptedIOException>(ended)
        delay(400)
        assertEquals(2, camera.asked.size, "the download stayed where the player starts")
        // One that goes on waiting is served.
        assertEquals(100, s.read(layout.headerSize - 10, 100).size)
        assertEquals(layout.initSize to there - 1, camera.asked[2])
        run.join()
    }

    @Test
    fun aLostLinkIsWaitedOut(): Unit = runBlocking(Dispatchers.IO) {
        val camera = Camera()
        camera.upTo = { 20_000 }
        camera.error = CameraApiException(ErrorCodes.NOT_CONNECTED, "gone")
        val s = ClipStream(layout, part("f"))
        val run = launch { s.run(camera, "x", null) }
        until("the lost link is said") { s.state.value.waiting != null }
        assertContentEquals(expected().copyOf(10_000), s.read(0, 10_000), "what is here plays")
        val rest = AtomicReference<ByteArray>()
        val reader = thread { rest.set(s.read(0, layout.size.toInt())) }
        delay(50)
        camera.upTo = { Long.MAX_VALUE }
        s.retry()
        run.join()
        reader.join()
        assertContentEquals(expected(), rest.get())
        assertNull(s.state.value.waiting)
    }

    @Test
    fun aFileThatIsGoneEndsTheWaiting(): Unit = runBlocking(Dispatchers.IO) {
        val camera = Camera()
        camera.upTo = { 20_000 }
        camera.error = CameraApiException(ErrorCodes.NOT_FOUND, "gone", 404)
        val s = ClipStream(layout, part("g"))
        s.run(camera, "x", null)
        assertEquals(ErrorCodes.NOT_FOUND, s.state.value.failure?.code)
        assertContentEquals(expected().copyOf(10_000), s.read(0, 10_000), "what is here plays")
        assertIs<CameraApiException>(assertFailsWith<IOException> { s.read(0, layout.size.toInt()) }.cause)
        assertFailsWith<CameraApiException> { s.ready(4_000, 1_000) }
        s.ready(0, 100)
    }

    @Test
    fun leavingStopsTheDownloadAndTheReader(): Unit = runBlocking {
        val camera = Camera()
        camera.upTo = { 20_000 }
        val s = ClipStream(layout, part("h"))
        val run = launch(Dispatchers.IO) { s.run(camera, "x", null) }
        val ended = AtomicReference<Throwable>()
        val reader = thread { ended.set(runCatching { s.read(0, layout.size.toInt()) }.exceptionOrNull()) }
        until("the start") { s.ranges == listOf(0L to 20_000L) }
        run.cancelAndJoin()
        withContext(Dispatchers.IO) { reader.join(5_000) }
        assertIs<IOException>(ended.get())
        assertEquals(1, camera.asked.size)
    }
}
